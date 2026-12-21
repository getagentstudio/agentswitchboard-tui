import { expect, test } from "bun:test";
import { createData } from "../../../../vendors/opencode/packages/client/src/solid/data.ts";
import { ManualClockScheduler } from "../../tests/support/manual-clock-scheduler.ts";
import { OpenCode, type OpenCodeEvent } from "#opencode-client";
import type { GatewayRecord } from "#gateway/transport/gateway-frames";
import { Schema } from "#gateway/effect-runtime";
import { PluginWitnessAckResponse, PluginWitnessAnswerResponse } from "#gateway/contract/generated-contract";
import { PromptEchoRows } from "#app/driving/prompt-echo-rows";
import { SessionDrivingController } from "#app/driving/session-driving-controller";
import { syntheticOrigin } from "#app/launch/launch-transport";
import { fakeGatewayPages } from "#app/opencode/fake-gateway-pages";
import { createOpenCodeShimWithController } from "#app/opencode/open-code-shim";
import { OpenCodeStream } from "#app/opencode/open-code-stream";
import { renderSessionGate } from "#app/opencode/render-session-gate";
import { switchboardPluginRpcContract } from "#app/plugins/generated-plugin-contract";
import { SearchController, startFreshFirstLoad } from "#app/plugins/search-plugin";
import { attachStage1PluginWithHandle, type PluginHostContext } from "#app/plugins/switchboard-stage1/plugin-logic";
import { staleReasonEvicts } from "#app/plugins/switchboard-stage1/stale-reasons";
import {
  isPluginFocusResponse, isPluginStaleEvent, isPluginStatusResponse,
} from "#app/plugins/switchboard-stage1/plugin-wire-guards";
import type { AttachedSession } from "#app/session/session-attachment";

const A = "ses_a";
const B = "ses_b";
const directory = "/fixture";

function tab(id: string): AttachedSession {
  return { id, title: id, created: 1, workspace: { directory, projectId: "prj_tabs", name: "tabs" } };
}

function row(place: number, itemId = `msg_${place}`): GatewayRecord {
  return {
    sequence: BigInt(place),
    event: { kind: "itemStarted", item: { itemId, kind: { kind: "userMessage" }, text: itemId } },
  };
}

function rowIds(first: number, last: number): string[] {
  return Array.from({ length: last - first + 1 }, (_, index) => `msg_${first + index}`);
}

// Keep the renderer's witness channel, shim RPC, SSE, plugin and OpenCode store together.
// Control the Gateway pages, command replies, clock and the UI's loading signal.
class TabScreen {
  readonly clock = new ManualClockScheduler();
  readonly lifetime = new AbortController();
  readonly echoRows = new PromptEchoRows();
  readonly events = new OpenCodeStream(() => {}, { directory }, [], { clock: this.clock, echoRows: this.echoRows });
  readonly records: GatewayRecord[] = [];
  pageBarrier?: Promise<void>;
  checkBarrier?: Promise<void>;
  answerBarrier?: Promise<void>;
  readonly pages = fakeGatewayPages(this.records, { beforeReply: () => this.pageBarrier });
  readonly traces: Readonly<Record<string, unknown>>[] = [];
  readonly acks: Record<string, unknown>[] = [];
  readonly stale: string[] = [];
  readonly marked = new Set<string>();
  readonly listeners = new Map<string, (event: { data: unknown }) => void>();
  readonly now = (): number => this.clock.nowEpochMs();
  readonly trace = (event: Readonly<Record<string, unknown>>): void => void this.traces.push(event);
  readonly gateFor = renderSessionGate({
    scheduler: this.clock, now: this.now, events: this.events, trace: this.trace, witness: () => true,
  });
  readonly gate = this.gateFor(tab(B), 1n, this.pages.reader);
  private draws = 0;
  readonly driving = new SessionDrivingController({
    port: {
      submit: async (_, request) => ({
        commandId: request.requestId,
        outcome: { kind: "onRecord", receipt: 1n },
        routerReply: { kind: "answered", ending: { kind: "queued", eventNumber: 1, order: 1, version: 1 } },
      }),
      interrupt: async (_, request) => ({ commandId: request.requestId, outcome: { kind: "unreachable" } }),
      status: async (_, commandId) => ({ commandId, outcome: { kind: "unreachable" } }),
    },
    clock: { now: this.now, callBoundPassed: () => new Promise(() => {}) },
    randomBytes: (count) => new Uint8Array(count).fill(++this.draws),
    echoRows: this.echoRows,
    notify: () => {},
    trace: this.trace,
    lifetime: this.lifetime.signal,
  });
  readonly shim = createOpenCodeShimWithController({
    attached: tab(A),
    additionalSessions: [tab(B)],
    publicationGate: this.gateFor(tab(A), 1n, fakeGatewayPages([row(1, "msg_a")]).reader),
    additionalGates: new Map([[B, this.gate]]),
    events: this.events,
    trace: this.trace,
    temporaryDirectory: directory,
    driving: this.driving,
    now: this.now,
  });
  readonly api = OpenCode.make({
    baseUrl: syntheticOrigin,
    fetch: Object.assign(
      async (input: RequestInfo | URL, init?: RequestInit): Promise<Response> => {
        const request = new Request(input, init);
        // Bound a runaway repair loop even when its microtasks starve the test runner.
        if (this.acks.length > 12 && new URL(request.url).pathname.endsWith("/message")) {
          throw new Error("Too many page requests");
        }
        return this.shim.fetch(request);
      },
      { preconnect: fetch.preconnect },
    ),
  });
  deliver: (event: OpenCodeEvent) => void = () => {};
  readonly data = createData({
    api: () => this.api, directory,
    event: {
      on: () => () => {},
      listen: (handler) => {
        this.deliver = (event) => handler({ name: event.type, details: event });
        return () => {};
      },
    },
  });
  readonly session = this.data.session;
  // Only the methods use this client. The store and the plugin share the SSE subscription below.
  readonly client = this.api.rpc({ ...switchboardPluginRpcContract, events: {} });
  focusBarrier?: Promise<void>;
  searchBarrier?: Promise<void>;
  readonly rpc: ReturnType<PluginHostContext["client"]["rpc"]> = {
    status: async (input) => {
      const answer = await this.client.status(input);
      if (!isPluginStatusResponse(answer)) throw new Error("Invalid status");
      return answer;
    },
    focus: async (input) => {
      if (this.focusBarrier) await this.focusBarrier;
      const answer = await this.client.focus(input);
      if (!isPluginFocusResponse(answer)) throw new Error("Invalid focus");
      return answer;
    },
    witnessAck: async (input) => {
      this.acks.push(input);
      return Schema.decodeUnknownSync(PluginWitnessAckResponse)(await this.client.witnessAck(input));
    },
    witnessAnswer: async (input) => {
      if (input.groupId === "F3" && this.answerBarrier) {
        this.trace({ kind: "answer-held", matched: input.matched });
        await this.answerBarrier;
      }
      return Schema.decodeUnknownSync(PluginWitnessAnswerResponse)(await this.client.witnessAnswer(input));
    },
    openHit: async (input) => {
      const reply = await this.client.openHit(input);
      if (typeof reply === "object" && reply && "outcome" in reply) {
        const arm = reply.outcome;
        if (typeof arm === "object" && arm && "kind" in arm && arm.kind === "armed" &&
            "loadToken" in arm && typeof arm.loadToken === "string" &&
            "messageId" in arm && typeof arm.messageId === "string") {
          return { outcome: { kind: "armed", loadToken: arm.loadToken, messageId: arm.messageId } };
        }
      }
      throw new Error("Expected an armed hit");
    },
    search: async () => { throw new Error("Unexpected query"); },
    hitContext: async () => { throw new Error("Unexpected context"); },
  };
  readonly search = new SearchController({
    rpc: this.rpc, sessionId: () => B, onChange: () => {}, showSession: () => {},
    startNativeLoad: async (id, beforeLoad) => {
      if (this.searchBarrier) await this.searchBarrier;
      await startFreshFirstLoad({
        evict: this.session.evict, pendingSync: this.session.pending.sync,
        invalidate: this.session.message.invalidate, sync: this.session.message.sync,
      }, this.plugin.firstLoadsSettled, id, beforeLoad);
    },
  });
  private loadingEnded?: () => void;
  readonly plugin: ReturnType<typeof attachStage1PluginWithHandle>;
  private connected = false;

  constructor(options: { readonly withoutEvict?: boolean; readonly count?: number } = {}) {
    this.append(options.count ?? 40);
    const { evict, ...session } = this.session;
    this.plugin = attachStage1PluginWithHandle({
      client: { rpc: () => this.rpc },
      data: {
        on: (type, listener) => {
          this.listeners.set(type, listener);
          return () => void this.listeners.delete(type);
        },
        session: {
          ...session,
          ...(options.withoutEvict ? {} : { evict }),
          get: (id) => {
            const stored = session.get(id);
            return stored && { ...stored, title: stored.title ?? "" };
          },
          permission: { list: (id) => session.permission.list(id) ?? [] },
          form: { list: (id) => session.form.list(id) ?? [] },
        },
      },
      keymap: { layer: () => {} },
      ui: { slot: () => {}, router: { register: () => {}, navigate: () => {} } },
    }, {
      onStatus: () => {},
      onStaleAdded: (id) => this.marked.add(id),
      onStaleCleared: (id) => this.marked.delete(id),
      watchLoadingEnd: (loading, ended) => {
        this.loadingEnded = () => {
          if (!loading()) ended();
        };
      },
      now: this.now, sleep: (ms) => this.clock.sleep(ms),
      loadTokenFor: (begin) => this.search.loadTokenFor(begin),
      onSearchOpen: (event) => this.search.onSearchOpenEvent(event),
      renderFooter: () => null, renderSearchPage: () => null,
    });
    void this.listen();
  }

  private async listen(): Promise<void> {
    const { signal } = this.lifetime;
    try {
      for await (const event of this.api.event.subscribe({ signal })) {
        if (event.type === "server.connected") this.connected = true;
        this.deliver(event);
        if (event.type === "rpc.switchboard.stage1.stale" && isPluginStaleEvent(event.data)) {
          this.stale.push(event.data.reason);
        }
        if (event.type === "rpc.switchboard.stage1.witnessCheck" && this.checkBarrier) await this.checkBarrier;
        this.listeners.get(event.type)?.(event);
      }
    } catch (error) {
      if (!signal.aborted) throw error;
    }
  }

  [Symbol.dispose](): void {
    this.lifetime.abort();
    this.plugin.dispose();
    this.shim.dispose();
  }

  append(count: number): void {
    for (let index = 0; index < count; index++) this.records.push(row(this.records.length + 1));
  }

  ids(id = B): string[] {
    return this.session.message.list(id).map((message) => message.id);
  }

  pending(id = B): string[] {
    return this.session.pending.list(id).map((prompt) => prompt.id);
  }

  answers(): Readonly<Record<string, unknown>>[] {
    return this.traces.filter((event) => event.kind === "witness-answer" && event.sessionId === B);
  }

  mismatches(): number {
    return this.answers().filter((answer) => answer.matched === false).length;
  }

  async until(ready: () => boolean): Promise<void> {
    for (let turn = 0; turn < 50 && !ready(); turn++) await this.clock.tick(2);
    expect(ready(), JSON.stringify(this.traces.slice(-4))).toBe(true);
  }

  async witnessed(): Promise<void> {
    await this.until(() => !this.gate.hasActiveUnwitnessedBody() && !this.gate.isPositionFrozen());
    expect(this.answers().at(-1)).toMatchObject({ matched: true, accepted: true });
    expect(this.gate.getConfirmedPosition()).toBe(BigInt(this.records.length));
  }

  async openTwoPages(): Promise<void> {
    await this.until(() => this.connected);
    await this.session.sync(B);
    await this.plugin.reportScreenSession(B);
    await this.session.message.sync(B);
    await this.witnessed();
    await this.session.message.loadMore(B);
    this.loadingEnded?.();
    await this.witnessed();
    expect(this.ids()).toEqual(rowIds(this.records.length - 39, this.records.length));
    expect(this.answers()).toHaveLength(2);
    expect(this.mismatches()).toBe(0);
  }

  async queue(id = B): Promise<void> {
    await this.session.pending.sync(id);
    await this.api.session.prompt({ sessionID: id, id: `msg_q_${id}`, text: `msg_q_${id}`, delivery: "queue" });
    await this.until(() => this.pending(id).length === 1);
    expect(this.ids(id).at(-1)).toBe(`msg_q_${id}`);
  }

  reconnect(): void {
    // OpenCode invalidates its cached reads when the connection drops.
    this.session.message.invalidate(B);
    this.session.pending.invalidate(B);
    this.gate.onScreenStreamReconnect();
  }

  async openHit(depth: number): Promise<void> {
    const place = String(this.records.length - depth + 1);
    const itemId = `msg_${place}`;
    await this.search.openInTranscript({
      sessionId: B, hit: { historyId: "history-1", itemId, place, revision: place },
      matchedField: "userMessage", snippet: itemId, depthAtCut: depth,
    });
    await this.witnessed();
    expect(this.search.open).toEqual({ kind: "opened", messageId: itemId, hitDepth: depth });
  }
}

test("R39 a change during the switch to B reads one fresh page and witnesses it", async () => {
  using screen = new TabScreen();
  await screen.openTwoPages();
  await screen.plugin.reportScreenSession(A);
  const focus = Promise.withResolvers<void>();
  screen.focusBarrier = focus.promise;
  const before = screen.pages.calls.length;
  const switching = screen.plugin.reportScreenSession(B);
  expect(screen.shim.status.screenSession()).toBe(A);
  screen.append(1);
  expect(screen.shim.status.admitLiveChange(B)).toBe(false);
  await screen.until(() => screen.marked.has(B));
  focus.resolve();
  expect((await switching)?.staleReload).toBe(true);
  await screen.witnessed();
  expect(screen.pages.calls.length - before).toBe(1);
  expect(screen.ids()).toEqual(rowIds(22, 41));
  expect(screen.mismatches()).toBe(0);
});

test("R39 a 25-row off-screen gap reloads only B and leaves A's transcript and queue intact", async () => {
  using screen = new TabScreen();
  await screen.openTwoPages();
  await screen.session.sync(A);
  await screen.plugin.reportScreenSession(A);
  await screen.session.message.sync(A);
  await screen.until(() => screen.answers().length === 2 && screen.traces.some(
    (event) => event.kind === "witness-answer" && event.sessionId === A && event.matched === true,
  ));
  await screen.queue(A);
  const before = screen.pages.calls.length;
  screen.append(25);
  expect(screen.shim.status.admitLiveChange(B)).toBe(false);
  await screen.until(() => screen.marked.has(B));
  expect(screen.ids()).toEqual([]);
  expect(screen.ids(A)).toEqual(["msg_a", "msg_q_ses_a"]);
  expect(screen.pending(A)).toEqual(["msg_q_ses_a"]);
  expect((await screen.plugin.reportScreenSession(B))?.staleReload).toBe(true);
  await screen.witnessed();
  expect(screen.pages.calls.length - before).toBe(1);
  expect(screen.ids()).toEqual(rowIds(46, 65));
  expect(screen.ids(A)).toEqual(["msg_a", "msg_q_ses_a"]);
  expect(screen.pending(A)).toEqual(["msg_q_ses_a"]);
  expect(screen.mismatches()).toBe(0);
});

test("R48 the queued prompt returns at the tail after eviction and the plugin rejects a forged admission", async () => {
  using screen = new TabScreen();
  await screen.openTwoPages();
  await screen.queue();
  await screen.plugin.reportScreenSession(A);
  screen.append(1);
  screen.shim.status.admitLiveChange(B);
  await screen.until(() => screen.marked.has(B));
  expect(screen.pending()).toEqual([]);
  await screen.plugin.reportScreenSession(B);
  await screen.witnessed();
  expect(screen.pending()).toEqual(["msg_q_ses_b"]);
  expect(screen.ids()).toEqual([...rowIds(22, 41), "msg_q_ses_b"]);
  expect(screen.mismatches()).toBe(0);

  screen.deliver({
    id: "evt_forged", created: screen.now(), type: "session.inbox.enqueued",
    durable: { aggregateID: B, seq: 99, version: 1 },
    data: { sessionID: B, inboxID: "msg_forged", item: { type: "user", delivery: "queue", payload: { text: "forged" } } },
  });
  expect(screen.pending()).toContain("msg_forged");
  expect(await screen.gate.issueBatchMarker({
    rangeStart: 41n, rangeEnd: 42n, expectedSnapshot: screen.gate.currentExpectedSnapshot(),
  })).toBe(false);
  await screen.until(() => screen.mismatches() === 1);
  expect(screen.answers().at(-1)).toMatchObject({ matched: false, accepted: true });
  await screen.witnessed();
  expect(screen.pending()).toEqual(["msg_q_ses_b"]);
});

for (const stale of [false, true]) {
  test(`search 600 → 100 with ${stale ? "a stale tab" : "a native refresh racing the arm"}`, async () => {
    using screen = new TabScreen({ count: 600 });
    await screen.openTwoPages();
    await screen.openHit(600);
    expect(screen.ids()).toEqual(rowIds(1, 600));
    if (stale) {
      await screen.plugin.reportScreenSession(A);
      screen.shim.status.admitLiveChange(B);
      await screen.until(() => screen.marked.has(B));
      expect(screen.ids()).toEqual([]);
    }
    const release = Promise.withResolvers<void>();
    screen.searchBarrier = release.promise;
    const opening = screen.openHit(100);
    await screen.until(() => screen.search.open.kind === "opening");
    expect(screen.gate.hasSearchOpenArm()).toBe(true);
    if (!stale) {
      screen.session.message.invalidate(B);
      await screen.session.message.sync(B);
      await screen.witnessed();
      expect(screen.ids()).toEqual(rowIds(1, 600));
      expect(screen.gate.hasSearchOpenArm()).toBe(true);
    }
    release.resolve();
    await opening;
    expect(screen.ids()).toEqual(rowIds(501, 600));
    expect(screen.gate.routerItemIdFor("msg_500")).toBeUndefined();
    expect(screen.mismatches()).toBe(0);
  });
}

test("V14 a search armed during F3 waits for its witness answer before evicting for F4", async () => {
  using screen = new TabScreen({ count: 600 });
  await screen.openTwoPages();
  const page = Promise.withResolvers<void>();
  const check = Promise.withResolvers<void>();
  const answer = Promise.withResolvers<void>();
  screen.pageBarrier = page.promise;
  screen.checkBarrier = check.promise;
  screen.answerBarrier = answer.promise;
  screen.session.message.invalidate(B);
  const refresh = screen.session.message.sync(B);
  await screen.until(() => screen.pages.calls.length === 3);
  const opening = screen.openHit(100);
  await screen.until(() => screen.search.open.kind === "opening");
  page.resolve();
  await refresh;
  await screen.clock.tick(0);
  check.resolve();
  await screen.until(() => screen.traces.some((event) => event.kind === "answer-held"));
  expect(screen.traces.find((event) => event.kind === "answer-held")?.matched).toBe(true);
  expect(screen.ids()).toEqual(rowIds(561, 600));
  expect(screen.acks).toHaveLength(3);
  screen.answerBarrier = undefined;
  answer.resolve();
  await opening;

  expect(screen.answers().slice(2)).toMatchObject([
    { groupId: "F3", matched: true, accepted: true },
    { groupId: "F4", matched: true, accepted: true },
  ]);
  expect(screen.pages.calls.slice(2).map((call) => call.selector.kind)).toEqual(["newest", "newestThroughHit"]);
  expect(screen.gate.getGeneration()).toBe(1);
  expect(screen.mismatches()).toBe(0);
  expect(screen.ids()).toEqual(rowIds(501, 600));
});

test("an unknown wire reason never evicts the transcript", () => {
  expect(staleReasonEvicts("unknown-wire-reason")).toBe(false);
});

test("A30 the first eviction without session.evict parks the tab without retries", async () => {
  using screen = new TabScreen({ withoutEvict: true });
  await screen.openTwoPages();
  await screen.plugin.reportScreenSession(A);
  screen.shim.status.admitLiveChange(B);
  await screen.until(() => screen.marked.has(B));
  expect((await screen.plugin.reportScreenSession(B))?.staleReload).toBe(true);
  expect(screen.pages.calls).toHaveLength(2);
  expect(screen.acks).toHaveLength(2);
  const response = await screen.shim.fetch(new Request(`${syntheticOrigin}/api/session/${B}/message`));
  expect(response.status).toBe(503);
  await screen.clock.tick(650);
  expect(screen.acks).toHaveLength(3);
  expect(screen.acks.at(-1)).toMatchObject({ accepted: false, reason: "a30-evict-unavailable" });
  expect(screen.gate.isPositionFrozen()).toBe(true);
  expect(screen.ids()).toEqual(rowIds(1, 40));
  expect(screen.mismatches()).toBe(0);
  expect(screen.stale).toEqual(["changed-while-away", "first-load-ack-declined"]);
});

for (const missed of [0, 1, 5, 19]) {
  test(`SSE reconnect keeps loaded rows and exhausted cursor across ${missed} missed messages`, async () => {
    using screen = new TabScreen();
    await screen.openTwoPages();
    expect(screen.session.message.more(B)).toBe(false);
    screen.append(missed);
    screen.reconnect();
    await screen.until(() => screen.stale.includes("screen-stream-reconnected"));
    expect(screen.ids().slice(0, 40)).toEqual(rowIds(1, 40));
    await screen.witnessed();
    expect(screen.ids()).toEqual(rowIds(1, 40 + missed));
    expect(screen.gate.routerItemIdFor("msg_1")).toBe("msg_1");
    expect(screen.session.message.more(B)).toBe(false);
    expect(screen.answers()).toHaveLength(3);
    expect(screen.mismatches()).toBe(0);
  });
}

test("a queued prompt delivered during disconnect moves to history exactly once", async () => {
  using screen = new TabScreen();
  await screen.openTwoPages();
  await screen.queue();
  expect(screen.echoRows.claimByAlias(B, "msg_q_ses_b")).toBe(true);
  screen.records.push(row(41, "msg_q_ses_b"), row(42));
  screen.reconnect();
  await screen.witnessed();
  expect(screen.pending()).toEqual([]);
  expect(screen.ids()).toEqual([...rowIds(1, 40), "msg_q_ses_b", "msg_42"]);
  expect(screen.gate.routerItemIdFor("msg_q_ses_b")).toBe("msg_q_ses_b");
  expect(screen.mismatches()).toBe(0);
});

for (const missed of [20, 25]) {
  test(`I2 a ${missed}-message SSE gap declines the bridge and reloads one fresh page without a mismatch event`, async () => {
    using screen = new TabScreen();
    await screen.openTwoPages();
    screen.append(missed);

    screen.reconnect();
    await screen.witnessed();

    expect(screen.traces.filter((event) => event.kind === "page-served").map((event) => event.status))
      .toEqual([200, 200, 200, 503, 200]);
    expect(screen.acks).toContainEqual(expect.objectContaining({ reason: "older-load-not-active", accepted: false }));
    // The rejected sync answers late. Its marker was retired before it could trigger a second repair.
    expect(screen.answers().filter((answer) => answer.matched === false))
      .toEqual([expect.objectContaining({ accepted: false })]);
    expect(screen.stale).toEqual(["screen-stream-reconnected", "older-load-ack-declined"]);
    expect(screen.ids()).toEqual(rowIds(21 + missed, 40 + missed));
  });
}

test("an unwitnessed page's message GET cannot release a live replacement waiter", async () => {
  using screen = new TabScreen();
  await screen.openTwoPages();
  screen.session.message.invalidate(B);
  await screen.session.message.sync(B);
  expect(screen.gate.hasActiveUnwitnessedBody()).toBe(true);
  const waiter = screen.gate.waitForMessageReplacement("msg_21");
  let settled = false;
  void waiter.then(() => { settled = true; });
  const read = (): Promise<Response> =>
    Promise.resolve(screen.shim.fetch(new Request(`${syntheticOrigin}/api/session/${B}/message/msg_21`)));
  expect((await read()).status).toBe(200);
  expect(settled).toBe(false);
  await screen.witnessed();
  expect((await read()).status).toBe(200);
  expect(await waiter).toBe(true);
});

test("eviction retires the first-page marker before a delayed witness can trigger repair", async () => {
  using screen = new TabScreen();
  await screen.openTwoPages();
  screen.session.message.invalidate(B);
  await screen.session.message.sync(B);
  expect(screen.gate.hasActiveUnwitnessedBody()).toBe(true);
  screen.gate.markHistoryEvicted();
  screen.session.evict(B);
  expect(screen.gate.hasActiveUnwitnessedBody()).toBe(false);
  await screen.until(() => screen.answers().length === 3);
  expect(screen.answers().at(-1)).toMatchObject({ matched: false, accepted: false });
  expect(screen.stale).toEqual([]);
  expect(screen.gate.isPositionFrozen()).toBe(false);
});

for (const reason of [
  "oversized-gateway-event", "gateway-observation-ended", "cursor-invalidated",
  "gateway-reopen-denied", "gateway-reconnect-failed",
] as const) {
  test(`M7a ${reason} keeps the on-screen transcript and queue marked stale without a page read`, async () => {
    using screen = new TabScreen();
    await screen.openTwoPages();
    await screen.queue();
    const before = screen.pages.calls.length;
    screen.shim.status.markSessionStale(B, reason);
    await screen.until(() => screen.marked.has(B));
    expect(screen.shim.status.getStatus().staleSessionIds).toContain(B);
    expect(screen.pages.calls.length - before).toBe(0);
    expect(screen.ids()).toEqual([...rowIds(1, 40), "msg_q_ses_b"]);
    expect(screen.pending()).toEqual(["msg_q_ses_b"]);
    expect(screen.mismatches()).toBe(0);
  });
}

for (const reason of ["changed-while-away", "live-follow-moved"] as const) {
  test(`M7b ${reason} on screen forces an immediate witnessed reload`, async () => {
    using screen = new TabScreen();
    await screen.openTwoPages();
    await screen.queue();
    const before = screen.pages.calls.length;
    screen.append(1);
    screen.shim.status.markSessionStale(B, reason, false);
    await screen.until(() => screen.stale.includes(reason));
    expect(screen.pages.calls.length - before).toBe(1);
    await screen.witnessed();
    expect(screen.ids()).toEqual([...rowIds(22, 41), "msg_q_ses_b"]);
    expect(screen.pending()).toEqual(["msg_q_ses_b"]);
    expect(screen.mismatches()).toBe(0);
    expect(screen.marked.has(B)).toBe(false);
  });
}
