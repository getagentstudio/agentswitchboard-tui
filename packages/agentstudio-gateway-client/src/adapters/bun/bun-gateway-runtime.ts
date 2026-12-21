import type { GatewayIdGenerator } from "#gateway/transport/gateway-http-transport";

export function createSystemGatewayIdGenerator(): GatewayIdGenerator {
  return { nextRequestId: (): string => crypto.randomUUID() };
}

export function captureRuntimeFetch(): typeof fetch {
  return globalThis.fetch;
}
