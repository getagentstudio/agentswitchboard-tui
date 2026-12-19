import {
  GATEWAY_MCP_PATH,
  type GatewayHttpTransport,
} from "#gateway/transport/gateway-http-transport";

export interface FetchHttpTransportOptions {
  readonly endpointUrl: string;
  readonly fetchImpl: typeof fetch;
  readonly headers?: Readonly<Record<string, string>>;
  readonly transportLabel?: string;
}

const reserved = new Set([
  "host",
  "content-length",
  "transfer-encoding",
  "connection",
  "keep-alive",
  "te",
  "trailer",
  "upgrade",
  "proxy-connection",
  "proxy-authenticate",
  "proxy-authorization",
  "authorization",
  "cookie",
  "x-api-key",
  "agentstudio-wire-version",
  "content-type",
  "accept",
]);

function validateHeaders(headers: Readonly<Record<string, string>>, fixed: boolean): void {
  for (const [name, value] of Object.entries(headers)) {
    if (!/^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/.test(name) || /[\r\n\0]/.test(value))
      throw new Error("Invalid gateway header");
    if (fixed && reserved.has(name.toLowerCase())) throw new Error("Reserved gateway header");
  }
}

export function createFetchHttpTransport(options: FetchHttpTransportOptions): GatewayHttpTransport {
  const url = new URL(options.endpointUrl);
  // Check the spelling too. URL parsing alone expands shortened or numeric IPv4 addresses.
  const host = /^http:\/\/(\[[^\]]+\]|[^:/?#]+)(?=[:/?#]|$)/i.exec(options.endpointUrl)?.[1];
  const loopback =
    host === url.hostname &&
    (host === "[::1]" || /^127(?:\.(?:25[0-5]|2[0-4]\d|1?\d?\d)){3}$/.test(host));
  if (url.protocol !== "https:" && !(url.protocol === "http:" && loopback))
    throw new Error("Gateway requires HTTPS or literal HTTP loopback");
  if (url.username || url.password) throw new Error("Gateway URL cannot contain credentials");
  if (url.search || url.hash || url.href.endsWith("?") || url.href.endsWith("#"))
    throw new Error("Unexpected gateway query or fragment");
  if (url.pathname === "/" || url.pathname === "") url.pathname = GATEWAY_MCP_PATH;
  const targetUrl = url.href;
  const fixedHeaders = { ...options.headers };
  validateHeaders(fixedHeaders, true);
  const { fetchImpl } = options;
  return {
    transportLabel: options.transportLabel ?? "the HTTP Gateway",
    async send({ method, headers, body, signal }): Promise<Response> {
      const protocolHeaders = { ...headers };
      validateHeaders(protocolHeaders, false);
      return fetchImpl(targetUrl, {
        method,
        headers: { ...fixedHeaders, ...protocolHeaders },
        body,
        redirect: "error",
        signal,
      });
    },
  };
}
