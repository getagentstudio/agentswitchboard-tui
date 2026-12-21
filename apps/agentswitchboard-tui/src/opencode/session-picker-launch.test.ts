import { ManualClockScheduler, createDeterministicEntropyPort } from "../../tests/support/manual-clock-scheduler.ts";
import type { CompositionTrace } from "#app/launch/launch-transport";
import { fixtureSession } from "#app/session/fixture-display";
import { createOpenCodeShimWithController } from "#app/opencode/open-code-shim";
import { OpenCodeStream } from "#app/opencode/open-code-stream";
import { expect, test } from "bun:test";
import { Effect } from "#gateway/effect-runtime";
import { createGatewayClient } from "#gateway/transport/gateway-client";
import { currentPicker } from "#app/plugins/switchboard-stage1/picker-state";
import { prepareSessionPicker, runSessionPicker } from "#app/opencode/session-picker-launch";
import { syntheticOrigin, type InProcessFetch } from "#app/launch/launch-transport";
import type { AttachmentObservation } from "#app/session/session-attachment";
import { createGatewayAttachment } from "#app/session/gateway-attachment";

const serviceId = "01900000-0000-7000-8000-000000000060";
const first = {
  machineId: "m",
  sessionId: "first",
  title: "Fix\nparser",
  endpoint: { serviceId, endpointId: "claude-local" },
};
const second = {
  ...first,
  sessionId: "second",
  title: "Ship",
  endpoint: { serviceId, endpointId: "antigravity-local" },
};
const missing = { machineId: "m", sessionId: "missing", title: "No route" };
const list = { sessions: [first, missing, second], workspaceFilterApplied: false };

test("session_list keeps the workspace warning and exact routes and refuses ambiguous or missing selections", async () => {
  const query = { workspaceId: serviceId, titleFilter: "parser" };
  const calls: unknown[] = [];
  const platformFetch = Object.assign(async (_url: unknown, init?: RequestInit): Promise<Response> => {
    const { id, params } = JSON.parse(String(init?.body));
    calls.push(params);
    const value = params.name === "session_list" ? list : { accepted: true, currentSwitchNumber: 1 };
    return Response.json({
      jsonrpc: "2.0",
      id,
      result: {
        isError: false,
        content: [{ type: "text", text: JSON.stringify(value) }],
        structuredContent: value,
      },
    });
  }, globalThis.fetch);
  const client = createGatewayClient({ kind: "unixSocket", socketPath: "/test/socket", platformFetch });
  const signal = new AbortController().signal;
  const reply = await Effect.runPromise(client.listSessions(query, signal));
  const picker = prepareSessionPicker(reply, second.sessionId);
  const port = createGatewayAttachment(client, picker.endpointFor);
  await port.focus?.(second.sessionId, 1, signal);
  expect(calls).toEqual([
    { name: "session_list", arguments: query },
    {
      name: "session_focus",
      arguments: { target: { endpoint: second.endpoint, sessionId: second.sessionId }, switchNumber: 1 },
    },
  ]);
  expect(picker.filterUnavailable).toBe(true);
  expect(picker.rows[0]?.title).not.toContain("\n");
  expect(picker.rows[1]?.endpoint).toBeUndefined();
  expect(picker.endpointFor(first.sessionId)).toEqual(first.endpoint);
  expect(() => prepareSessionPicker(reply, "missing")).toThrow("no authoritative endpoint");
  expect(() => prepareSessionPicker(reply, "absent")).toThrow("no authoritative endpoint");
  expect(() => prepareSessionPicker({ sessions: [first, first] })).toThrow("ambiguous");
  expect(prepareSessionPicker({ sessions: [] }).rows).toEqual([]);
});

test("a picker has no open session until selection and concurrent reads share one attachment", async () => {
  let route: InProcessFetch | undefined;
  const opens: string[] = [];
  const picker = prepareSessionPicker(list);
  const clock = new ManualClockScheduler();
  await runSessionPicker({
    picker,
    temporary: "/isolated",
    trace: () => {},
    runtime: { clock, processId: 10, entropy: createDeterministicEntropyPort() },
    installRoute: (fetch): void => {
      route = fetch;
    },
    port: {
      async open(id) {
        opens.push(id);
        const endpoint = picker.endpointFor(id);
        const observations = new ReadableStream<AttachmentObservation>({
          start(controller): void {
            controller.enqueue({
              kind: "snapshot",
              snapshot: {
                session: {
                  id,
                  title: id,
                  created: 0,
                  workspace: { directory: "/", name: endpoint.endpointId, projectId: endpoint.serviceId },
                },
                cursor: { epoch: 1n, sequence: 0n },
                entries: [],
              },
            });
          },
        });
        return { kind: "attached", attachment: { observations, close(): void {} } };
      },
    },
    async runScreen(): Promise<void> {
      if (!route) throw new Error("No shim installed");
      currentPicker()?.ready();
      const fetchSession = route;
      const get = (path: string): Response | Promise<Response> =>
        fetchSession(new Request(syntheticOrigin + "/api/session" + path));
      const listed = await get("");
      expect((await listed.json()).data).toHaveLength(3);
      expect((await get("/missing/message")).status).toBe(404);
      expect(opens).toEqual([]);
      const reads = await Promise.all([get("/second/form"), get("/second/permission")]);
      expect(reads.map((response) => response.status)).toEqual([200, 200]);
      expect(opens).toEqual(["second"]);
      expect((await get("/first/form")).status).toBe(200);
      expect(opens).toEqual(["second", "first"]);
    },
  });
  expect(currentPicker()).toBeUndefined();
});

test("picker lists metadata but Home cannot create or drive an unattached session", async () => {
  const requested: string[] = [];
  const trace: CompositionTrace = (): void => {};
  const shim = createOpenCodeShimWithController({
    temporaryDirectory: "/isolated",
    initialListedSessions: [fixtureSession],
    events: new OpenCodeStream(trace, { directory: "/" }),
    trace,
    ensureSessionAttached: async (id): Promise<boolean> => {
      requested.push(id);
      return false;
    },
  });
  try {
    const list = await shim.fetch(new Request(syntheticOrigin + "/api/session"));
    expect((await list.json()).data.map((row: { id: string }) => row.id)).toEqual([fixtureSession.id]);
    const home = await shim.fetch(new Request(syntheticOrigin + "/api/session", { method: "POST", body: "{}" }));
    expect(home.status).toBe(400);
    const base = syntheticOrigin + "/api/session/" + fixtureSession.id;
    const prompt = await shim.fetch(new Request(base + "/prompt", { method: "POST", body: "{}" }));
    expect(prompt.status).toBe(404);
    expect(requested).toEqual([]);
    expect((await shim.fetch(new Request(base + "/message"))).status).toBe(404);
    expect(requested).toEqual([fixtureSession.id]);
  } finally {
    shim.dispose();
  }
});
