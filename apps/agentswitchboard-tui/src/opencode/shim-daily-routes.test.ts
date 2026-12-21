import { ManualClockScheduler, createDeterministicEntropyPort } from "../../tests/support/manual-clock-scheduler.ts";
import { currentPicker } from "#app/plugins/switchboard-stage1/picker-state";
import { test, expect } from "bun:test";
import { createGatewayClient } from "#gateway/transport/gateway-client";
import { createGatewayAttachment } from "#app/session/gateway-attachment";
import { PromptEchoRows } from "#app/driving/prompt-echo-rows";
import { SessionDrivingController } from "#app/driving/session-driving-controller";
import { fixtureEndpoint as endpoint, fixtureSession } from "#app/session/fixture-display";
import { prepareSessionPicker, runSessionPicker } from "#app/opencode/session-picker-launch";
import { OpenCodeStream } from "#app/opencode/open-code-stream";
import { DailyRoutes } from "#app/opencode/shim-daily-routes";
import { SessionAliasMap } from "#app/opencode/shim-session-aliases";
import { syntheticOrigin, type InProcessFetch } from "#app/launch/launch-transport";
import type { Capabilities } from "#app/driving/prompt-parts-validation";
import type { SessionInfo } from "#opencode-client";
import { createOpenCodeShimWithController } from "#app/opencode/open-code-shim";
import { okPageReply, fakeGatewayPages } from "#app/opencode/fake-gateway-pages";
import { renderSessionGate } from "#app/opencode/render-session-gate";

const machineId = "01938a3e-7c2d-7a11-8b22-334455667741";
const listed = ["first", "second"].map((sessionId) => ({ endpoint, machineId, sessionId, title: sessionId }));
const root = "/workspace/demo";
const cap: Capabilities = {
  agentName: "Claude",
  agentVersion: "fixture",
  agentProgram: "claude",
  remoteWorkingDirectory: root,
  createTarget: {
    targetMachineId: machineId,
    endpoint,
    agentProgram: "claude",
    defaultWorkingDirectory: root,
    defaultAccess: "writeRestricted",
    defaultMode: "code",
  },
  supportsCreate: true,
  supportsAttachments: true,
  supportsStructuredStaging: true,
  supportsEffortInPrompt: true,
  supportsFileSearch: true,
  supportsSkills: true,
  supportsSlashCommands: true,
  currentMode: "code",
  currentModel: "m",
  models: [
    { id: "m", efforts: ["high"] },
    { id: "other", efforts: ["low"] },
  ],
  modes: ["code", "plan"],
  skills: ["review", "unsafe name"],
  commands: ["review-diff", "shell", "/bad"],
  sizeBounds: {
    maxPromptBytes: 4194304,
    maxAttachmentBytes: 3000000,
    maxParts: 32,
    allowedMediaTypes: ["image/png"],
    measured: false,
  },
};

function api(route: InProcessFetch) {
  return async (path: string, body?: unknown): Promise<Response> =>
    route(
      new Request(
        syntheticOrigin + "/api/" + path,
        body === undefined ? {} : { method: "POST", body: JSON.stringify(body) },
      ),
    );
}

test("non-first picker creation retries one operation, keeps the alias and sends structured prompts to the Router ID", async () => {
  const picker = prepareSessionPicker({ sessions: listed });
  const calls: { name: string; arguments: Record<string, unknown> }[] = [];
  const trace: Readonly<Record<string, string | number | boolean>>[] = [];
  const platformFetch = Object.assign(async (_url: unknown, init?: RequestInit): Promise<Response> => {
    const { id, params } = JSON.parse(String(init?.body));
    calls.push(params);
    const args = params.arguments;
    const reply = (data: unknown): Response =>
      Response.json({
        jsonrpc: "2.0",
        id,
        result: { isError: false, content: [{ type: "text", text: JSON.stringify(data) }], structuredContent: data },
      });
    switch (params.name) {
      case "provider_session_inspect":
        return reply({
          target: args.target,
          history: "available",
          readiness: { kind: "live", historyId: "h", savedHead: "0", routerRunId: "r" },
        });
      case "session_read_page":
        return reply({ ...okPageReply({ asOf: 0n, items: [] }), target: args.target });
      case "events_observe":
        return new Response(
          new ReadableStream({
            start(controller) {
              init?.signal?.addEventListener("abort", () => controller.close(), { once: true });
              controller.enqueue(
                new TextEncoder().encode('event: snapshotEnd\ndata: {"cursor":{"epoch":"1","sequence":"0"}}\n\n'),
              );
            },
          }),
          { headers: { "content-type": "text/event-stream" } },
        );
      case "session_capabilities":
        return reply({
          status: "ready",
          capabilities: {
            ...cap,
            createTarget: { ...cap.createTarget, defaultWorkingDirectory: "/work/" + args.target.sessionId },
          },
        });
      case "session_create":
        return reply({
          status: "created",
          target: { endpoint, sessionId: "router-id" },
          providerEndpoint: endpoint,
          centralSessionId: machineId,
        });
      case "session_focus":
        return reply({ accepted: true, currentSwitchNumber: args.switchNumber });
      case "session_fs_find":
        return reply({ status: "ready", entries: [{ path: "src/main.rs", entryType: "file" }], truncated: false });
      case "session_command_submit":
        return reply({ commandId: args.request.requestId, outcome: { kind: "onRecord", receipt: 5 } });
      default:
        throw new Error("unexpected tool " + params.name);
    }
  }, globalThis.fetch);
  const port = createGatewayAttachment(createGatewayClient({ socketPath: "/fake", platformFetch }), picker.endpointFor);
  let route: InProcessFetch = () => new Response(null, { status: 500 });
  const clock = new ManualClockScheduler();
  clock.setEpochMs(1200);
  await runSessionPicker({
    picker,
    port,
    runtime: { clock, processId: 10, entropy: createDeterministicEntropyPort() },
    temporary: "/private",
    trace: (e) => trace.push(e),
    installRoute: (r) => {
      route = r;
    },
    runScreen: async () => {
      const request = api(route);
      const dir = "/claude-local/second",
        q = "?location[directory]=" + dir + "&location[workspaceID]=ws";
      for (const row of listed) {
        const page = request("session/" + row.sessionId + "/message");
        await clock.tick(31);
        expect((await page).status).toBe(200);
      }
      currentPicker()?.ready();
      const location = await (await request("location" + q)).json();
      expect(location.directory).toBe(dir);
      expect(location.project.directory).toBe(dir);
      const models = await (await request("model" + q)).json();
      expect(models.location).toEqual({ directory: dir, workspaceID: "ws" });
      expect(models.data[0].variants).toEqual([{ id: "high" }]);
      expect((await (await request("command" + q)).json()).data).toEqual([{ name: "review-diff" }]);
      expect((await (await request("skill" + q)).json()).data.map((s: { id: string }) => s.id)).toEqual(["review"]);
      const args = {
        id: "ses_screen",
        location: { directory: dir },
        model: { id: "m", providerID: "switchboard" },
        agent: "code",
      };
      for (const bad of [{ permissions: [] }, { parentID: "other" }, { location: { directory: "/" } }])
        expect((await request("session", { ...args, ...bad })).status).toBe(400);
      for (let i = 0; i < 2; i++) {
        const response = await request("session", args);
        expect(await response.json()).toMatchObject({
          data: { id: "ses_screen", location: { directory: "/claude-local/ses_screen" } },
        });
      }
      const creates = calls.filter((x) => x.name === "session_create");
      expect(creates).toHaveLength(2);
      expect(creates[0].arguments).toEqual(creates[1].arguments);
      expect(creates[0].arguments).toMatchObject({
        workingDirectory: "/work/second",
        delegate: false,
        access: "writeRestricted",
      });
      const before = calls.length;
      const path = "session/ses_screen/";
      expect(
        (await request(path + "model", { model: { providerID: "switchboard", id: "other", variant: "low" } })).status,
      ).toBe(204);
      expect((await request(path + "agent", { agent: "plan" })).status).toBe(204);
      expect(calls.length).toBe(before);
      const childQuery = "?location[directory]=/claude-local/ses_screen";
      expect((await (await request("model/default" + childQuery)).json()).data.id).toBe("other");
      const files = await (await request("fs/find" + childQuery + "&query=src")).json();
      expect(files).toEqual({ location: { directory: root }, data: [{ path: "src/main.rs", type: "file" }] });
      const content = {
        text: "check",
        skills: [{ id: "review" }],
        files: [
          { uri: "file://" + root + "/src/main.rs", source: { uri: "file:///private" } },
          { uri: "data:image/png;base64,YQ==", name: "proof.png" },
        ],
      };
      const sent = await request(path + "prompt", { ...content, id: "msg_a" });
      expect((await sent.json()).data.payload.text).toBe(
        "check\n[skill:review]\n[file:src/main.rs]\n[attachment:proof.png]",
      );
      expect((await request(path + "command", { name: "review-diff", text: "go" })).status).toBe(204);
      for (const body of [
        { name: "review-diff", text: "x".repeat(384 * 1024) },
        { name: "shell", text: "" },
        { name: "missing", text: "" },
      ])
        expect((await request(path + "command", body)).status).toBe(400);
      const sentCalls = calls.filter((c) => c.name === "session_command_submit");
      expect(sentCalls).toHaveLength(2);
      for (const [index, call] of sentCalls.entries()) {
        expect(call.arguments).toMatchObject({
          target: { endpoint, sessionId: "router-id" },
          request: {
            action: {
              kind: index ? "slashCommand" : "autoPrompt",
              settings: { model: "other", mode: "plan", effort: "low" },
            },
          },
        });
        expect(JSON.stringify(call)).not.toContain("/private");
      }
      expect(trace.filter((e) => e.kind === "selection-event")).toEqual([]);
      expect(
        trace.filter((e) => e.kind === "catalog-updated" && e.directory === "/claude-local/ses_screen"),
      ).toHaveLength(5);
    },
  });
});

test("loading siblings preserve a catalog, loaded disagreement falls back and warns only once", async () => {
  const directory = "/same",
    sessions = new Map<string, SessionInfo>();
  for (const id of ["a", "b"])
    sessions.set(id, {
      id,
      location: { directory },
      title: id,
      projectID: "p",
      cost: 0,
      time: { created: 0, updated: 0 },
      tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
    });
  let warnings = 0;
  const events = new OpenCodeStream(
    (event) => {
      if (event.kind === "driving-notice") warnings++;
    },
    { directory },
  );
  const second = Promise.withResolvers<void>();
  const routes = new DailyRoutes({
    sessions,
    aliases: new SessionAliasMap(() => 0),
    events,
    defaultDirectory: directory,
    now: () => 0,
    created: async () => {},
    countRefusal: () => {},
    trace: () => {},
    workspace: {
      capabilities: async (id) => {
        if (id === "b") await second.promise;
        return { status: "ready", capabilities: { ...cap, agentName: id, supportsEffortInPrompt: false } };
      },
      createSession: async () => {
        throw new Error("unexpected create");
      },
      fsFind: async () => {
        throw new Error("unexpected search");
      },
    },
  });
  const get = async (name: string): Promise<Response> =>
    routes.get("/api/" + name, new URLSearchParams(), new AbortController().signal);
  await routes.load("a");
  const loading = routes.load("b");
  expect((await (await get("model")).json()).data[0]).toMatchObject({ id: "m", variants: [] });
  second.resolve();
  await loading;
  expect((await (await get("model")).json()).data[0].id).toBe("switchboard");
  expect((await get("fs/find")).status).toBe(400);
  expect((await get("fs/find")).status).toBe(400);
  expect(warnings).toBe(1);
  routes.close();
});

test("an unavailable catalog still lets a large plain prompt reach the gateway once after confirmation", async () => {
  const calls: string[] = [];
  const text = "a".repeat(400_000);
  const platformFetch = Object.assign(async (_url: unknown, init?: RequestInit): Promise<Response> => {
    const { id, params } = JSON.parse(String(init?.body));
    calls.push(params.name);
    const data =
      params.name === "session_capabilities"
        ? { status: "unavailable", reason: "No workspace extension" }
        : { commandId: params.arguments.request.requestId, outcome: { kind: "onRecord", receipt: 17 } };
    if (params.name === "session_command_submit") {
      expect(params.arguments.target).toEqual({ endpoint, sessionId: fixtureSession.id });
      expect(params.arguments.request.action).toEqual({
        kind: "autoPrompt",
        parts: [{ kind: "text", text }],
        settings: {},
      });
    }
    return Response.json({
      jsonrpc: "2.0",
      id,
      result: { isError: false, content: [{ type: "text", text: JSON.stringify(data) }], structuredContent: data },
    });
  }, globalThis.fetch);
  const port = createGatewayAttachment(createGatewayClient({ socketPath: "/fake", platformFetch }), endpoint);
  const echoRows = new PromptEchoRows();
  const events = new OpenCodeStream(() => {}, fixtureSession.workspace, [], { echoRows });
  const gate = renderSessionGate({ scheduler: new ManualClockScheduler(), events, now: () => 1000, trace: () => {}, witness: () => false })(
    fixtureSession,
    1n,
    fakeGatewayPages([]).reader,
  );
  const driving = new SessionDrivingController({
    port: port.driving,
    echoRows,
    clock: { now: () => 1000, callBoundPassed: () => new Promise(() => {}) },
    randomBytes: (n) => new Uint8Array(n),
    lifetime: new AbortController().signal,
    notify: () => {},
    trace: () => {},
  });
  const shim = createOpenCodeShimWithController({
    attached: fixtureSession,
    publicationGate: gate,
    temporaryDirectory: "/fixture",
    events,
    driving,
    workspaceExt: port.workspaceExt,
    trace: () => {},
  });
  try {
    const request = api(shim.fetch);
    const session = "session/" + fixtureSession.id;
    await request(session);
    const body = { id: "msg_large", text };
    const first = await request(session + "/prompt", body);
    expect(first.status).toBe(409);
    expect(await first.json()).toMatchObject({ _tag: "LargePrompt", message: expect.stringContaining("in pieces") });
    expect(calls).toEqual(["session_capabilities"]);

    const confirmed = await request(session + "/prompt", body);
    expect(confirmed.status).toBe(200);
    expect((await confirmed.json()).data).toMatchObject({ id: body.id, sessionID: fixtureSession.id, type: "user" });
    expect(calls).toEqual(["session_capabilities", "session_command_submit"]);
    expect(driving.commandStates()).toMatchObject([{ state: "recorded" }]);
  } finally {
    shim.dispose();
  }
});

test("built-in export refusal is repeated after the injected delay and compact refuses 409", async () => {
  const shown: string[] = [];
  const events = new OpenCodeStream(
    (event) => {
      if (event.kind === "driving-notice") shown.push(String(event.message));
    },
    { directory: "/" },
  );
  const gate = renderSessionGate({ scheduler: new ManualClockScheduler(), events, now: () => 0, trace: () => {}, witness: () => false })(
    fixtureSession,
    1n,
    fakeGatewayPages([]).reader,
  );
  const pending: (() => void)[] = [];
  const shim = createOpenCodeShimWithController({
    attached: fixtureSession,
    publicationGate: gate,
    temporaryDirectory: "/fixture",
    events,
    trace: () => {},
    scheduleNotice: (delay, show) => {
      expect(delay).toBe(50);
      pending.push(show);
    },
  });
  const request = api(shim.fetch);
  expect((await request("session/ses_fixture/compact", {})).status).toBe(409);
  expect(shown).toEqual(["Compaction is unavailable on this gateway"]);
  expect(pending).toHaveLength(0);
  expect((await request("experimental/session/ses_fixture/export")).status).toBe(400);
  expect(pending).toHaveLength(1);
  expect(shown).toHaveLength(2);
  shown.push("generic error");
  pending.at(-1)?.();
  expect(shown.at(-1)).toContain("Whole transcript");
  shim.dispose();
});
