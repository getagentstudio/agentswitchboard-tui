export const GATEWAY_MCP_PATH = "/mcp";
export const GATEWAY_SYNTHETIC_ORIGIN = "http://agentstudio-gateway.invalid";

export interface GatewayHttpRequest {
  readonly path: typeof GATEWAY_MCP_PATH;
  readonly method: "GET" | "POST";
  readonly headers: Readonly<Record<string, string>>;
  readonly body?: string;
  readonly signal: AbortSignal;
}

export interface GatewayHttpTransport {
  readonly transportLabel: string;
  send(request: GatewayHttpRequest): Promise<Response>;
}

export interface GatewayIdGenerator {
  nextRequestId(): string;
}
