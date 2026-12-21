import { expect, test } from "bun:test";
import {
  createFd3HttpTransport,
  Fd3MuxClient,
  type Fd3ByteChannel,
} from "#gateway/transport/fd3-mux-protocol";
import type { GatewayHttpRequest } from "#gateway/transport/gateway-http-transport";

function request(headers: Record<string, string> = {}): GatewayHttpRequest {
  return { method: "GET", path: "/mcp", headers, signal: new AbortController().signal };
}

class MemoryChannel implements Fd3ByteChannel {
  readonly writes: Uint8Array[] = [];
  readonly reset = Promise.withResolvers<number>();
  private input?: ReadableStreamDefaultController<Uint8Array>;

  readStream(): ReadableStream<Uint8Array> {
    return new ReadableStream({
      start: (input): void => {
        this.input = input;
      },
    });
  }

  async writeAll(frame: Uint8Array): Promise<void> {
    this.writes.push(frame);
    if (frame[4] === 4) this.reset.resolve(new DataView(frame.buffer).getUint32(0, true));
  }

  frame(op: number, payload = "", id = 1): void {
    const bytes = new Uint8Array(9 + payload.length);
    const view = new DataView(bytes.buffer);
    view.setUint32(0, id, true);
    bytes[4] = op;
    view.setUint32(5, payload.length, true);
    for (let i = 0; i < payload.length; i++) bytes[i + 9] = payload.charCodeAt(i);
    if (!this.input) throw new Error("No reader");
    this.input.enqueue(bytes.slice(0, 4));
    this.input.enqueue(bytes.slice(4));
  }

  respond(raw: string): void {
    for (let i = 0; i < raw.length; i += 16384) this.frame(2, raw.slice(i, i + 16384));
    this.frame(3);
  }
}

test("fragmented chunked and close-delimited responses preserve Latin-1 bytes", async (): Promise<void> => {
  const channel = new MemoryChannel();
  const transport = createFd3HttpTransport(channel);
  const pending = transport.send(request());
  const bytes = String.fromCharCode(...Array.from({ length: 32 }, (_, index) => index + 128));
  channel.respond(
    "HTTP/1.1 200 OK\r\nX-Bytes: " +
      bytes +
      "\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nok\r\n0\r\n\r\n",
  );
  const response = await pending;
  expect(response.headers.get("x-bytes")).toBe(bytes);
  expect(await response.text()).toBe("ok");
  expect(new TextDecoder().decode(channel.writes[1]?.slice(9))).toStartWith(
    "GET /mcp HTTP/1.1\r\n",
  );
  const second = transport.send(request());
  channel.frame(2, "HTTP/1.1 200 OK\r\n\r\nclose", 2);
  channel.frame(3, "", 2);
  expect(await (await second).text()).toBe("close");
});

test("invalid frame op, size and channel ids fail closed", async (): Promise<void> => {
  for (const [op, data, id] of [
    [255, "", 1],
    [2, "x".repeat(16385), 1],
    [2, "", 0],
    [2, "", 2],
    [3, "x", 1],
  ] as const) {
    const channel = new MemoryChannel();
    const pending = createFd3HttpTransport(channel).send(request());
    channel.frame(op, data, id);
    channel.frame(3);
    await expect(pending).rejects.toThrow("Invalid relay frame");
  }
});

test("eight live streams, abort RESET and no id reuse after late data", async (): Promise<void> => {
  const channel = new MemoryChannel();
  const mux = new Fd3MuxClient(channel);
  const abort = new AbortController();
  const open = (): ReadableStream<Uint8Array> => mux.request(new Uint8Array(), request().signal);
  const first = mux.request(new Uint8Array(), abort.signal);
  for (let i = 1; i < 8; i++) open();
  expect(open).toThrow("FD 3 stream limit");
  abort.abort();
  expect(await channel.reset.promise).toBe(1);
  await expect(first.getReader().read()).rejects.toThrow();
  const fresh = open();
  channel.frame(2, "late");
  channel.frame(2, "fresh", 9);
  expect((await fresh.getReader().read()).value).toEqual(new TextEncoder().encode("fresh"));
});

test("unread stream overflow emits RESET", async (): Promise<void> => {
  const channel = new MemoryChannel();
  const stream = new Fd3MuxClient(channel, 2).request(new Uint8Array(), request().signal);
  channel.frame(2, "abc");
  expect(await channel.reset.promise).toBe(1);
  await expect(stream.getReader().read()).rejects.toThrow("FD 3 stream unread body exceeds limit");
});

test("reject truncated, ambiguous, malformed chunked and oversized HTTP input", async (): Promise<void> => {
  for (const [raw, error] of [
    ["Content-Length: 2\r\n\r\na", "Truncated HTTP body"],
    ["Content-Length: 0\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n", "Invalid HTTP framing"],
    ["Transfer-Encoding: chunked\r\n\r\nzz\r\n", "Invalid HTTP chunk"],
    ["X: " + "x".repeat(65536) + "\r\n\r\n", "HTTP header too large"],
    ["X: " + "x".repeat(65536), "HTTP header too large"],
  ] as const) {
    const channel = new MemoryChannel();
    const response = createFd3HttpTransport(channel).send(request());
    channel.respond("HTTP/1.1 200 OK\r\n" + raw);
    await expect(response.then((value) => value.text())).rejects.toThrow(error);
  }
});

test("raw request headers reject CR and LF before writing a frame", async (): Promise<void> => {
  for (const accept of ["a\rb", "a\nb"]) {
    const channel = new MemoryChannel();
    const pending = createFd3HttpTransport(channel).send(request({ accept }));
    channel.respond("HTTP/1.1 204 OK\r\n\r\n");
    await expect(pending).rejects.toThrow("Invalid HTTP request header");
    expect(channel.writes).toHaveLength(0);
  }
});
