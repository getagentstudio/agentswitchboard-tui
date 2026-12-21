import { ManualClockScheduler } from "../../tests/support/manual-clock-scheduler.ts";
import { describe, expect, test } from "bun:test";
import { createData } from "../../../../vendors/opencode/packages/client/src/solid/data.ts";
import { OpenCode } from "#opencode-client";
import type { GatewayRecord } from "#gateway/transport/gateway-frames";
import { syntheticOrigin } from "#app/launch/launch-transport";
import { fakeGatewayPages } from "#app/opencode/fake-gateway-pages";
import { createOpenCodeShimWithController } from "#app/opencode/open-code-shim";
import { createShimStatusController } from "#app/opencode/shim-status-controller";
import { OpenCodeStream } from "#app/opencode/open-code-stream";
import { SessionPublicationGate } from "#app/opencode/publication-gate";
import {
  LiveFollowHandoffs,
  monitorExtraSession,
  type ExtraSessionState,
} from "#app/opencode/render-monitors";
import { SWITCHBOARD_PLUGIN_RPC_ID } from "#app/plugins/generated-plugin-contract";
import { attachStage1PluginWithHandle } from "#app/plugins/switchboard-stage1/plugin-logic";
import type {
  AttachedSession,
  AttachmentObservation,
  ScreenFocusAnswer,
} from "#app/session/session-attachment";
import { SessionProjection } from "#app/session/session-projection";

/**
 * Switching tabs through the real shim, status controller, publication gates, extra-session
 * monitor, Stage 1 plugin logic and OpenCode's own `createData` store (M11, M13, R10, R39).
 * The Gateway's pages come from the shared fake page reader; the screen's plugin events reach the
 * plugin over the shim's own event stream, as they reach OpenCode.
 */

const directory = "/switching-fixture";

function session(id: string): AttachedSession {
  return {
    id,
    title: `Tab ${id}`,
    workspace: { directory, projectId: "prj_switching", name: "switching" },
    created: 1_700_000_000_000,
  };
}

function userRecord(sessionId: string, place: number): GatewayRecord {
  return {
    sequence: BigInt(place),
    event: {
      kind: "itemStarted",
      item: {
        itemId: `msg_${sessionId}_${place}`,
        kind: { kind: "userMessage" },
        text: `${sessionId} row ${place}`,
      },
    },
  };
}

function deferred<T>(): { readonly promise: Promise<T>; readonly resolve: (value: T) => void } {
  let resolve: (value: T) => void = (): void => {};
  const promise = new Promise<T>((settle) => {
    resolve = settle;
  });
  return { promise, resolve };
}

/** Lets `turns` turns of the event loop pass. */
async function loopTurns(turns: number): Promise<void> {
  for (let turn = 0; turn < turns; turn++) {
    await new Promise<void>((resolve) => setImmediate(resolve));
  }
}

interface SwitchingOptions {
  readonly markStaleOnBackgroundChange?: boolean;
  /** Runs the plugin's witness of each load (R24, R53), as the renderer does once the plugin calls. */
  readonly witness?: boolean;
  readonly focusGateway?: (sessionId: string, switchNumber: number) => Promise<ScreenFocusAnswer>;
}

/** Tab A and tab B of one machine behind the real shim, store and plugin. */
function switchingScreen(options: SwitchingOptions = {}) {
  const clock = new ManualClockScheduler();
  const records = { ses_a: [userRecord("ses_a", 1)], ses_b: [] as GatewayRecord[] };
  for (let place = 1; place <= 40; place++) records.ses_b.push(userRecord("ses_b", place));
  let pageReadOfB = deferred<void>();
  const pages = {
    ses_a: fakeGatewayPages(records.ses_a),
    ses_b: fakeGatewayPages(records.ses_b, { beforeReply: () => pageReadOfB.resolve() }),
  };
  const traces: Readonly<Record<string, unknown>>[] = [];
  const streamTraces: Readonly<Record<string, unknown>>[] = [];
  const offScreenChange = deferred<void>();
  const pageWaitsForSwitch = deferred<void>();
  const staleSeenByPlugin = deferred<string>();
  const events = new OpenCodeStream((event) => streamTraces.push(event), { directory }, [], { clock });
  const gateFor = (id: "ses_a" | "ses_b"): SessionPublicationGate =>
    new SessionPublicationGate({ scheduler: clock,
      now: () => 0,
      sessionId: id,
      sessionTitle: session(id).title,
      binding: { machineId: "m", consumerId: "c", linkId: "l", attachmentId: id, historyId: "h" },
      fallbackPauseMs: 0,
      pageReader: pages[id].reader,
      // As the renderer wires it: with the witness on, the plugin acknowledges each load and
      // answers each marker from OpenCode's own store, over the shim's event stream and RPC.
      channel: {
        enabled: () => options.witness === true,
        emitBegin: (begin) => events.emitRpcEvent(SWITCHBOARD_PLUGIN_RPC_ID, "witnessBegin", begin),
        emitCheck: (check) => events.emitRpcEvent(SWITCHBOARD_PLUGIN_RPC_ID, "witnessCheck", check),
        emitStale: (sessionId, reason, refreshNow) =>
          events.emitRpcEvent(SWITCHBOARD_PLUGIN_RPC_ID, "stale", { sessionId, reason, refreshNow }),
        publishLiveEvent: (sessionId, event) => events.publish(sessionId, event),
      },
    });
  const gateB = gateFor("ses_b");
  const focusCalls: { readonly sessionId: string; readonly switchNumber: number }[] = [];
  /** For each page of B the shim served: whether B was still marked stale then. */
  const staleWhenBServed: boolean[] = [];
  let witnessConfirmedB = deferred<void>();
  let staleIdsNow = (): readonly string[] => [];
  const shim = createOpenCodeShimWithController({
    attached: session("ses_a"),
    additionalSessions: [session("ses_b")],
    temporaryDirectory: "/tmp",
    publicationGate: gateFor("ses_a"),
    additionalGates: new Map([["ses_b", gateB]]),
    events,
    trace: (event) => {
      traces.push(event);
      if (event.kind === "live-change-off-screen") offScreenChange.resolve();
      if (event.kind === "page-waits-for-switch") pageWaitsForSwitch.resolve();
      if (event.kind === "page-served" && event.sessionId === "ses_b") {
        staleWhenBServed.push(staleIdsNow().includes("ses_b"));
      }
      if (
        event.kind === "witness-answer" &&
        event.sessionId === "ses_b" &&
        event.matched === true &&
        event.accepted === true
      ) {
        witnessConfirmedB.resolve();
      }
    },
    markStaleOnBackgroundChange: options.markStaleOnBackgroundChange,
    focusGateway: async (sessionId, switchNumber) => {
      focusCalls.push({ sessionId, switchNumber });
      return options.focusGateway
        ? options.focusGateway(sessionId, switchNumber)
        : { accepted: true, currentSwitchNumber: BigInt(switchNumber) };
    },
  });
  staleIdsNow = (): readonly string[] => shim.status.getStatus().staleSessionIds;
  const shimFetch = (input: RequestInfo | URL, init?: RequestInit): Promise<Response> =>
    Promise.resolve(shim.fetch(new Request(input, init)));
  const api = OpenCode.make({ baseUrl: syntheticOrigin, fetch: shimFetch as typeof fetch });
  const data = createData({
    api: () => api,
    directory,
    initialMessageLimit: () => 20,
    event: { on: () => () => {}, listen: () => () => {} },
  });

  const rpcCall = async (method: string, input: unknown): Promise<never> => {
    const response = await shimFetch(`${syntheticOrigin}/api/rpc/switchboard.stage1/${method}`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ input }),
    });
    return ((await response.json()) as { readonly output: never }).output;
  };
  const listeners = new Map<string, (event: { readonly data: unknown }) => void>();
  const handle = attachStage1PluginWithHandle(
    {
      client: {
        rpc: () => ({
          status: (input) => rpcCall("status", input),
          witnessAck: (input) => rpcCall("witnessAck", input),
          witnessAnswer: (input) => rpcCall("witnessAnswer", input),
          focus: (input) => rpcCall("focus", input),
          search: (input) => rpcCall("search", input),
          hitContext: (input) => rpcCall("hitContext", input),
          openHit: (input) => rpcCall("openHit", input),
        }),
      },
      data: {
        on: (event, listener) => {
          listeners.set(event, listener);
          return () => listeners.delete(event);
        },
        session: {
          ...data.session,
          // Outside a browser build, Solid's store leaves empty slots after a reload shortens a
          // session's list (see `rowsOf`); the plugin sees the messages the store holds.
          message: {
            ...data.session.message,
            list: (id: string) =>
              data.session.message.list(id).filter((message) => message !== undefined),
          },
          // A session the store holds no forms or permissions for yet has none.
          form: { list: (id: string) => data.session.form.list(id) ?? [] },
          permission: { list: (id: string) => data.session.permission.list(id) ?? [] },
          // The store may hold a session with no title yet; the plugin reads it as empty.
          get: (id: string) => {
            const stored = data.session.get(id);
            return stored ? { id: stored.id, title: stored.title ?? "", revert: stored.revert } : undefined;
          },
        },
      },
      keymap: { layer: () => () => {} },
      ui: { slot: () => () => {}, router: { register: () => () => {}, navigate: () => {} } },
    },
    {
      now: () => clock.nowMonotonicMs(),
      sleep: (ms) => clock.sleep(ms),
      onStatus: () => {},
      onStaleAdded: (sessionId) => staleSeenByPlugin.resolve(sessionId),
      onStaleCleared: () => {},
      watchLoadingEnd: () => {},
      renderFooter: () => null,
      renderSearchPage: () => null,
    },
  );

  // The shim's plugin events, read off its event stream and handed to the plugin.
  const lifetime = new AbortController();
  const stream = events.open(lifetime.signal).body?.getReader();
  void (async (): Promise<void> => {
    const decoder = new TextDecoder();
    let buffered = "";
    while (stream) {
      const next = await stream.read();
      if (next.done) return;
      buffered += decoder.decode(next.value, { stream: true });
      for (let end = buffered.indexOf("\n\n"); end >= 0; end = buffered.indexOf("\n\n")) {
        const chunk = buffered.slice(0, end);
        buffered = buffered.slice(end + 2);
        if (!chunk.startsWith("data: ")) continue;
        const event = JSON.parse(chunk.slice("data: ".length)) as {
          readonly type: string;
          readonly data: unknown;
        };
        listeners.get(event.type)?.({ data: event.data });
      }
    }
  })();

  // Tab B's live follow, as the Gateway attachment would hand it to the monitor.
  let pushB: (observation: AttachmentObservation) => void = (): void => {};
  let endB: () => void = (): void => {};
  const observationsB = new ReadableStream<AttachmentObservation>({
    start: (controller): void => {
      pushB = (observation): void => controller.enqueue(observation);
      endB = (): void => controller.close();
    },
  });
  const monitoringB = monitorExtraSession({
    scheduler: clock,
    extra: {
      sessionId: "ses_b",
      attachment: { observations: observationsB, close: () => {} },
      reader: observationsB.getReader(),
      pageReader: pages.ses_b.reader,
      projection: new SessionProjection({
        session: session("ses_b"),
        cursor: { epoch: 1n, sequence: 40n },
        entries: [],
      }),
      gate: gateB,
    } satisfies ExtraSessionState,
    port: { open: async () => ({ kind: "denied" }) },
    status: shim.status,
    trace: () => {},
    signal: lifetime.signal,
    isPluginWitnessActive: () => false,
    handoffs: new LiveFollowHandoffs(),
  });

  // The messages the store holds. Outside a browser build, Solid's store keeps the array's old
  // length when a reload shortens it, leaving empty slots after the messages; those hold nothing.
  const rowsOf = (id: string): readonly string[] =>
    data.session.message
      .list(id)
      .filter((message) => message !== undefined)
      .map((message) => ("text" in message ? message.text : ""));

  return {
    clock,
    shim,
    data,
    handle,
    traces,
    focusCalls,
    pages,
    offScreenChange: offScreenChange.promise,
    pageWaitsForSwitch: pageWaitsForSwitch.promise,
    staleWhenBServed,
    /** Settles at the next witness answer for B that the shim confirms. */
    nextWitnessConfirmOfB(): Promise<void> {
      witnessConfirmedB = deferred<void>();
      return witnessConfirmedB.promise;
    },
    staleSeenByPlugin: staleSeenByPlugin.promise,
    rowsOf,
    /** Live rows the shim published to the screen's stream. */
    publishedRows: (): number => streamTraces.filter((trace) => trace.kind === "sse-event").length,
    /** Settles at the next Gateway page read of B. */
    nextPageReadOfB(): Promise<void> {
      pageReadOfB = deferred<void>();
      return pageReadOfB.promise;
    },
    /** Session B gains row 41 on the Router and on its live follow. */
    changeB(): void {
      records.ses_b.push(userRecord("ses_b", 41));
      pushB({
        kind: "event",
        event: {
          kind: "entry",
          cursor: { epoch: 1n, sequence: 41n },
          entry: { id: "msg_ses_b_41", kind: "user", created: 1_700_000_000_041, text: "ses_b row 41" },
        },
      });
    },
    async close(): Promise<void> {
      lifetime.abort();
      endB();
      handle.dispose();
      await monitoringB;
    },
  };
}

/** Opens tab B with its newest page and one older page, then puts tab A on the screen. */
async function leaveBWithTwoPagesLoaded(screen: ReturnType<typeof switchingScreen>): Promise<void> {
  // As OpenCode does when it opens a tab: the session itself, then its messages.
  await screen.data.session.sync("ses_b");
  await screen.handle.reportScreenSession("ses_b");
  await screen.data.session.message.sync("ses_b");
  await screen.data.session.message.loadMore("ses_b");
  await screen.handle.reportScreenSession("ses_a");
}

/** What switching back to B shows: Gateway page reads it made and the rows in OpenCode's store. */
async function switchBackToB(screen: ReturnType<typeof switchingScreen>): Promise<{
  readonly pageReads: number;
  readonly rows: readonly string[];
}> {
  const before = screen.pages.ses_b.calls.length;
  await screen.handle.reportScreenSession("ses_b");
  // OpenCode's session view syncs the tab it shows; a reload already started is joined.
  await screen.data.session.message.sync("ses_b");
  return { pageReads: screen.pages.ses_b.calls.length - before, rows: screen.rowsOf("ses_b") };
}

describe("switching tabs (M13, R39, V9 cases 2 and 3)", () => {
  test("a tab changed while away is marked stale and reloads its newest page on return, dropping older pages", async (): Promise<void> => {
    // Arrange
    const screen = switchingScreen();
    await leaveBWithTwoPagesLoaded(screen);
    expect(screen.rowsOf("ses_b")).toHaveLength(40);

    // Act
    screen.changeB();
    expect(await screen.staleSeenByPlugin).toBe("ses_b");
    const back = await switchBackToB(screen);

    // Assert
    expect(back.pageReads).toBe(1);
    expect(back.rows).toHaveLength(20);
    expect(back.rows.at(-1)).toBe("ses_b row 41");
    expect(back.rows).not.toContain("ses_b row 1");
    expect(screen.publishedRows()).toBe(0);
    // The mark stays until the reloaded page is witnessed; the switch alone never clears it.
    expect(screen.shim.status.getStatus().staleSessionIds).toContain("ses_b");
    await screen.close();
  });

  test("the wrong build that does not mark the tab fails the same oracle: nothing is fetched and the old rows stay", async (): Promise<void> => {
    // Arrange
    const screen = switchingScreen({ markStaleOnBackgroundChange: false });
    await leaveBWithTwoPagesLoaded(screen);

    // Act
    screen.changeB();
    await screen.offScreenChange;
    const back = await switchBackToB(screen);

    // Assert
    expect(back.pageReads).toBe(0);
    expect(back.rows).toHaveLength(40);
    expect(back.rows).not.toContain("ses_b row 41");
    expect(screen.publishedRows()).toBe(0);
    expect(screen.shim.status.getStatus().staleSessionIds).not.toContain("ses_b");
    await screen.close();
  });

  test("a stale tab stays marked through its reload and is cleared only when the plugin witnesses the reloaded page", async (): Promise<void> => {
    // Arrange: the plugin witnesses every load from OpenCode's own store.
    const screen = switchingScreen({ witness: true });
    await leaveBWithTwoPagesLoaded(screen);
    screen.changeB();
    await screen.staleSeenByPlugin;
    const servedBefore = screen.staleWhenBServed.length;
    const witnessed = screen.nextWitnessConfirmOfB();

    // Act
    const back = await switchBackToB(screen);
    // The superseded first load can schedule a second reload. Let each check poll once.
    await screen.clock.tick(2);
    await screen.clock.tick(2);
    await witnessed;

    // Assert
    expect(back.pageReads).toBe(1);
    expect(back.rows.at(-1)).toBe("ses_b row 41");
    // Every page of B served on the way back found B still marked: the switch and the reload
    // alone never clear it (a late answer for a superseded load may add a reload, never a clear).
    const servedOnReturn = screen.staleWhenBServed.slice(servedBefore);
    expect(servedOnReturn.length).toBeGreaterThan(0);
    expect(servedOnReturn.every((stillStale) => stillStale)).toBe(true);
    expect(screen.shim.status.getStatus().staleSessionIds).not.toContain("ses_b");
    await screen.close();
  });

  test("a stale mark that asks for a refresh now reloads the tab without waiting for a switch", async (): Promise<void> => {
    // Arrange
    const screen = switchingScreen();
    await leaveBWithTwoPagesLoaded(screen);
    screen.changeB();
    await screen.staleSeenByPlugin;
    const reloaded = screen.nextPageReadOfB();

    // Act
    screen.shim.status.markSessionStale("ses_b", "gateway-catching-up", true);
    await reloaded;
    await screen.data.session.message.sync("ses_b");

    // Assert: B was refreshed while A stayed on the screen.
    expect(screen.shim.status.screenSession()).toBe("ses_a");
    expect(screen.rowsOf("ses_b").at(-1)).toBe("ses_b row 41");
    expect(screen.rowsOf("ses_b")).toHaveLength(20);
    await screen.close();
  });
});

describe("telling the Gateway which tab is on the screen (M11, R10)", () => {
  test("each switch to another tab takes the next switch number; showing the same tab again sends nothing", async (): Promise<void> => {
    // Arrange
    const screen = switchingScreen();

    // Act
    await screen.handle.reportScreenSession("ses_a");
    await screen.handle.reportScreenSession("ses_b");
    await screen.handle.reportScreenSession("ses_b");
    await screen.handle.reportScreenSession("ses_a");
    const again = await screen.shim.status.focusSession("ses_a", new AbortController().signal);

    // Assert
    expect(screen.focusCalls).toEqual([
      { sessionId: "ses_a", switchNumber: 1 },
      { sessionId: "ses_b", switchNumber: 2 },
      { sessionId: "ses_a", switchNumber: 3 },
    ]);
    expect(again).toEqual({ switchNumber: 3, staleReload: false });
    await screen.close();
  });

  test("a newly shown tab's page is read only after its switch reached the Gateway", async (): Promise<void> => {
    // Arrange: the Gateway takes B's switch only when the test lets it.
    const order: string[] = [];
    const gatewayHasB = deferred<void>();
    const gatewayTakesB = deferred<void>();
    const screen = switchingScreen({
      focusGateway: async (sessionId, switchNumber) => {
        order.push(`switch ${sessionId}`);
        if (sessionId === "ses_b") {
          gatewayHasB.resolve();
          await gatewayTakesB.promise;
        }
        return { accepted: true, currentSwitchNumber: BigInt(switchNumber) };
      },
    });
    await screen.handle.reportScreenSession("ses_a");

    // Act: the screen switches to B and OpenCode asks for B's page while the switch is in flight.
    const switching = screen.handle.reportScreenSession("ses_b");
    await gatewayHasB.promise;
    const readOfB = screen.nextPageReadOfB().then((): boolean => true);
    const page = screen.data.session.message.sync("ses_b").then((): void => {
      order.push("page ses_b");
    });
    await screen.pageWaitsForSwitch;
    // Event-loop turns, not time: a read that did not wait would reach the Gateway within them.
    const readWhileSwitching = await Promise.race([readOfB, loopTurns(20).then((): boolean => false)]);
    gatewayTakesB.resolve();
    await Promise.all([switching, page]);

    // Assert
    expect(readWhileSwitching).toBe(false);
    expect(order).toEqual(["switch ses_a", "switch ses_b", "page ses_b"]);
    expect(screen.pages.ses_b.calls).toHaveLength(1);
    await screen.close();
  });
});

test("only the focused session publishes its approval status", async () => {
  const events = new OpenCodeStream(() => {}, { directory });
  const changes: unknown[] = [];
  events.emitRpcEvent = (_, name, data) => {
    if (name === "statusChanged") changes.push(data);
  };
  const status = createShimStatusController({
    events, initialSessionId: "a", trace: () => {}, refusedWriteCount: () => 0,
  });
  const signal = new AbortController().signal;
  const waiting = { kind: "waitingApproval", count: 1, message: "Review" } as const;
  status.setApprovalState(waiting, "a");
  status.setApprovalState({ kind: "none" }, "b");
  expect(status.getStatus().approval).toEqual(waiting);
  expect(changes).toEqual([expect.objectContaining({ approval: waiting })]);
  await status.focusSession("b", signal);
  await status.focusSession("a", signal);
  status.setApprovalState({ kind: "unavailable", reason: "offline" }, "b");
  expect(status.getStatus().approval).toEqual(waiting);
  expect(changes).toEqual([waiting, { kind: "none" }, waiting].map((approval) => expect.objectContaining({ approval })));
});
