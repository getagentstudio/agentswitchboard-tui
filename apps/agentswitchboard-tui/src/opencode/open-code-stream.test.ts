import { ManualClockScheduler } from "../../tests/support/manual-clock-scheduler.ts";
import { expect, test } from "bun:test";
import { OpenCode, type OpenCodeEvent } from "#opencode-client";
import { installLaunchTransport, syntheticOrigin } from "#app/launch/launch-transport";
import { OpenCodeStream } from "#app/opencode/open-code-stream";
import { SessionPublicationGate } from "#app/opencode/publication-gate";
import { okPageReply } from "#app/opencode/fake-gateway-pages";
import { SWITCHBOARD_PLUGIN_RPC_ID } from "#app/plugins/generated-plugin-contract";

const directory = "/switchboard-fixture/workspace";
const warning = "The Gateway stopped after an oversized event";

function startWarningStream(events: OpenCodeStream): {
  readonly stream: AsyncIterator<OpenCodeEvent>;
  close(): void;
} {
  const lifetime = new AbortController();
  const transport = installLaunchTransport(
    (request) => events.open(request.signal),
    (): void => {},
  );
  const client = OpenCode.make({ baseUrl: syntheticOrigin, fetch: globalThis.fetch });
  return {
    stream: client.event.subscribe({ signal: lifetime.signal })[Symbol.asyncIterator](),
    close(): void {
      lifetime.abort();
      transport.close();
    },
  };
}

test("the pinned OpenCode client receives a warning for the attached workspace", async (): Promise<void> => {
  const events = new OpenCodeStream((): void => {}, { directory });
  const { stream, close } = startWarningStream(events);

  try {
    expect((await stream.next()).value).toMatchObject({ type: "server.connected" });
    events.reportUnavailable(warning);

    expect((await stream.next()).value).toMatchObject({
      type: "tui.toast.show",
      location: { directory },
      data: { message: warning, variant: "warning" },
    });
  } finally {
    close();
    await stream.return?.();
  }
});

test("sends a pending warning after connected when the subscriber arrives late", async (): Promise<void> => {
  const events = new OpenCodeStream((): void => {}, { directory });
  events.reportUnavailable(warning);
  const { stream, close } = startWarningStream(events);

  try {
    expect((await stream.next()).value).toMatchObject({ type: "server.connected" });
    expect((await stream.next()).value).toMatchObject({
      type: "tui.toast.show",
      location: { directory },
      data: { message: warning },
    });
  } finally {
    close();
    await stream.return?.();
  }
}, 1_000);

test("R27: link drop keeps screen SSE stream alive with keepalives + RPC status, while screen-stream loss forces reconnect and reloads all open tabs", async (): Promise<void> => {
  const traces: string[] = [];
  const clock = new ManualClockScheduler();
  let reconnectCallbacks = 0;
  const events = new OpenCodeStream((ev) => traces.push(String(ev.kind)), { directory }, [], {
    clock,
    keepaliveIntervalMs: 25,
    onReconnect: () => {
      reconnectCallbacks += 1;
      // Reload every open tab on screen-stream reconnect (R27).
      for (const tabId of ["ses_tab_1", "ses_tab_2"]) {
        events.emitRpcEvent(SWITCHBOARD_PLUGIN_RPC_ID, "stale", {
          sessionId: tabId,
          reason: "screen-stream-reconnected",
          refreshNow: true,
        });
      }
    },
  });

  // Open raw SSE stream so we observe keepalive comments and exact stream liveness.
  const firstAbort = new AbortController();
  const firstRes = events.open(firstAbort.signal);
  if (!firstRes.body) throw new Error("Expected SSE body");
  const reader1 = firstRes.body.getReader();
  const decoder = new TextDecoder();

  // First chunk: server.connected.
  const c1 = decoder.decode((await reader1.read()).value);
  expect(c1).toContain("server.connected");

  // Simulate link drop: emit link-status RPC event and wait for keepalive while stream stays OPEN.
  events.emitRpcEvent(SWITCHBOARD_PLUGIN_RPC_ID, "statusChanged", {
    link: { kind: "reconnecting", asOfMs: 1_700_000_000_000 },
    approval: { kind: "none" },
    staleSessionIds: [],
  });
  const c2 = decoder.decode((await reader1.read()).value);
  expect(c2).toContain(`rpc.${SWITCHBOARD_PLUGIN_RPC_ID}.statusChanged`);
  expect(c2).toContain("reconnecting");

  clock.advanceBy(24);
  expect(traces).not.toContain("sse-keepalive");
  clock.advanceBy(1);
  const c3 = decoder.decode((await reader1.read()).value);
  expect(c3).toBe(": keepalive\n\n");
  expect(events.listenerCount()).toBe(1);
  expect(reconnectCallbacks).toBe(0);

  // Now simulate screen's OWN stream failure: stream 1 closes, then client reconnects and both open tabs receive stale reload!
  events.forceDisconnectClientStreams();
  const eof = await reader1.read();
  expect(eof.done).toBe(true);
  expect(events.listenerCount()).toBe(0);

  const secondAbort = new AbortController();
  const secondRes = events.open(secondAbort.signal);
  if (!secondRes.body) throw new Error("Expected SSE body");
  const reader2 = secondRes.body.getReader();
  let reconnectedText = "";
  for (let i = 0; i < 3; i++) {
    const chunk = await reader2.read();
    if (chunk.done) break;
    reconnectedText += decoder.decode(chunk.value);
  }
  expect(reconnectCallbacks).toBe(1);
  expect(reconnectedText).toContain("server.connected");
  expect(reconnectedText).toContain("ses_tab_1");
  expect(reconnectedText).toContain("ses_tab_2");
  secondAbort.abort();
  expect(clock.pendingCount()).toBe(0);
});

test("R21: never emits session.text.delta or session.text.ended for an unloaded message", async (): Promise<void> => {
  const events = new OpenCodeStream((): void => {}, { directory });
  const abort = new AbortController();
  const res = events.open(abort.signal);
  if (!res.body) throw new Error("Expected SSE body");
  const reader = res.body.getReader();
  const decoder = new TextDecoder();
  await reader.read(); // server.connected

  events.publishTextDelta("ses_1", "msg_unloaded", "stray");
  events.publishTextFull("ses_1", "msg_unloaded", "stray");

  events.markMessageLoaded("msg_loaded");
  events.publishTextDelta("ses_1", "msg_loaded", "hello");
  const chunk = decoder.decode((await reader.read()).value);
  expect(chunk).toContain("msg_loaded");
  expect(chunk).toContain('"delta":"hello"');
  expect(chunk).not.toContain("msg_unloaded");
  abort.abort();
});

test("F2 (R23 + R21): real gate + real SSE stream emits delta on append and full text on rewrite, non-last part, reconnect, and drops unloaded updates", async (): Promise<void> => {
  const events = new OpenCodeStream((): void => {}, { directory });
  const gate = new SessionPublicationGate({ scheduler: new ManualClockScheduler(),
    now: () => 0,
    sessionId: "ses_r23",
    sessionTitle: "R23 Live Delta",
    binding: {
      machineId: "019a0000-0000-7000-8000-000000000001",
      consumerId: "c1",
      linkId: "l1",
      attachmentId: "a1",
      historyId: "h1",
    },
    pageReader: {
      readPage: async () => okPageReply({ asOf: 10n, items: [] }),
    },
    fallbackPauseMs: 0,
    channel: {
      enabled: () => false,
      emitBegin: () => {},
      emitCheck: () => {},
      emitStale: () => {},
      publishLiveEvent: (sessionId, ev) => {
        events.publish(sessionId, ev, {
          planTextUpdate: (messageId, fullText, isLastTextPart) =>
            gate.planTextUpdate(messageId, fullText, isLastTextPart),
          isMessageLoaded: (messageId) => gate.hasLoadedMessage(messageId),
        });
      },
    },
  });

  const abort = new AbortController();
  const res = events.open(abort.signal);
  if (!res.body) throw new Error("Expected SSE body");
  const reader = res.body.getReader();
  const decoder = new TextDecoder();
  await reader.read(); // server.connected

  const drainOne = async (): Promise<{
    readonly id: string;
    readonly type: string;
    readonly data: Record<string, unknown>;
  }> => {
    const chunk = await reader.read();
    const text = decoder.decode(chunk.value).trim();
    const json = text.replace(/^data:\s*/, "");
    return JSON.parse(json) as {
      readonly id: string;
      readonly type: string;
      readonly data: Record<string, unknown>;
    };
  };

  // 1. Unloaded row update (R21): MUST emit zero SSE events.
  gate.onLiveEvent({
    kind: "entry",
    cursor: { epoch: 1n, sequence: 11n },
    entry: {
      id: "msg_unloaded_row",
      kind: "assistant",
      created: 1_700_000_000_000,
      text: "Should never emit",
      isUpdate: true,
    },
  });

  // 2. Brand-new assistant entry "Hello": emits step.started, text.started, text.ended("Hello").
  gate.onLiveEvent({
    kind: "entry",
    cursor: { epoch: 1n, sequence: 12n },
    entry: { id: "msg_live_1", kind: "assistant", created: 1_700_000_000_001, text: "Hello" },
  });
  const e1 = await drainOne();
  const e2 = await drainOne();
  const e3 = await drainOne();
  expect([e1.type, e2.type, e3.type]).toEqual(["session.step.started", "session.text.started", "session.text.ended"]);
  expect(e3.data.assistantMessageID).toBe("msg_live_1");
  expect(e3.data.text).toBe("Hello");

  // 3. Strict prefix append "Hello world" on last text part: MUST emit ONLY session.text.delta(" world")!
  gate.onLiveEvent({
    kind: "entry",
    cursor: { epoch: 1n, sequence: 13n },
    entry: {
      id: "msg_live_1",
      kind: "assistant",
      created: 1_700_000_000_002,
      text: "Hello world",
      isUpdate: true,
      isLastTextPart: true,
    },
  });
  const deltaEv = await drainOne();
  expect(deltaEv.type).toBe("session.text.delta");
  expect(deltaEv.data.assistantMessageID).toBe("msg_live_1");
  expect(deltaEv.data.delta).toBe(" world");

  // 4. Non-prefix rewrite "Goodbye world": MUST emit session.text.ended("Goodbye world") (NOT delta).
  gate.onLiveEvent({
    kind: "entry",
    cursor: { epoch: 1n, sequence: 14n },
    entry: {
      id: "msg_live_1",
      kind: "assistant",
      created: 1_700_000_000_003,
      text: "Goodbye world",
      isUpdate: true,
      isLastTextPart: true,
    },
  });
  const rewriteEv = await drainOne();
  expect(rewriteEv.type).toBe("session.text.ended");
  expect(rewriteEv.data.text).toBe("Goodbye world");

  // 5. Non-last text part update: MUST emit whole-message replacement `session.model.selected` (NEVER delta or text.ended)!
  gate.onLiveEvent({
    kind: "entry",
    cursor: { epoch: 1n, sequence: 15n },
    entry: {
      id: "msg_live_1",
      kind: "assistant",
      created: 1_700_000_000_004,
      text: "Goodbye world plus",
      isUpdate: true,
      isLastTextPart: false,
    },
  });
  const nonLastEv = await drainOne();
  expect(nonLastEv.type).toBe("session.model.selected");
  expect(nonLastEv.id).toBe("evt_live_1");

  // 6. After reconnect invalidation: next prefix append MUST emit full session.text.ended (NOT delta).
  gate.markTextUnsafeForDelta();
  gate.onLiveEvent({
    kind: "entry",
    cursor: { epoch: 1n, sequence: 16n },
    entry: {
      id: "msg_live_1",
      kind: "assistant",
      created: 1_700_000_000_005,
      text: "Goodbye world plus!",
      isUpdate: true,
      isLastTextPart: true,
    },
  });
  const afterReconnectEv = await drainOne();
  expect(afterReconnectEv.type).toBe("session.text.ended");
  expect(afterReconnectEv.data.text).toBe("Goodbye world plus!");
  abort.abort();
});

test("a reused Router message ID on a new tab still retracts its own optimistic echo", async () => {
  const { PromptEchoRows } = await import("#app/driving/prompt-echo-rows");
  const echoRows = new PromptEchoRows();
  const events = new OpenCodeStream(() => {}, { directory }, [], { echoRows });
  events.publish("ses_a", {
    kind: "entry",
    cursor: { epoch: 1n, sequence: 1n },
    entry: { id: "msg_local", kind: "user", text: "old", created: 1 },
  });
  echoRows.expect("ses_b", "msg_optimistic", "new");
  events.publish("ses_b", {
    kind: "entry",
    cursor: { epoch: 1n, sequence: 1n },
    entry: { id: "msg_local", kind: "user", text: "new", created: 1 },
  });
  expect(echoRows.waitingCount("ses_b")).toBe(0);
});
