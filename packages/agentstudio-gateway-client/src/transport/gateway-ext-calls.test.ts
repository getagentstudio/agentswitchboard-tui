import { test, expect } from "bun:test";
import { Effect } from "#gateway/effect-runtime";
import { createGatewayClient } from "#gateway/transport/gateway-client";
const endpoint = { endpointId: "claude-local", serviceId: "00000000-0000-4000-8000-000000000001" };
const target = { endpoint, sessionId: "ses_a" };
const machine = "01938a3e-7c2d-7a11-8b22-334455667741";
const args = {
  operationId: machine,
  targetMachineId: machine,
  endpoint,
  agentProgram: "claude",
  mode: "code",
  workingDirectory: "/project",
  workRoots: [],
  delegate: false,
  access: "writeRestricted",
} as const;

test("createSession rejects a foreign target or provider in an otherwise valid created reply", async () => {
  const other = { ...endpoint, endpointId: "other" };
  for (const mismatch of [{ target: { ...target, endpoint: other } }, { providerEndpoint: other }]) {
    const created = { status: "created", target, centralSessionId: machine, providerEndpoint: endpoint, ...mismatch };
    const platformFetch = Object.assign(async (_url: unknown, init?: RequestInit): Promise<Response> => {
      const { id, params } = JSON.parse(String(init?.body));
      expect(params.name).toBe("session_create");
      expect(params.arguments.endpoint).toEqual(endpoint);
      return Response.json({
        jsonrpc: "2.0",
        id,
        result: {
          content: [{ type: "text", text: JSON.stringify(created) }],
          structuredContent: created,
          isError: false,
        },
      });
    }, globalThis.fetch);
    const client = createGatewayClient({ socketPath: "/test", platformFetch });
    await expect(Effect.runPromise(client.createSession(args, new AbortController().signal))).rejects.toThrow(
      "Unexpected session endpoint",
    );
  }
});

test("strict gateway extension calls reject bad IDs before transport and excess reply fields", async () => {
  const calls: string[] = [];
  const created = { status: "created", target, centralSessionId: machine, providerEndpoint: endpoint } as const;
  let response: unknown = created;
  const platformFetch = Object.assign(async (_url: unknown, init?: RequestInit): Promise<Response> => {
    const { id, params } = JSON.parse(String(init?.body));
    calls.push(params.name);
    return Response.json({
      jsonrpc: "2.0",
      id,
      result: {
        content: [{ type: "text", text: JSON.stringify(response) }],
        structuredContent: response,
        isError: false,
      },
    });
  }, globalThis.fetch);
  const client = createGatewayClient({ socketPath: "/test", platformFetch });
  const signal = new AbortController().signal;
  for (const bad of [
    { operationId: machine.toUpperCase() },
    { workspaceId: "not-v7" },
    { targetMachineId: endpoint.serviceId },
    { delegate: true },
    { extra: true },
  ]) {
    await expect(Effect.runPromise(client.createSession({ ...args, ...bad }, signal))).rejects.toThrow();
  }
  expect(calls).toEqual([]);
  expect(await Effect.runPromise(client.createSession(args, signal))).toEqual(created);
  response = { status: "unavailable", reason: "offline", extra: true };
  await expect(Effect.runPromise(client.sessionCapabilities(target, signal))).rejects.toThrow();
  const found = { status: "ready", entries: [{ path: "a", entryType: "file" }], truncated: false } as const;
  response = found;
  expect(await Effect.runPromise(client.findSessionFiles({ target, limit: 1, query: "a" }, signal))).toEqual(found);
  expect(calls).toEqual(["session_create", "session_capabilities", "session_fs_find"]);
});
