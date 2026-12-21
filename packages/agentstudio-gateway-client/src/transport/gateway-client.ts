import { createBunFd3Transport } from "#gateway/adapters/bun/bun-fd3-transport";
import { createBunUnixTransport } from "#gateway/adapters/bun/bun-unix-transport";
import { captureRuntimeFetch, createSystemGatewayIdGenerator } from "#gateway/adapters/bun/bun-gateway-runtime";
import { createFetchHttpTransport, type FetchHttpTransportOptions } from "#gateway/transport/fetch-http-transport";
import { createPortableGatewayClient, type GatewayClient, type GatewayTraceEvent } from "#gateway/transport/gateway-client-core";
import type { GatewayHttpTransport } from "#gateway/transport/gateway-http-transport";
import type { GatewayExtCalls } from "#gateway/transport/gateway-ext-calls";

export * from "#gateway/transport/gateway-client-core";
export type { GatewayHttpTransport, GatewayHttpRequest } from "#gateway/transport/gateway-http-transport";
export { createFetchHttpTransport };

export type GatewayTransport =
  | { readonly kind: "httpTransport"; readonly transport: GatewayHttpTransport }
  | (Omit<FetchHttpTransportOptions, "fetchImpl"> & { readonly kind: "http"; readonly fetchImpl?: typeof fetch })
  | { readonly kind: "unixSocket"; readonly socketPath: string; readonly platformFetch?: typeof fetch }
  | {
      readonly kind: "fd3Relay";
      readonly fd?: number;
      readonly maxStreamBufferBytes?: number;
      readonly platformFetch?: never;
      readonly socketPath?: never;
    };

export type GatewayClientOptions = (
  | GatewayTransport
  | {
      readonly kind?: never;
      readonly socketPath: string;
      readonly platformFetch: typeof fetch;
    }
) & { readonly trace?: (event: GatewayTraceEvent) => void };

function assertNever(_options: never): never {
  throw new Error("Unsupported gateway transport");
}

function selectTransport(options: GatewayClientOptions): GatewayHttpTransport {
  switch (options.kind) {
    case "httpTransport":
      return options.transport;
    case "http":
      return createFetchHttpTransport({ ...options, fetchImpl: options.fetchImpl ?? captureRuntimeFetch() });
    case "fd3Relay":
      return createBunFd3Transport(options);
    case "unixSocket":
    case undefined:
      return createBunUnixTransport(options);
    default:
      return assertNever(options);
  }
}

export function createGatewayClient(options: GatewayClientOptions): GatewayClient & GatewayExtCalls {
  return createPortableGatewayClient({
    transport: selectTransport(options),
    nextRequestId: createSystemGatewayIdGenerator().nextRequestId,
    trace: options.trace,
  });
}
