import { expect, test } from "bun:test";
import { OpenCode, type OpenCodeEvent } from "#opencode-client";
import { installLaunchTransport, syntheticOrigin } from "#app/launch/launch-transport";
import { OpenCodeStream } from "#app/opencode/open-code-stream";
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
  let reconnectCallbacks = 0;
  const events = new OpenCodeStream(
    (ev) => traces.push(String(ev.kind)),
    { directory },
    [],
    {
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
    },
  );

  // Open raw SSE stream so we observe keepalive comments and exact stream liveness.
  const firstAbort = new AbortController();
  const firstRes = events.open(firstAbort.signal);
  const reader1 = firstRes.body!.getReader();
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
  const reader2 = secondRes.body!.getReader();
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
});

test("R21: never emits session.text.delta or session.text.ended for an unloaded message", async (): Promise<void> => {
  const events = new OpenCodeStream((): void => {}, { directory });
  const abort = new AbortController();
  const res = events.open(abort.signal);
  const reader = res.body!.getReader();
  const decoder = new TextDecoder();
  await reader.read(); // server.connected

  events.publishTextDelta("ses_1", "msg_unloaded", "stray");
  events.publishTextFull("ses_1", "msg_unloaded", "stray");

  events.markMessageLoaded("msg_loaded");
  events.publishTextDelta("ses_1", "msg_loaded", "hello");
  const chunk = decoder.decode((await reader.read()).value);
  expect(chunk).toContain("msg_loaded");
  expect(chunk).not.toContain("msg_unloaded");
  abort.abort();
});
