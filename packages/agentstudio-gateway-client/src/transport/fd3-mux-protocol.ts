import {
  GATEWAY_MCP_PATH,
  GATEWAY_SYNTHETIC_ORIGIN,
  type GatewayHttpTransport,
} from "#gateway/transport/gateway-http-transport";

const maxChunk = 16384;
const maxHeader = 65536;

export interface Fd3ByteChannel {
  readStream(): ReadableStream<Uint8Array>;
  writeAll(frame: Uint8Array): Promise<void>;
}

function concatBytes(a: Uint8Array, b: Uint8Array): Uint8Array<ArrayBuffer> {
  const bytes = new Uint8Array(a.length + b.length);
  bytes.set(a);
  bytes.set(b, a.length);
  return bytes;
}

function indexOfBytes(bytes: Uint8Array, needle: Uint8Array): number {
  for (let i = 0; i <= bytes.length - needle.length; i++) {
    if (bytes[i] === needle[0] && needle.every((byte, j) => bytes[i + j] === byte)) return i;
  }
  return -1;
}

function decodeLatin1Bytes(bytes: Uint8Array): string {
  let text = "";
  for (const byte of bytes) text += String.fromCharCode(byte);
  return text;
}

function encodeAsciiBytes(text: string): Uint8Array {
  return new TextEncoder().encode(text);
}

interface Channel {
  readonly receiver: ReadableStreamDefaultController<Uint8Array>;
  readonly detach: () => void;
}

export class Fd3MuxClient {
  private readonly channels = new Map<number, Channel>();
  private nextId = 1;
  private writes = Promise.resolve();
  private failure?: Error;

  constructor(
    private readonly channel: Fd3ByteChannel,
    private readonly maxStreamBufferBytes = 8 * 1024 * 1024,
  ) {
    if (!Number.isSafeInteger(maxStreamBufferBytes) || maxStreamBufferBytes < 1)
      throw new Error("Invalid FD 3 stream buffer size");
    void this.receive().catch((reason: unknown): void => this.fail(reason));
  }

  private fail(reason: unknown): void {
    this.failure = reason instanceof Error ? reason : new Error("FD 3 failed");
    for (const stream of this.channels.values()) {
      stream.detach();
      stream.receiver.error(this.failure);
    }
    this.channels.clear();
  }

  private queue(id: number, op: 1 | 2 | 4, data?: Uint8Array): Promise<void> {
    const frame = new Uint8Array(9 + (data?.length ?? 0));
    const view = new DataView(frame.buffer);
    view.setUint32(0, id, true);
    frame[4] = op;
    view.setUint32(5, frame.length - 9, true);
    if (data) frame.set(data, 9);
    this.writes = this.writes.then(() => this.channel.writeAll(frame));
    return this.writes;
  }

  private async receive(): Promise<void> {
    const reader = this.channel.readStream().getReader();
    let pending = new Uint8Array(0);
    try {
      for (;;) {
        const { done, value } = await reader.read();
        if (done) throw new Error("FD 3 closed or truncated relay frame");
        pending = concatBytes(pending, value);
        const view = new DataView(pending.buffer);
        let offset = 0;
        while (pending.length - offset >= 9) {
          const id = view.getUint32(offset, true);
          const op = pending[offset + 4];
          const size = view.getUint32(offset + 5, true);
          if (
            id === 0 ||
            id >= this.nextId ||
            size > maxChunk ||
            !(op === 2 || ((op === 3 || op === 4) && size === 0))
          ) {
            throw new Error("Invalid relay frame");
          }
          const end = offset + 9 + size;
          if (pending.length < end) break;
          const stream = this.channels.get(id);
          // DATA already in flight at cancellation can cross RESET. IDs are never reused.
          if (stream) {
            if (op === 2) {
              if (size) stream.receiver.enqueue(Uint8Array.from(pending.subarray(offset + 9, end)));
              if ((stream.receiver.desiredSize ?? 0) < 0) {
                this.reset(id, new Error("FD 3 stream unread body exceeds limit"));
              }
            } else {
              this.channels.delete(id);
              stream.detach();
              if (op === 3) stream.receiver.close();
              else stream.receiver.error(new Error("Gateway stream reset"));
            }
          }
          offset = end;
        }
        pending = pending.slice(offset);
      }
    } finally {
      reader.releaseLock();
    }
  }

  private reset(id: number, reason: unknown): void {
    const stream = this.channels.get(id);
    if (!stream) return;
    this.channels.delete(id);
    stream.detach();
    stream.receiver.error(reason);
    void this.queue(id, 4).catch((error: unknown): void => this.fail(error));
  }

  request(bytes: Uint8Array, signal: AbortSignal): ReadableStream<Uint8Array> {
    signal.throwIfAborted();
    if (this.failure) throw this.failure;
    if (this.channels.size >= 8 || this.nextId > 0xffffffff) throw new Error("FD 3 stream limit");
    const id = this.nextId++;
    const reset = (reason: unknown): void => this.reset(id, reason);
    const abort = (): void => reset(signal.reason);
    const send = async (): Promise<void> => {
      await this.queue(id, 1);
      for (let i = 0; i < bytes.length && this.channels.has(id); i += maxChunk) {
        await this.queue(id, 2, bytes.subarray(i, i + maxChunk));
      }
    };
    return new ReadableStream<Uint8Array>(
      {
        start: (receiver): void => {
          this.channels.set(id, {
            receiver,
            detach: (): void => signal.removeEventListener("abort", abort),
          });
          signal.addEventListener("abort", abort, { once: true });
          void send().catch((error: unknown): void => this.fail(error));
        },
        cancel: reset,
      },
      { highWaterMark: this.maxStreamBufferBytes, size: (bytes): number => bytes?.length ?? 0 },
    );
  }
}

class HttpInput {
  private pending = new Uint8Array(0);
  private readonly reader: ReadableStreamDefaultReader<Uint8Array>;
  constructor(stream: ReadableStream<Uint8Array>) {
    this.reader = stream.getReader();
  }
  async cancel(reason: unknown): Promise<void> {
    await this.reader.cancel(reason).catch(() => undefined);
  }
  private async fill(): Promise<boolean> {
    const next = await this.reader.read();
    if (next.done) return false;
    this.pending = concatBytes(this.pending, next.value);
    return true;
  }
  async through(separator: string): Promise<string> {
    const delimiter = encodeAsciiBytes(separator);
    let index = indexOfBytes(this.pending, delimiter);
    while (index < 0) {
      if (this.pending.length > maxHeader) throw new Error("HTTP header too large");
      if (!(await this.fill())) throw new Error("Invalid HTTP delimiter");
      index = indexOfBytes(this.pending, delimiter);
    }
    if (index > maxHeader) throw new Error("HTTP header too large");
    const value = decodeLatin1Bytes(this.pending.subarray(0, index));
    this.pending = this.pending.subarray(index + separator.length);
    return value;
  }
  async *bytes(count?: number): AsyncGenerator<Uint8Array> {
    while (count !== 0) {
      if (!this.pending.length && !(await this.fill())) {
        if (count !== undefined) throw new Error("Truncated HTTP body");
        return;
      }
      const part = this.pending.subarray(0, count);
      this.pending = this.pending.subarray(part.length);
      if (count !== undefined) count -= part.length;
      yield part;
    }
  }
  async *chunks(): AsyncGenerator<Uint8Array> {
    for (;;) {
      const line = await this.through("\r\n");
      const size = /^([a-f\d]+)(?:;[^\r\n]*)?$/i.exec(line)?.[1];
      if (!size) throw new Error("Invalid HTTP chunk");
      const count = Number.parseInt(size, 16);
      if (!Number.isSafeInteger(count)) throw new Error("Oversized HTTP chunk");
      if (!count) {
        let total = 0;
        for (;;) {
          const trailer = await this.through("\r\n");
          if (!trailer) return;
          total += trailer.length + 2;
          if (total > maxHeader || !trailer.includes(":")) throw new Error("Invalid HTTP trailer");
        }
      }
      yield* this.bytes(count);
      if (await this.through("\r\n")) throw new Error("Invalid HTTP chunk end");
    }
  }
}

async function responseFrom(input: HttpInput, signal: AbortSignal): Promise<Response> {
  const [line, ...fields] = (await input.through("\r\n\r\n")).split("\r\n");
  const status = Number(/^HTTP\/1\.1 ([2-5]\d\d)(?: [^\r\n]*)?$/.exec(line ?? "")?.[1]);
  if (!status) throw new Error("Invalid HTTP response status");
  const headers = new Headers();
  for (const field of fields) {
    const colon = field.indexOf(":");
    const key = field.slice(0, colon);
    if (colon < 1 || key.trim() !== key) throw new Error("Invalid HTTP header");
    headers.append(key, field.slice(colon + 1).trim());
  }
  const encoding = headers.get("transfer-encoding")?.toLowerCase();
  const length = headers.get("content-length");
  if (
    (encoding !== undefined && (encoding !== "chunked" || length !== null)) ||
    (length !== null && (!/^\d+$/.test(length) || !Number.isSafeInteger(Number(length))))
  )
    throw new Error("Invalid HTTP framing");
  if ([204, 205, 304].includes(status)) return new Response(null, { status, headers });
  const parts = encoding
    ? input.chunks()
    : input.bytes(length === null ? undefined : Number(length));
  const body = new ReadableStream<Uint8Array>({
    async pull(controller): Promise<void> {
      try {
        signal.throwIfAborted();
        const part = await parts.next();
        if (part.done) controller.close();
        else controller.enqueue(part.value);
      } catch (error) {
        controller.error(error);
        await input.cancel(error);
      }
    },
    cancel: (reason: unknown): Promise<void> => input.cancel(reason),
  });
  return new Response(body, { status, headers });
}

interface RelayRequest {
  readonly method: "GET" | "POST";
  readonly headers: Iterable<[string, string]>;
  readonly body: Uint8Array;
  readonly signal: AbortSignal;
}

function createSender(
  channel: Fd3ByteChannel,
  maxStreamBufferBytes?: number,
): (request: RelayRequest) => Promise<Response> {
  const client = new Fd3MuxClient(channel, maxStreamBufferBytes);
  return async ({ method, headers, body, signal }): Promise<Response> => {
    const head = [
      `${method} /mcp HTTP/1.1`,
      "Host: agentstudio-gateway.invalid",
      "Connection: close",
      "Content-Length: " + body.length,
    ];
    for (const [name, value] of headers) {
      const key = name.toLowerCase();
      if (["accept", "agentstudio-wire-version", "content-type"].includes(key)) {
        if (/[\r\n]/.test(value)) throw new Error("Invalid HTTP request header");
        head.push(key + ": " + value);
      }
    }
    const bytes = concatBytes(encodeAsciiBytes(head.join("\r\n") + "\r\n\r\n"), body);
    const input = new HttpInput(client.request(bytes, signal));
    try {
      return await responseFrom(input, signal);
    } catch (error) {
      await input.cancel(error);
      throw error;
    }
  };
}

export function createFd3HttpTransport(
  channel: Fd3ByteChannel,
  maxStreamBufferBytes?: number,
): GatewayHttpTransport {
  const send = createSender(channel, maxStreamBufferBytes);
  return {
    transportLabel: "the local Gateway socket",
    async send({ method, path, headers, body, signal }): Promise<Response> {
      if (path !== GATEWAY_MCP_PATH || (method !== "POST" && method !== "GET"))
        throw new Error("Expected GET or POST /mcp");
      return send({
        method,
        headers: Object.entries(headers),
        body: new TextEncoder().encode(body),
        signal,
      });
    },
  };
}

export function createFd3FetchOverChannel(
  channel: Fd3ByteChannel,
  maxStreamBufferBytes?: number,
): typeof fetch {
  const send = createSender(channel, maxStreamBufferBytes);
  const platformFetch = async (
    url: Parameters<typeof fetch>[0],
    init?: Parameters<typeof fetch>[1],
  ): Promise<Response> => {
    const request = new Request(url, init);
    if (
      request.url !== GATEWAY_SYNTHETIC_ORIGIN + GATEWAY_MCP_PATH ||
      (request.method !== "POST" && request.method !== "GET")
    )
      throw new Error("Expected GET or POST /mcp");
    return send({
      method: request.method,
      headers: request.headers,
      body: new Uint8Array(await request.arrayBuffer()),
      signal: init?.signal ?? request.signal,
    });
  };
  return Object.assign(platformFetch, { preconnect(): void {} });
}
