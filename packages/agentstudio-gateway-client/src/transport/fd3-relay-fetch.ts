import { write } from "node:fs";

const maxChunk = 16384;
const maxHeader = 65536;
const origin = "http://agentstudio-gateway.invalid/mcp";

async function writeAll(fd: number, frame: Buffer): Promise<void> {
  for (let offset = 0; offset < frame.length;) {
    const count = await new Promise<number>((resolve, reject): void => {
      write(fd, frame, offset, frame.length - offset, null, (error, written): void => {
        if (error) reject(error);
        else resolve(written);
      });
    });
    if (!count) throw new Error("FD 3 write closed");
    offset += count;
  }
}

interface Channel {
  readonly receiver: ReadableStreamDefaultController<Uint8Array>;
  readonly detach: () => void;
}

export class Fd3MuxClient {
  private readonly channels = new Map<number, Channel>();
  private readonly fd: number;
  private nextId = 1;
  private writes = Promise.resolve();
  private failure?: Error;

  constructor(
    fd = 3,
    private readonly maxStreamBufferBytes = 8 * 1024 * 1024,
  ) {
    if (!Number.isSafeInteger(maxStreamBufferBytes) || maxStreamBufferBytes < 1)
      throw new Error("Invalid FD 3 stream buffer size");
    this.fd = fd;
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
    const frame = Buffer.alloc(9 + (data?.length ?? 0));
    frame.writeUInt32LE(id);
    frame[4] = op;
    frame.writeUInt32LE(frame.length - 9, 5);
    if (data) frame.set(data, 9);
    this.writes = this.writes.then(() => writeAll(this.fd, frame));
    return this.writes;
  }

  private async receive(): Promise<void> {
    const reader = Bun.file(this.fd).stream().getReader();
    let pending = Buffer.alloc(0);
    try {
      for (;;) {
        const { done, value } = await reader.read();
        if (done) throw new Error("FD 3 closed or truncated relay frame");
        pending = Buffer.concat([pending, value]);
        let offset = 0;
        while (pending.length - offset >= 9) {
          const id = pending.readUInt32LE(offset);
          const op = pending[offset + 4];
          const size = pending.readUInt32LE(offset + 5);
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
        pending = Buffer.from(pending.subarray(offset));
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
  private pending: Buffer = Buffer.alloc(0);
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
    this.pending = Buffer.concat([this.pending, next.value]);
    return true;
  }
  async through(separator: string): Promise<string> {
    let index = this.pending.indexOf(separator);
    while (index < 0) {
      if (this.pending.length > maxHeader || !(await this.fill())) throw new Error("Invalid HTTP delimiter");
      index = this.pending.indexOf(separator);
    }
    if (index > maxHeader) throw new Error("HTTP header too large");
    const value = this.pending.toString("latin1", 0, index);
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
  const parts = encoding ? input.chunks() : input.bytes(length === null ? undefined : Number(length));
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

export function createFd3PlatformFetch(fd = 3, maxStreamBufferBytes?: number): typeof fetch {
  const client = new Fd3MuxClient(fd, maxStreamBufferBytes);
  const send = async (url: Parameters<typeof fetch>[0], init?: Parameters<typeof fetch>[1]): Promise<Response> => {
    const request = new Request(url, init);
    if (request.url !== origin || (request.method !== "POST" && request.method !== "GET")) {
      throw new Error("Expected GET or POST /mcp");
    }
    const body = Buffer.from(await request.arrayBuffer());
    const head = [
      `${request.method} /mcp HTTP/1.1`,
      "Host: agentstudio-gateway.invalid",
      "Connection: close",
      "Content-Length: " + body.length,
    ];
    for (const [key, value] of request.headers) {
      if (["accept", "agentstudio-wire-version", "content-type"].includes(key)) {
        if (/[\r\n]/.test(value)) throw new Error("Invalid HTTP request header");
        head.push(key + ": " + value);
      }
    }
    const bytes = Buffer.concat([Buffer.from(head.join("\r\n") + "\r\n\r\n"), body]);
    const signal = init?.signal ?? request.signal;
    const input = new HttpInput(client.request(bytes, signal));
    try {
      return await responseFrom(input, signal);
    } catch (error) {
      await input.cancel(error);
      throw error;
    }
  };
  return Object.assign(send, {
    preconnect(): void {
      /* FD 3 is already connected. */
    },
  });
}
