import { ManualClockScheduler } from "../../tests/support/manual-clock-scheduler.ts";
import { describe, expect, test } from "bun:test";
import type { GatewayRecord } from "#gateway/transport/gateway-frames";
import { fakeGatewayPages, type FakePageCall } from "#app/opencode/fake-gateway-pages";
import { SessionPublicationGate } from "#app/opencode/publication-gate";
import { SEARCH_OPEN_ARM_TTL_MS } from "#app/opencode/publication-search-open";
import type {
  PluginSearchOpenEvent,
  PluginWitnessBeginEvent,
  PluginWitnessCheckEvent,
} from "#app/plugins/generated-plugin-contract";

const binding = {
  machineId: "local-gateway",
  consumerId: "tui-open-test",
  linkId: "unix-1",
  attachmentId: "att-1",
  historyId: "epoch-1",
};

/** `count` user messages at places 1..count; message `n` is `count - n + 1` deep. */
function userRecords(count: number): GatewayRecord[] {
  return Array.from({ length: count }, (_, index) => ({
    sequence: BigInt(index + 1),
    event: {
      kind: "sessionItem" as const,
      item: {
        id: `u${index + 1}`,
        turn: null,
        order: String(index + 1),
        firstSeenAtMs: 1_700_000_000_000,
        body: { kind: "user" as const, body: { kind: "message" as const, sender: "", text: { cut: false, text: `Message ${index + 1}` } } },
      },
    },
  }));
}

interface Harness {
  readonly gate: SessionPublicationGate;
  readonly calls: FakePageCall[];
  readonly begins: PluginWitnessBeginEvent[];
  readonly checks: PluginWitnessCheckEvent[];
  readonly openEvents: PluginSearchOpenEvent[];
  /** Resolves once `count` witness begins have been emitted. */
  readonly beginsReached: (count: number) => Promise<void>;
  /** Move the gate's clock (the test owns it; nothing else moves it). */
  readonly advance: (milliseconds: number) => void;
}

function harness(records: readonly GatewayRecord[]): Harness {
  const begins: PluginWitnessBeginEvent[] = [];
  const checks: PluginWitnessCheckEvent[] = [];
  const openEvents: PluginSearchOpenEvent[] = [];
  const waiters: { readonly count: number; readonly resolve: () => void }[] = [];
  const clock = new ManualClockScheduler();
  clock.setEpochMs(1_000_000);
  const { reader, calls } = fakeGatewayPages(records);
  const gate = new SessionPublicationGate({ scheduler: clock,
    sessionId: "ses_open",
    sessionTitle: "Open",
    binding,
    pageReader: reader,
    witnessTimeoutMs: 500,
    now: () => clock.nowEpochMs(),
    onSearchOpenEvent: (event) => openEvents.push(event),
    channel: {
      enabled: () => true,
      emitBegin: (begin) => {
        begins.push(begin);
        for (const waiter of waiters.filter((entry) => begins.length >= entry.count)) waiter.resolve();
      },
      emitCheck: (check) => checks.push(check),
      emitStale: () => {},
      publishLiveEvent: () => {},
    },
  });
  const beginsReached = (count: number): Promise<void> =>
    begins.length >= count ? Promise.resolve() : new Promise((resolve) => waiters.push({ count, resolve }));
  const advance = (milliseconds: number): void => {
    clock.advanceBy(milliseconds);
  };
  return { gate, calls, begins, checks, openEvents, beginsReached, advance };
}

function hitRef(place: number) {
  return { historyId: "history-1", itemId: `u${place}`, place: String(place), revision: String(place) };
}

function arm(gate: SessionPublicationGate, place: number, depth: number) {
  return gate.armSearchOpen(
    { sessionId: "ses_open", hit: hitRef(place), depthAtCut: depth, witnessedCutN: "700" },
    `msg_u${place}`,
  );
}

async function nextBegin(h: Harness, count: number): Promise<PluginWitnessBeginEvent> {
  await h.beginsReached(count);
  return h.begins[count - 1]!;
}

describe("Search-open first response bound to one native load (R22, R37, A16)", () => {
  test("a concurrent refresh without the token gets an ordinary page; only the intended load claims the arm", async (): Promise<void> => {
    const h = harness(userRecords(700));
    const armed = arm(h.gate, 101, 600);
    expect(armed.kind).toBe("armed");
    if (armed.kind !== "armed") return;

    // The refresh races ahead: its ACK carries no token.
    const refresh = h.gate.handlePageRequest({ limit: 200, order: "desc" });
    const refreshBegin = await nextBegin(h, 1);
    h.gate.receiveWitnessAck({ ...refreshBegin, accepted: true });
    const refreshPage = await refresh;
    expect(refreshPage.status).toBe(200);
    expect(refreshPage.data).toHaveLength(200);
    expect(h.calls[0]).toEqual({ selector: { kind: "newest" }, messageLimit: 200 });
    expect(h.gate.hasSearchOpenArm()).toBe(true);

    // The intended native load acknowledges with the token and receives every message down to the hit.
    const intended = h.gate.handlePageRequest({ limit: 200, order: "desc" });
    const intendedBegin = await nextBegin(h, 2);
    h.gate.receiveWitnessAck({ ...intendedBegin, accepted: true, loadToken: armed.loadToken });
    const opened = await intended;
    expect(opened.status).toBe(200);
    expect(opened.data).toHaveLength(600);
    expect(opened.data?.at(-1)?.id).toBe("msg_u101");
    expect(h.calls[1]?.selector.kind).toBe("newestThroughHit");
    expect(h.calls[1]?.messageLimit).toBe(600);
    expect(h.gate.hasSearchOpenArm()).toBe(false);
    expect(h.openEvents).toEqual([
      { kind: "opened", sessionId: "ses_open", loadToken: armed.loadToken, messageId: "msg_u101", hitDepth: 600 },
    ]);

    // The retired arm cannot be reused: a later load with the same token gets an ordinary page.
    const reuse = h.gate.handlePageRequest({ limit: 200, order: "desc" });
    const reuseBegin = await nextBegin(h, 3);
    h.gate.receiveWitnessAck({ ...reuseBegin, accepted: true, loadToken: armed.loadToken });
    expect((await reuse).data).toHaveLength(200);
    expect(h.calls[2]?.selector.kind).toBe("newest");
  });

  test("a load that began before the arm cannot claim it even with the right token", async (): Promise<void> => {
    const h = harness(userRecords(50));
    const early = h.gate.handlePageRequest({ limit: 20, order: "desc" });
    const earlyBegin = await nextBegin(h, 1);
    const armed = arm(h.gate, 10, 41);
    if (armed.kind !== "armed") throw new Error("expected an arm");
    h.gate.receiveWitnessAck({ ...earlyBegin, accepted: true, loadToken: armed.loadToken });
    expect((await early).data).toHaveLength(20);
    expect(h.calls[0]?.selector.kind).toBe("newest");
    expect(h.gate.hasSearchOpenArm()).toBe(true);
  });

  test("depth 601 is refused before any arm; a hit that moved past 600 at the fresh cut is declined with an ordinary page", async (): Promise<void> => {
    const h = harness(userRecords(700));
    expect(arm(h.gate, 100, 601)).toEqual({ kind: "tooDeep", depth: 601, limit: 600 });
    expect(h.gate.hasSearchOpenArm()).toBe(false);

    // Armed at depth 600 by the search's cut, but the fresh cut puts u99 602 deep.
    const armed = arm(h.gate, 99, 600);
    if (armed.kind !== "armed") throw new Error("expected an arm");
    const load = h.gate.handlePageRequest({ limit: 200, order: "desc" });
    const begin = await nextBegin(h, 1);
    h.gate.receiveWitnessAck({ ...begin, accepted: true, loadToken: armed.loadToken });
    const page = await load;
    expect(page.data).toHaveLength(200);
    expect(h.calls.map((call) => call.selector.kind)).toEqual(["newestThroughHit", "newest"]);
    expect(h.openEvents).toEqual([
      { kind: "declinedTooDeep", sessionId: "ses_open", loadToken: armed.loadToken, limit: 600 },
    ]);
  });

  test("a remote hit with no measured depth is armed, opened at the depth the fresh cut measured, or declined past 600", async (): Promise<void> => {
    // Arrange: two hits a Router search found, neither with a depth: u651 is 50 deep, u50 is 651 deep.
    const h = harness(userRecords(700));
    const unmeasured = (place: number) =>
      h.gate.armSearchOpen({ sessionId: "ses_open", hit: hitRef(place) }, `msg_u${place}`);

    // Act: open the shallow hit, then the deep one.
    const shallow = unmeasured(651);
    if (shallow.kind !== "armed") throw new Error("expected an arm");
    const first = h.gate.handlePageRequest({ limit: 200, order: "desc" });
    h.gate.receiveWitnessAck({ ...(await nextBegin(h, 1)), accepted: true, loadToken: shallow.loadToken });
    const opened = await first;
    const deep = unmeasured(50);
    if (deep.kind !== "armed") throw new Error("expected an arm");
    const second = h.gate.handlePageRequest({ limit: 200, order: "desc" });
    h.gate.receiveWitnessAck({ ...(await nextBegin(h, 2)), accepted: true, loadToken: deep.loadToken });
    const declined = await second;

    // Assert
    expect(opened.data).toHaveLength(50);
    expect(declined.data).toHaveLength(200);
    expect(h.calls.map((call) => call.selector.kind)).toEqual(["newestThroughHit", "newestThroughHit", "newest"]);
    expect(h.openEvents).toEqual([
      { kind: "opened", sessionId: "ses_open", loadToken: shallow.loadToken, messageId: "msg_u651", hitDepth: 50 },
      { kind: "declinedTooDeep", sessionId: "ses_open", loadToken: deep.loadToken, limit: 600 },
    ]);
  });

  test("an arm its load did not claim within the expiry on the gate's clock retires and the load gets an ordinary page", async (): Promise<void> => {
    const h = harness(userRecords(30));
    const armed = arm(h.gate, 5, 26);
    if (armed.kind !== "armed") throw new Error("expected an arm");
    h.advance(SEARCH_OPEN_ARM_TTL_MS + 1);

    const load = h.gate.handlePageRequest({ limit: 20, order: "desc" });
    const begin = await nextBegin(h, 1);
    h.gate.receiveWitnessAck({ ...begin, accepted: true, loadToken: armed.loadToken });

    expect((await load).data).toHaveLength(20);
    expect(h.calls.map((call) => call.selector.kind)).toEqual(["newest"]);
    expect(h.openEvents).toEqual([
      { kind: "retired", sessionId: "ses_open", loadToken: armed.loadToken, reason: "arm-expired" },
    ]);
  });

  test("an arm claimed on the last tick of its expiry still opens", async (): Promise<void> => {
    const h = harness(userRecords(30));
    const armed = arm(h.gate, 5, 26);
    if (armed.kind !== "armed") throw new Error("expected an arm");
    h.advance(SEARCH_OPEN_ARM_TTL_MS);

    const load = h.gate.handlePageRequest({ limit: 20, order: "desc" });
    const begin = await nextBegin(h, 1);
    h.gate.receiveWitnessAck({ ...begin, accepted: true, loadToken: armed.loadToken });

    expect((await load).data).toHaveLength(26);
    expect(h.openEvents.map((event) => event.kind)).toEqual(["opened"]);
  });

  test("a claimed load retired by a screen reconnect reports the arm retired and opens nothing", async (): Promise<void> => {
    const h = harness(userRecords(30));
    const armed = arm(h.gate, 5, 26);
    if (armed.kind !== "armed") throw new Error("expected an arm");
    const load = h.gate.handlePageRequest({ limit: 20, order: "desc" });
    const begin = await nextBegin(h, 1);
    h.gate.onScreenStreamReconnect();
    h.gate.receiveWitnessAck({ ...begin, accepted: true, loadToken: armed.loadToken });
    expect((await load).status).toBe(503);
    expect(h.openEvents.filter((event) => event.kind === "opened")).toEqual([]);
  });
});
