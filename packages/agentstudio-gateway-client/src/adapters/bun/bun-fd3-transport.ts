import { write } from "node:fs";
import {
  createFd3FetchOverChannel,
  createFd3HttpTransport,
  Fd3MuxClient,
  type Fd3ByteChannel,
} from "#gateway/transport/fd3-mux-protocol";
import type { GatewayHttpTransport } from "#gateway/transport/gateway-http-transport";

async function writeAll(fd: number, frame: Uint8Array): Promise<void> {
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

export function createBunFd3ByteChannel(fd = 3): Fd3ByteChannel {
  return {
    readStream: () => Bun.file(fd).stream(),
    writeAll: (frame) => writeAll(fd, frame),
  };
}

export class BunFd3MuxClient extends Fd3MuxClient {
  constructor(fd = 3, maxStreamBufferBytes?: number) {
    super(createBunFd3ByteChannel(fd), maxStreamBufferBytes);
  }
}

export function createBunFd3Transport(
  options: {
    readonly fd?: number;
    readonly maxStreamBufferBytes?: number;
  } = {},
): GatewayHttpTransport {
  return createFd3HttpTransport(createBunFd3ByteChannel(options.fd), options.maxStreamBufferBytes);
}

export function createFd3PlatformFetch(fd = 3, maxStreamBufferBytes?: number): typeof fetch {
  return createFd3FetchOverChannel(createBunFd3ByteChannel(fd), maxStreamBufferBytes);
}
