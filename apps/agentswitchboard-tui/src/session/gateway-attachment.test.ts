import { ManualClockScheduler } from "../../tests/support/manual-clock-scheduler.ts";
import { expect, test } from "bun:test";
import { Effect } from "#gateway/effect-runtime";
import { GatewayCallError, type GatewayClient } from "#gateway/transport/gateway-client";
import type { GatewayFrame, GatewayRecord, GatewayTarget } from "#gateway/transport/gateway-frames";
import type { InspectSession } from "#gateway/contract/generated-contract";
import { OpenCodeStream } from "#app/opencode/open-code-stream";
import { SessionPublicationGate } from "#app/opencode/publication-gate";
import { fakeGatewayPages, okPageReply } from "#app/opencode/fake-gateway-pages";
import { createGatewayAttachment } from "#app/session/gateway-attachment";
import { fixtureSession } from "#app/session/fixture-display";
import { SessionProjection } from "#app/session/session-projection";

const target: GatewayTarget = {
  endpoint: { serviceId: "00000000-0000-4000-8000-000000000001", endpointId: "claude-local" },
  sessionId: "ses_fixture",
};

const inspection: typeof InspectSession.Type = {
  target,
  history: "available",
  readiness: { kind: "live", historyId: "history-1", savedHead: "41", routerRunId: "run-1" },
};

function createControlledClient(...observations: readonly GatewayFrame[]): GatewayClient {
  async function* feed(): AsyncGenerator<GatewayFrame> {
    yield* observations;
  }
  return {
    inspect: () => Effect.succeed(inspection),
    observe: () => Effect.succeed(feed()),
    readPage: () => Effect.succeed(okPageReply({ asOf: 1n, items: [] })),
    search: () => Effect.succeed({ kind: "ok", hits: [], truncated: false }),
    listSessions: () => Effect.die("unexpected session list"),
    listWaitingApprovals: () => Effect.die("unexpected listWaitingApprovals"),
    decideApproval: () => Effect.die("unexpected decideApproval"),
    submitCommand: () => Effect.die("unexpected submitCommand"),
    interruptCommand: () => Effect.die("unexpected interruptCommand"),
    commandStatus: () => Effect.die("unexpected commandStatus"),
    readBodyRange: () => Effect.die("unexpected readBodyRange"),
    stats: () => Effect.die("stats are not part of this check"),
    focusSession: (_target, switchNumber) =>
      Effect.succeed({ accepted: true, currentSwitchNumber: BigInt(switchNumber) }),
  };
}

test("every target the attachment names, its focus included, is on the endpoint it was given (M11)", async (): Promise<void> => {
  // Arrange: a second machine's endpoint, and a client that records the targets it is asked for.
  const otherMachine = { serviceId: "00000000-0000-4000-8000-0000000000b2", endpointId: "codex-remote" };
  const targets: GatewayTarget[] = [];
  const base = createControlledClient({ kind: "snapshotEnd", cursor: cursor(1n) });
  const client: GatewayClient = {
    ...base,
    inspect: (asked) => {
      targets.push(asked);
      return Effect.succeed({ ...inspection, target: asked });
    },
    observe: (asked, signal) => {
      targets.push(asked);
      return base.observe(asked, signal);
    },
    focusSession: (asked, switchNumber, signal) => {
      targets.push(asked);
      return base.focusSession(asked, switchNumber, signal);
    },
  };
  const port = createGatewayAttachment(client, otherMachine);

  // Act
  const admission = await port.open("ses_on_other_machine");
  const answer = await port.focus?.("ses_on_other_machine", 1, AbortSignal.timeout(1_000));

  // Assert
  expect(admission.kind).toBe("attached");
  expect(answer).toEqual({ accepted: true, currentSwitchNumber: 1n });
  expect(targets).toEqual([
    { endpoint: otherMachine, sessionId: "ses_on_other_machine" },
    { endpoint: otherMachine, sessionId: "ses_on_other_machine" },
    { endpoint: otherMachine, sessionId: "ses_on_other_machine" },
  ]);
  if (admission.kind === "attached") admission.attachment.close();
});

const cursor = (sequence: bigint): { readonly epoch: bigint; readonly sequence: bigint } => ({
  epoch: 1n,
  sequence,
});

test("a session the Router reports running or only saved opens alike to its snapshot", async (): Promise<void> => {
  const readinesses: readonly (typeof InspectSession.Type)["readiness"][] = [
    { kind: "live", historyId: "history-1", savedHead: "41", routerRunId: "run-1" },
    { kind: "savedNotLoaded", historyId: "history-1", savedHead: "41" },
  ];
  for (const readiness of readinesses) {
    // Arrange
    const base = createControlledClient({ kind: "snapshotEnd", cursor: cursor(41n) });
    const client: GatewayClient = { ...base, inspect: () => Effect.succeed({ ...inspection, readiness }) };
    const port = createGatewayAttachment(client, target.endpoint);

    // Act
    const admission = await port.open(target.sessionId);

    // Assert
    expect(admission.kind).toBe("attached");
    if (admission.kind !== "attached") return;
    const reader = admission.attachment.observations.getReader();
    const first = await reader.read();
    expect(first.value).toMatchObject({ kind: "snapshot", snapshot: { session: { id: "ses_fixture" } } });
    reader.releaseLock();
    admission.attachment.close();
  }
});

test("a follow handed to another tab ends the observation but keeps the tab's page reads and searches (Gap C, R39)", async (): Promise<void> => {
  // Arrange: a client whose page reads and searches fail once their signal is aborted, as a
  // cancelled Gateway call does; the observation is handed off with `closed`.
  const base = createControlledClient({ kind: "snapshotEnd", cursor: cursor(1n) }, { kind: "ended", reason: "closed" });
  let observationSignal: AbortSignal | undefined;
  const client: GatewayClient = {
    ...base,
    observe: (asked, signal) => {
      observationSignal = signal;
      return base.observe(asked, signal);
    },
    readPage: (_asked, _query, signal) =>
      Effect.suspend(() =>
        signal.aborted
          ? Effect.fail(new GatewayCallError("page read aborted"))
          : Effect.succeed(okPageReply({ asOf: 1n, items: [] })),
      ),
    search: (_asked, _query, signal) =>
      Effect.suspend(() =>
        signal.aborted
          ? Effect.fail(new GatewayCallError("search aborted"))
          : Effect.succeed({ kind: "ok" as const, hits: [], truncated: false }),
      ),
  };
  const admission = await createGatewayAttachment(client, target.endpoint).open(target.sessionId);
  if (admission.kind !== "attached") throw new Error("Expected an attachment");
  const attachment = admission.attachment;
  const reader = attachment.observations.getReader();
  const newest = { selector: { kind: "newest" as const }, messageLimit: 20, maxBytes: 64 * 1024 };

  // Act
  const snapshot = await reader.read();
  const ending = await reader.read();
  const pageAfterHandoff = await attachment.pageReader?.readPage(newest);
  const searchAfterHandoff = await attachment.searchReader?.search(
    { words: "router", limit: 5 },
    new AbortController().signal,
  );
  attachment.close();
  const pageAfterClose = await attachment.pageReader
    ?.readPage(newest)
    .then(() => "read")
    .catch((error: unknown) => String(error));

  // Assert
  expect(snapshot.value?.kind).toBe("snapshot");
  expect(ending.value).toEqual({ kind: "ended", reason: "closed" });
  expect(observationSignal?.aborted).toBe(true);
  expect(pageAfterHandoff?.kind).toBe("ok");
  expect(searchAfterHandoff?.kind).toBe("ok");
  expect(pageAfterClose).toContain("page read aborted");
});

test("does not make pre-cut history visible through the private attachment", async (): Promise<void> => {
  const client = createControlledClient(
    {
      kind: "history",
      cursor: cursor(1n),
      record: {
        sequence: 1n,
        event: {
          kind: "itemStarted",
          item: { itemId: "msg_1", kind: { kind: "notice" }, text: "Partial" },
        },
      },
      rawData: "{}",
    },
    { kind: "ended", reason: "completed" },
  );
  const admission = await createGatewayAttachment(client, target.endpoint).open(target.sessionId);
  if (admission.kind !== "attached") throw new Error("Expected an attachment");
  const reader = admission.attachment.observations.getReader();

  expect(await reader.read()).toMatchObject({ value: { kind: "ended" } });
  expect((await reader.read()).done).toBe(true);
});

test("advances across non-transcript records and applies assistant edits under one stable row", async (): Promise<void> => {
  const client = createControlledClient(
    { kind: "snapshotEnd", cursor: cursor(1n) },
    {
      kind: "live",
      cursor: cursor(2n),
      record: {
        sequence: 2n,
        event: { kind: "turnStarted", turnId: "turn-1", inputId: "input-1" },
      },
      rawData: "{}",
    },
    {
      kind: "resultSuffix",
      epoch: 1n,
      records: [
        {
          sequence: 3n,
          event: {
            kind: "itemStarted",
            item: { itemId: "msg_1", kind: { kind: "agentMessage" }, text: "Starting" },
          },
        },
        {
          sequence: 4n,
          event: {
            kind: "itemUpdated",
            item: { itemId: "msg_1", kind: { kind: "agentMessage" }, text: "Finished" },
          },
        },
        { sequence: 5n, event: { kind: "itemCompleted", itemId: "msg_1" } },
      ],
    },
    { kind: "ended", reason: "completed" },
  );
  const admission = await createGatewayAttachment(client, target.endpoint).open(target.sessionId);
  if (admission.kind !== "attached") throw new Error("Expected an attachment");
  const reader = admission.attachment.observations.getReader();
  const first = (await reader.read()).value;
  if (first?.kind !== "snapshot") throw new Error("Expected the explicit snapshot");
  const projection = new SessionProjection(first.snapshot);

  for (let index = 0; index < 4; index += 1) {
    const update = (await reader.read()).value;
    if (update?.kind !== "event") throw new Error("Expected live update");
    expect(projection.apply(update.event).kind).toBe("accepted");
  }

  expect(projection.history()).toMatchObject([{ id: "msg_1", kind: "assistant", text: "Finished", completed: true }]);
  expect((await reader.read()).value).toEqual({ kind: "ended", reason: "completed" });
});

test("does not expose the good prefix of a semantically divergent result suffix", async (): Promise<void> => {
  const client = createControlledClient(
    { kind: "snapshotEnd", cursor: cursor(1n) },
    {
      kind: "resultSuffix",
      epoch: 1n,
      records: [
        {
          sequence: 2n,
          event: {
            kind: "itemStarted",
            item: { itemId: "msg_1", kind: { kind: "agentMessage" }, text: "Starting" },
          },
        },
        {
          sequence: 3n,
          event: {
            kind: "itemUpdated",
            item: { itemId: "msg_1", kind: { kind: "userMessage" }, text: "Diverged" },
          },
        },
      ],
    },
  );
  const admission = await createGatewayAttachment(client, target.endpoint).open(target.sessionId);
  if (admission.kind !== "attached") throw new Error("Expected an attachment");
  const reader = admission.attachment.observations.getReader();

  expect((await reader.read()).value?.kind).toBe("snapshot");
  await expect(reader.read()).rejects.toThrow("changed a transcript item kind");
});

test("F2 (R23 + R53): multi-part Router group derives real part ordinal and preserves sibling text + tool parts across live updates", async (): Promise<void> => {
  const userItem: GatewayRecord = {
    sequence: 10n,
    event: {
      kind: "sessionItem",
      item: {
        id: "mp_u1",
        turn: "t_mp",
        order: "1",
        firstSeenAtMs: 1_700_000_000_000,
        body: { kind: "user", body: { kind: "message", sender: "", text: { cut: false, text: "Check build" } } },
      },
    },
  };
  const text1Initial: GatewayRecord = {
    sequence: 20n,
    event: {
      kind: "sessionItem",
      item: {
        id: "mp_text_1",
        turn: "t_mp",
        order: "2",
        firstSeenAtMs: 1_700_000_000_001,
        body: {
          kind: "assistant",
          group: { id: "grp_mp", order: "2" },
          body: { kind: "message", text: { cut: false, text: "First explanation" } },
        },
      },
    },
  };
  const toolItem: GatewayRecord = {
    sequence: 30n,
    event: {
      kind: "sessionItem",
      item: {
        id: "mp_tool_1",
        turn: "t_mp",
        order: "3",
        firstSeenAtMs: 1_700_000_000_002,
        body: {
          kind: "assistant",
          group: { id: "grp_mp", order: "2" },
          body: {
            kind: "toolCall",
            call: {
              kind: "execute",
              action: { kind: "shell", command: { cut: false, text: "cargo test" } },
              locations: [],
              state: { kind: "completed", output: { cut: false, text: "ok" }, exitCode: 0 },
            },
          },
        },
      },
    },
  };
  const text2Initial: GatewayRecord = {
    sequence: 40n,
    event: {
      kind: "sessionItem",
      item: {
        id: "mp_text_2",
        turn: "t_mp",
        order: "4",
        firstSeenAtMs: 1_700_000_000_003,
        body: {
          kind: "assistant",
          group: { id: "grp_mp", order: "2" },
          body: { kind: "message", text: { cut: false, text: "Second summary" } },
        },
      },
    },
  };
  const text2LiveUpdate: GatewayRecord = {
    sequence: 50n,
    event: {
      kind: "sessionItem",
      item: {
        id: "mp_text_2",
        turn: "t_mp",
        order: "4",
        firstSeenAtMs: 1_700_000_000_004,
        body: {
          kind: "assistant",
          group: { id: "grp_mp", order: "2" },
          body: { kind: "message", text: { cut: false, text: "Second summary updated" } },
        },
      },
    },
  };
  const text2LiveDelta: GatewayRecord = {
    sequence: 55n,
    event: {
      kind: "sessionItem",
      item: {
        id: "mp_text_2",
        turn: "t_mp",
        order: "4",
        firstSeenAtMs: 1_700_000_000_005,
        body: {
          kind: "assistant",
          group: { id: "grp_mp", order: "2" },
          body: { kind: "message", text: { cut: false, text: "Second summary updated + delta" } },
        },
      },
    },
  };
  const text1NonLastUpdate: GatewayRecord = {
    sequence: 60n,
    event: {
      kind: "sessionItem",
      item: {
        id: "mp_text_1",
        turn: "t_mp",
        order: "2",
        firstSeenAtMs: 1_700_000_000_006,
        body: {
          kind: "assistant",
          group: { id: "grp_mp", order: "2" },
          body: { kind: "message", text: { cut: false, text: "First explanation revised" } },
        },
      },
    },
  };

  const historyRecords = [userItem, text1Initial, toolItem, text2Initial];
  const client = createControlledClient(
    { kind: "history", cursor: cursor(10n), record: userItem, rawData: "" },
    { kind: "history", cursor: cursor(20n), record: text1Initial, rawData: "" },
    { kind: "history", cursor: cursor(30n), record: toolItem, rawData: "" },
    { kind: "history", cursor: cursor(40n), record: text2Initial, rawData: "" },
    { kind: "snapshotEnd", cursor: cursor(40n) },
    { kind: "live", cursor: cursor(50n), record: text2LiveUpdate, rawData: "" },
    { kind: "live", cursor: cursor(55n), record: text2LiveDelta, rawData: "" },
    { kind: "live", cursor: cursor(60n), record: text1NonLastUpdate, rawData: "" },
    { kind: "ended", reason: "completed" },
  );

  const admission = await createGatewayAttachment(client, target.endpoint).open(target.sessionId);
  if (admission.kind !== "attached") throw new Error("Expected an attachment");
  const reader = admission.attachment.observations.getReader();
  const snap = (await reader.read()).value;
  if (snap?.kind !== "snapshot") throw new Error("Expected snapshot");

  const events = new OpenCodeStream((): void => {}, { directory: "/switchboard-fixture/workspace" });
  const gate = new SessionPublicationGate({ scheduler: new ManualClockScheduler(),
    now: () => 0,
    sessionId: target.sessionId,
    sessionTitle: "Multi-part session",
    binding: {
      machineId: "019a0000-0000-7000-8000-000000000001",
      consumerId: "c1",
      linkId: "l1",
      attachmentId: "a1",
      historyId: "h1",
    },
    pageReader: fakeGatewayPages(historyRecords, { asOf: () => 40n }).reader,
    fallbackPauseMs: 0,
    channel: {
      enabled: () => false,
      emitBegin: () => {},
      emitCheck: () => {},
      emitStale: () => {},
      publishLiveEvent: (sessionId, ev) => {
        events.publish(sessionId, ev, {
          planTextUpdate: (id, text, isLast) => gate.planTextUpdate(id, text, isLast),
          isMessageLoaded: (id) => gate.hasLoadedMessage(id),
        });
      },
    },
  });

  const initialPage = await gate.handlePageRequest({ limit: 20, order: "desc" });
  expect(initialPage.status).toBe(200);
  for (const msg of initialPage.data ?? []) {
    events.markMessageLoaded(msg.id, msg.type === "assistant" && msg.time.completed !== undefined);
  }

  const sseAbort = new AbortController();
  const sseRes = events.open(sseAbort.signal);
  const sseReader = sseRes.body!.getReader();
  const decoder = new TextDecoder();
  await sseReader.read(); // server.connected
  const nextSse = async (): Promise<{
    readonly id: string;
    readonly type: string;
    readonly data: Record<string, unknown>;
  }> => {
    const chunk = await sseReader.read();
    const raw = decoder
      .decode(chunk.value)
      .trim()
      .replace(/^data:\s*/, "");
    return JSON.parse(raw) as {
      readonly id: string;
      readonly type: string;
      readonly data: Record<string, unknown>;
    };
  };

  // Live 1 (seq 50): update to 2nd (last) text part -> ordinal 1, full text after page, preserves sibling text1 + tool1!
  const live1 = (await reader.read()).value;
  if (live1?.kind !== "event" || live1.event.kind !== "entry") throw new Error("Expected live1");
  expect(live1.event.entry.partOrdinal).toBe(1);
  expect(live1.event.entry.isLastTextPart).toBe(true);
  gate.onLiveEvent(live1.event);
  const sse1 = await nextSse();
  expect(sse1.type).toBe("session.text.ended");
  expect(sse1.data.ordinal).toBe(1);
  expect(sse1.data.text).toBe("Second summary updated");
  const expectedAfter50 = gate.currentExpectedSnapshot().messages[1] as {
    readonly type: string;
    readonly content: readonly { readonly type: string; readonly text?: string; readonly name?: string }[];
  };
  expect(expectedAfter50.content.map((p) => p.type)).toEqual(["text", "tool", "text"]);
  expect(expectedAfter50.content[0]?.text).toBe("First explanation");
  expect(expectedAfter50.content[1]?.name).toBe("shell");
  expect(expectedAfter50.content[2]?.text).toBe("Second summary updated");

  // Live 2 (seq 55): strict prefix append to 2nd (last) text part -> session.text.delta at ordinal 1!
  const live2 = (await reader.read()).value;
  if (live2?.kind !== "event" || live2.event.kind !== "entry") throw new Error("Expected live2");
  expect(live2.event.entry.partOrdinal).toBe(1);
  expect(live2.event.entry.isLastTextPart).toBe(true);
  gate.onLiveEvent(live2.event);
  const sse2 = await nextSse();
  expect(sse2.type).toBe("session.text.delta");
  expect(sse2.data.ordinal).toBe(1);
  expect(sse2.data.delta).toBe(" + delta");

  // Live 3 (seq 60): update to 1st (NON-last) text part -> ordinal 0, isLastTextPart: false:
  // MUST emit whole-message replacement `session.model.selected` (`evt_grp_mp`), NEVER `session.text.ended`/`delta`!
  const live3 = (await reader.read()).value;
  if (live3?.kind !== "event" || live3.event.kind !== "entry") throw new Error("Expected live3");
  expect(live3.event.entry.partOrdinal).toBe(0);
  expect(live3.event.entry.isLastTextPart).toBe(false);
  gate.onLiveEvent(live3.event);
  const sse3 = await nextSse();
  expect(sse3.type).toBe("session.model.selected");
  expect(sse3.id).toBe("evt_grp_mp");
  const replaced = gate.getLoadedMessage("msg_grp_mp");
  expect(replaced?.type).toBe("assistant");
  if (replaced?.type === "assistant") {
    expect(replaced.content.map((p) => p.type)).toEqual(["text", "tool", "text"]);
    expect(replaced.content[0]?.type === "text" ? replaced.content[0].text : "").toBe("First explanation revised");
    expect(replaced.content[2]?.type === "text" ? replaced.content[2].text : "").toBe("Second summary updated + delta");
  }

  sseAbort.abort();
});

async function sessionFromHistory(sessionId: string, ...titles: string[]) {
  const history = titles.map((text, index): GatewayFrame => {
    const sequence = BigInt(index + 1);
    return {
      kind: "history",
      cursor: cursor(sequence),
      rawData: "",
      record: {
        sequence,
        event: {
          kind: "sessionItem",
          item: {
            id: `info-${sequence}`,
            order: String(sequence),
            firstSeenAtMs: 1234 + index,
            body: { kind: "session", body: { kind: "other", sourceKind: "sessionInfo", text } },
          },
        },
      },
    };
  });
  const client = createControlledClient(...history, {
    kind: "snapshotEnd",
    cursor: cursor(BigInt(history.length)),
  });
  const port = createGatewayAttachment(
    {
      ...client,
      inspect: (asked) => Effect.succeed({ ...inspection, target: asked }),
    },
    target.endpoint,
  );
  const admission = await port.open(sessionId);
  if (admission.kind !== "attached") throw new Error("Expected an attachment");
  const snapshot = (await admission.attachment.observations.getReader().read()).value;
  admission.attachment.close();
  if (snapshot?.kind !== "snapshot") throw new Error("Expected a snapshot");
  return snapshot.snapshot.session;
}

test("fixture identity survives provider metadata", async () => {
  expect(await sessionFromHistory("ses_fixture", '{"title":"Other"}')).toEqual(fixtureSession);
});

test("live identity uses the latest usable title, first timestamp and inspected endpoint", async () => {
  const session = await sessionFromHistory(
    "abcdefgh-live",
    '{"title":"Old"}',
    ' {"title":"  New  "}',
    '{"title":" "}',
    "invalid",
  );
  expect(session).toEqual({
    id: "abcdefgh-live",
    title: "New",
    workspace: { directory: "/claude-local", projectId: target.endpoint.serviceId, name: "claude-local" },
    created: 1234,
  });
});

test("live identity without history uses the session prefix and endpoint workspace", async () => {
  expect(await sessionFromHistory("abcdefgh-live")).toEqual({
    id: "abcdefgh-live",
    title: "Session abcdefgh",
    workspace: { directory: "/claude-local", projectId: target.endpoint.serviceId, name: "claude-local" },
    created: fixtureSession.created,
  });
});
