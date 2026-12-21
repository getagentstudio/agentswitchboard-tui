import {
  GATEWAY_SYNTHETIC_ORIGIN,
  type GatewayHttpTransport,
} from "#gateway/transport/gateway-http-transport";

export interface BunUnixTransportOptions {
  readonly socketPath: string;
  readonly platformFetch?: typeof fetch;
}

export function createBunUnixTransport(options: BunUnixTransportOptions): GatewayHttpTransport {
  // The launch guard replaces global fetch before the first screen request.
  const boundFetch = options.platformFetch ?? globalThis.fetch;
  return {
    transportLabel: "the local Gateway socket",
    send({ path, method, headers, body, signal }): Promise<Response> {
      return boundFetch(GATEWAY_SYNTHETIC_ORIGIN + path, {
        unix: options.socketPath,
        method,
        headers,
        body,
        signal,
        timeout: false,
        redirect: "error",
      });
    },
  };
}
