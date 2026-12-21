import { ManualClockScheduler } from "../../tests/support/manual-clock-scheduler.ts";
import { describe, expect, test } from "bun:test";
import { createData } from "../../../../vendors/opencode/packages/client/src/solid/data.ts";
import { OpenCode, type OpenCodeEvent } from "#opencode-client";
import type { WaitingRequest } from "#app/approvals/central-approval-mapping";
import type { ApprovalGatewayPort } from "#app/approvals/session-approval-controller";
import { PromptEchoRows } from "#app/driving/prompt-echo-rows";
import { SessionDrivingController } from "#app/driving/session-driving-controller";
import { syntheticOrigin } from "#app/launch/launch-transport";
import { fakeGatewayPages } from "#app/opencode/fake-gateway-pages";
import { createOpenCodeShimWithController } from "#app/opencode/open-code-shim";
import { OpenCodeStream } from "#app/opencode/open-code-stream";
import { SessionPublicationGate } from "#app/opencode/publication-gate";
import { computeOwnedProjection, readStoreOwnedProjection } from "#app/plugins/canonical-projection";
import type { PluginWitnessCheckEvent } from "#app/plugins/generated-plugin-contract";
import type { GatewayCommandResult } from "#gateway/transport/gateway-client";

/**
 * The screen's expected projection against OpenCode's own `createData` store, fed by the real
 * shim over OpenCode's client and event stream (R53): what the shim shows beside the transcript
 * (Central's waiting approvals and questions, the queue bar, the Router's title) is in both, and
 * a change the shim never made shows as a mismatch.
 */

const SESSION = "ses_overlay";
const directory = "/overlay-fixture";
const NOW = 1_765_000_000_000;

const runTests: WaitingRequest = {
  kind: "providerApproval",
  requestId: "req-a",
  title: "Run the tests",
  description: "cargo nextest run",
  subject: "crates",
  options: [
    { id: 1, label: "Allow once", effect: "allow", lasts: "thisRequest", allowAlways: false },
    { id: 3, label: "Reject", effect: "decline", lasts: "thisRequest", allowAlways: false },
  ],
};

const colours: WaitingRequest = {
  kind: "providerQuestion",
  requestId: "req-q",
  prompt: "Which colours?",
  fields: [
    {
      kind: "multiChoice",
      fieldId: 5,
      label: "Colours",
      description: "Pick one or two",
      required: false,
      min: 1,
      max: 2,
      options: [
        { optionId: 1, label: "Red" },
        { optionId: 2, label: "Blue" },
      ],
    },
  ],
};

/** Lets `turns` turns of the event loop pass until `ready` holds; never reads a clock. */
async function until(what: string, ready: () => boolean, turns = 500): Promise<void> {
  for (let turn = 0; turn < turns; turn += 1) {
    if (ready()) return;
    await new Promise<void>((resolve) => setImmediate(resolve));
  }
  throw new Error(`never happened: ${what}`);
}

async function overlayScreen(options: { readonly gatewayAnswerTakesMs?: number } = {}) {
  const central: ApprovalGatewayPort = {
    list: async () => ({ status: "ready", items: [runTests, colours] }),
    decide: async () => ({ kind: "unavailable", reason: "not answered in this test" }),
  };
  // The screen's one clock, read by driving, the gate and the shim; it moves only when the
  // Gateway takes time to answer.
  let clockMs = NOW;
  const now = (): number => clockMs;
  // The queued prompt's answer, then the rename's.
  const answers: ((commandId: string) => GatewayCommandResult)[] = [
    (commandId) => {
      clockMs += options.gatewayAnswerTakesMs ?? 0;
      return {
        commandId,
        outcome: { kind: "onRecord", receipt: 1n },
        routerReply: { kind: "answered", ending: { kind: "queued", eventNumber: 1, order: 1, version: 1 } },
      };
    },
    (commandId) => ({ commandId, outcome: { kind: "onRecord", receipt: 2n } }),
  ];
  const echoRows = new PromptEchoRows();
  const events = new OpenCodeStream((): void => {}, { directory }, [], { echoRows });
  let draws = 0;
  const driving = new SessionDrivingController({
    port: {
      submit: async (_sessionId, request) =>
        (answers.shift() ?? ((commandId) => ({ commandId, outcome: { kind: "unreachable" } })))(request.requestId),
      interrupt: async (_sessionId, request) => ({ commandId: request.requestId, outcome: { kind: "unreachable" } }),
      status: async (_sessionId, commandId) => ({ commandId, outcome: { kind: "unreachable" } }),
    },
    clock: { now, callBoundPassed: () => new Promise((): void => {}) },
    randomBytes: (count) => new Uint8Array(count).fill((draws += 1)),
    echoRows,
    notify: (notice) => events.showNotice(notice, now()),
    trace: (): void => {},
    lifetime: new AbortController().signal,
  });

  const checks: PluginWitnessCheckEvent[] = [];
  const stale: string[] = [];
  const pages = fakeGatewayPages([
    {
      sequence: 1n,
      event: { kind: "itemStarted", item: { itemId: "msg_router_1", kind: { kind: "userMessage" }, text: "run it" } },
    },
  ]);
  const gate: SessionPublicationGate = new SessionPublicationGate({ scheduler: new ManualClockScheduler(),
    now,
    sessionId: SESSION,
    sessionTitle: "Overlay",
    binding: { machineId: "m", consumerId: "c", linkId: "l", attachmentId: "a", historyId: "h" },
    fallbackPauseMs: 0,
    pageReader: pages.reader,
    channel: {
      enabled: () => true,
      emitBegin: (begin) => queueMicrotask(() => gate.receiveWitnessAck({ ...begin, accepted: true })),
      // Answered from OpenCode's store once the test has let the store take the page.
      emitCheck: (check) => checks.push(check),
      emitStale: (_sessionId, reason) => stale.push(reason),
      publishLiveEvent: (sessionId, event) => events.publish(sessionId, event),
    },
  });
  const shim = createOpenCodeShimWithController({
    attached: { id: SESSION, title: "Overlay", workspace: { directory, projectId: "prj_overlay", name: "overlay" }, created: NOW },
    temporaryDirectory: "/tmp",
    publicationGate: gate,
    events,
    trace: (): void => {},
    driving,
    now,
    approvals: { gateway: central, scheduleSync: () => () => {} },
  });
  const shimFetch = (input: RequestInfo | URL, init?: RequestInit): Promise<Response> =>
    Promise.resolve(shim.fetch(new Request(input, init)));
  const api = OpenCode.make({ baseUrl: syntheticOrigin, fetch: shimFetch as typeof fetch });

  // OpenCode's store, fed by OpenCode's own client reading the shim's event stream.
  let deliver: (event: OpenCodeEvent) => void = (): void => {};
  const data = createData({
    api: () => api,
    directory,
    initialMessageLimit: () => 20,
    event: {
      on: () => () => {},
      listen: (handler) => {
        deliver = (event): void => handler({ name: event.type, details: event });
        return () => {};
      },
    },
  });
  const lifetime = new AbortController();
  let connected = false;
  void (async (): Promise<void> => {
    for await (const event of api.event.subscribe({ signal: lifetime.signal })) {
      if (event.type === "server.connected") connected = true;
      deliver(event);
    }
  })().catch((): void => {});
  await until("the event stream is open", () => connected);

  /** The store as the Stage 1 plugin reads it (`plugin-logic.ts`). */
  const storeProjection = () =>
    readStoreOwnedProjection(
      {
        session: {
          ...data.session,
          message: {
            ...data.session.message,
            list: (id: string) => data.session.message.list(id).filter((message) => message !== undefined),
          },
          form: { list: (id: string) => data.session.form.list(id) ?? [] },
          permission: { list: (id: string) => data.session.permission.list(id) ?? [] },
          get: (id: string) => {
            const stored = data.session.get(id);
            return stored ? { id: stored.id, title: stored.title ?? "", revert: stored.revert } : undefined;
          },
        },
      },
      SESSION,
    );
  const expectedDigest = (): string => {
    const expected = computeOwnedProjection(gate.currentExpectedSnapshot());
    return expected.ok ? expected.digest : "unreadable";
  };
  const storeDigest = (): string => {
    const actual = storeProjection();
    return actual.ok ? actual.digest : "unreadable";
  };

  /** Loads the newest page as OpenCode does and answers its witness from the store. */
  const loadAndWitness = async (): Promise<void> => {
    const answered = checks.length;
    await data.session.message.sync(SESSION);
    await until("the page's witness check", () => checks.length > answered);
    for (const check of checks.slice(answered)) {
      const actual = storeProjection();
      gate.receiveWitnessAnswer({
        ...check,
        matched: actual.ok && actual.digest === check.expectDigest,
        actualDigest: actual.ok ? actual.digest : "",
      });
    }
    await until("the witness answer is taken", () => !gate.hasActiveUnwitnessedBody());
  };

  return {
    api,
    data,
    gate,
    stale,
    deliver: (event: unknown): void => deliver(event as OpenCodeEvent),
    expectedDigest,
    storeDigest,
    loadAndWitness,
    /** Page reads the Gateway answered: a second one is a reload. */
    pageReads: (): number => pages.calls.length,
    close: (): void => {
      lifetime.abort();
      shim.dispose();
    },
  };
}

/** The screen with a waiting approval and question, a queued prompt and a renamed title. */
async function screenWithEverythingBesideTheTranscript() {
  const screen = await overlayScreen();
  const { api, data } = screen;
  await data.session.sync(SESSION);
  await data.session.permission.sync(SESSION);
  await data.session.form.sync(SESSION);
  await api.session.prompt({ sessionID: SESSION, id: "msg_q1", text: "after this", delivery: "queue" });
  await api.session.update({ sessionID: SESSION, title: "Renamed by the Router" });
  await data.session.pending.sync(SESSION);
  await until(
    "the store holds the approval, question, queued prompt and title",
    () =>
      (data.session.permission.list(SESSION)?.length ?? 0) === 1 &&
      (data.session.form.list(SESSION)?.length ?? 0) === 1 &&
      data.session.pending.list(SESSION).length === 1 &&
      data.session.get(SESSION)?.title === "Renamed by the Router",
  );
  return screen;
}

describe("the screen's expected projection beside the transcript (R53, F3)", () => {
  test("waiting prompts, a queued prompt and a new title are witnessed as the store holds them, with no reload", async () => {
    // Arrange
    const screen = await screenWithEverythingBesideTheTranscript();
    try {
      // Act
      await screen.loadAndWitness();

      // Assert
      expect(screen.expectedDigest()).toBe(screen.storeDigest());
      expect(screen.stale).toEqual([]);
      expect(screen.gate.isPositionFrozen()).toBe(false);
      expect(screen.gate.getConfirmedPosition()).toBe(1n);
    } finally {
      screen.close();
    }
  });

  test("a queued prompt whose Gateway answer takes 17 ms is witnessed at the time the store admitted it, with no reload (review R1)", async () => {
    // Arrange: the session opened as OpenCode opens it; the clock moves while the Gateway
    // answers the queue request; the store learns of the prompt only from the shim's event.
    const screen = await overlayScreen({ gatewayAnswerTakesMs: 17 });
    try {
      await screen.data.session.sync(SESSION);
      await screen.data.session.pending.sync(SESSION);
      await screen.api.session.prompt({ sessionID: SESSION, id: "msg_q1", text: "after this", delivery: "queue" });
      await until("the store admits the queued prompt", () => screen.data.session.pending.list(SESSION).length === 1);

      // Act: the newest page loads and is witnessed with no pending re-read before it.
      await screen.loadAndWitness();

      // Assert
      expect(screen.stale).toEqual([]);
      expect(screen.gate.isPositionFrozen()).toBe(false);
      expect(screen.gate.getConfirmedPosition()).toBe(1n);
      expect(screen.pageReads()).toBe(1);
      expect(screen.expectedDigest()).toBe(screen.storeDigest());
      // One time for the row everywhere: when the screen sent it, before the Gateway answered.
      expect(screen.data.session.pending.list(SESSION)[0]?.time.created).toBe(NOW);
    } finally {
      screen.close();
    }
  });

  test("a prompt, question, queued row or title the shim never told the store still mismatches", async () => {
    // Arrange
    const screen = await screenWithEverythingBesideTheTranscript();
    await screen.loadAndWitness();
    const forgedForm = {
      id: "req-forged",
      sessionID: SESSION,
      title: "Forged",
      fields: [{ key: "field-1", type: "string", title: "Forged", required: false }],
    };
    const changes: readonly (readonly [string, unknown, unknown, () => boolean])[] = [
      [
        "an approval",
        { type: "permission.asked", data: { id: "req-forged", sessionID: SESSION, action: "Forged", resources: [], message: "", metadata: {} } },
        { type: "permission.replied", data: { sessionID: SESSION, requestID: "req-forged", reply: "reject" } },
        () => (screen.data.session.permission.list(SESSION)?.length ?? 0) === 2,
      ],
      [
        "a question",
        { type: "form.created", location: { directory }, data: { form: forgedForm } },
        { type: "form.cancelled", data: { sessionID: SESSION, id: "req-forged" } },
        () => (screen.data.session.form.list(SESSION)?.length ?? 0) === 2,
      ],
      [
        "a queued prompt",
        {
          type: "session.inbox.enqueued",
          created: NOW,
          data: { sessionID: SESSION, inboxID: "msg_forged", item: { type: "user", delivery: "queue", payload: { text: "forged" } } },
        },
        { type: "session.inbox.cancelled", data: { sessionID: SESSION, inboxID: "msg_forged" } },
        () => screen.data.session.pending.list(SESSION).length === 2,
      ],
      [
        "a title",
        { type: "session.renamed", data: { sessionID: SESSION, title: "Forged title" } },
        { type: "session.renamed", data: { sessionID: SESSION, title: "Renamed by the Router" } },
        () => screen.data.session.get(SESSION)?.title === "Forged title",
      ],
    ];

    for (const [what, change, undo, changed] of changes) {
      // Act
      screen.deliver(change);
      await until(`the store holds ${what}`, changed);
      const whileChanged = [screen.expectedDigest() === screen.storeDigest()];
      screen.deliver(undo);
      await until(`the store drops ${what}`, () => !changed());
      await until(`the store is back for ${what}`, () => screen.expectedDigest() === screen.storeDigest());

      // Assert
      expect(whileChanged, what).toEqual([false]);
    }
    screen.close();
  });
});

for (const path of ["alias", "refresh", "different id", "cancel"]) {
  test(`queued prompt and live assistant stay in OpenCode store order through ${path}`, async () => {
    const screen = await overlayScreen();
    const { gate, data, api } = screen;
    const ids = () => data.session.message.list(SESSION).map((message) => message?.id);
    const checkStore = () => {
      expect(screen.storeDigest()).not.toBe("unreadable");
      expect(screen.expectedDigest()).toBe(screen.storeDigest());
      expect(screen.stale).toEqual([]);
    };
    try {
      await data.session.sync(SESSION);
      await data.session.pending.sync(SESSION);
      await screen.loadAndWitness();
      const initial = ids();
      expect(initial).toHaveLength(1);
      await api.session.prompt({ sessionID: SESSION, id: "msg_q1", text: "after this", delivery: "queue" });
      await until("queue admission", () => ids().includes("msg_q1"));
      if (path === "refresh") {
        data.session.message.invalidate(SESSION);
        await screen.loadAndWitness();
        expect(screen.pageReads()).toBe(2);
      }
      expect(gate.hasLoadedMessage("msg_q1")).toBe(false);
      gate.onLiveEvent({
        kind: "entry", cursor: { epoch: 1n, sequence: 2n },
        entry: { kind: "assistant", id: "msg_a2", created: NOW + 1, text: "still busy", completed: true },
      });
      await until("live assistant", () => ids().includes("msg_a2"));
      expect(ids()).toEqual([...initial, "msg_q1", "msg_a2"]);
      checkStore();

      if (path === "cancel") {
        await api.session.inbox.cancel({ sessionID: SESSION, inboxID: "msg_q1" });
        await until("cancelled row", () => !ids().includes("msg_q1"));
        expect(ids()).toEqual([...initial, "msg_a2"]);
      } else {
        const id = path === "different id" ? "msg_router_q" : "msg_q1";
        gate.onLiveEvent({
          kind: "entry", cursor: { epoch: 1n, sequence: 3n },
          entry: { kind: "user", id, routerItemId: "router-q", created: NOW + 2, text: "after this" },
        });
        await until("Router delivery", () => ids().at(-1) === id && data.session.pending.list(SESSION).length === 0);
        expect(ids()).toEqual([...initial, "msg_a2", id]);
        expect(data.session.message.list(SESSION).at(-1)?.time.created).toBe(NOW + 2);
        expect(gate.routerItemIdFor(id)).toBe("router-q");
      }
      expect(gate.currentExpectedSnapshot().pending).toEqual([]);
      checkStore();
    } finally {
      screen.close();
    }
  });
}
