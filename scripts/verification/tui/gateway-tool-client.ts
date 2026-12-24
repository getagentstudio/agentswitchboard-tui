// Call one gateway tool over its private Unix socket, the way the native UI does.
// Only the fixture gateway and the staged gateway admit this process as a peer.
import assert from "node:assert/strict";

export const fixtureEndpoint = {
  serviceId: "00000000-0000-4000-8000-000000000001",
  endpointId: "claude-local",
} as const;

export interface SessionTarget {
  readonly endpoint: { readonly serviceId: string; readonly endpointId: string };
  readonly sessionId: string;
}

export function fixtureSession(sessionId: string): SessionTarget {
  return { endpoint: fixtureEndpoint, sessionId };
}

export const primarySession = fixtureSession("ses_fixture");
export const secondSession = fixtureSession("ses_fixture_second");

export type JsonObject = { readonly [key: string]: unknown };

export function jsonObject(value: unknown, label: string): JsonObject {
  assert(value && typeof value === "object" && !Array.isArray(value), `${label} is not an object`);
  return Object.fromEntries(Object.entries(value));
}

export interface ToolAnswer {
  readonly httpStatus: number;
  /** The tool's own answer. Absent when the gateway refused the request itself. */
  readonly content?: JsonObject;
  readonly body: string;
}

/** Byte length of the JSON body a call with these arguments puts on the wire. */
export function toolRequestBody(tool: string, argumentsValue: unknown): string {
  return JSON.stringify({
    jsonrpc: "2.0",
    id: "1",
    method: "tools/call",
    params: { name: tool, arguments: argumentsValue },
  });
}

export async function callGatewayTool(
  socket: string,
  tool: string,
  argumentsValue: unknown,
): Promise<ToolAnswer> {
  const response = await fetch("http://agentstudio-gateway.invalid/mcp", {
    unix: socket,
    method: "POST",
    headers: {
      accept: "application/json",
      "agentstudio-wire-version": "1",
      connection: "close",
      "content-type": "application/json",
    },
    body: toolRequestBody(tool, argumentsValue),
    signal: AbortSignal.timeout(20_000),
  });
  const body = await response.text();
  return { httpStatus: response.status, body, content: structuredContent(body) };
}

export function structuredContent(body: string): JsonObject | undefined {
  try {
    const envelope = jsonObject(JSON.parse(body), "envelope");
    const result = jsonObject(envelope.result, "result");
    return jsonObject(result.structuredContent, "structuredContent");
  } catch {
    return undefined;
  }
}

const counterNames = [
  "pageRequestsTotal",
  "sourceReadsTotal",
  "sourceCancelsTotal",
  "searchRequestsTotal",
  "activeSlots",
  "copyBytesCurrent",
  "copyBytesPeak",
  "unloadedChangesCurrent",
  "dirtyRangesMarkedTotal",
  "sessionsCached",
] as const;
export type GatewayCounters = Readonly<Record<(typeof counterNames)[number], number>>;

export function parseGatewayCounters(content: JsonObject | undefined): GatewayCounters {
  assert(content, "gateway_stats has no structured answer");
  const read = (name: (typeof counterNames)[number]): number => {
    const value = content[name];
    assert(typeof value === "number" && Number.isSafeInteger(value) && value >= 0, `bad ${name}`);
    return value;
  };
  return {
    pageRequestsTotal: read("pageRequestsTotal"),
    sourceReadsTotal: read("sourceReadsTotal"),
    sourceCancelsTotal: read("sourceCancelsTotal"),
    searchRequestsTotal: read("searchRequestsTotal"),
    activeSlots: read("activeSlots"),
    copyBytesCurrent: read("copyBytesCurrent"),
    copyBytesPeak: read("copyBytesPeak"),
    unloadedChangesCurrent: read("unloadedChangesCurrent"),
    dirtyRangesMarkedTotal: read("dirtyRangesMarkedTotal"),
    sessionsCached: read("sessionsCached"),
  };
}

export async function gatewayCounters(socket: string): Promise<GatewayCounters> {
  return parseGatewayCounters((await callGatewayTool(socket, "gateway_stats", {})).content);
}
