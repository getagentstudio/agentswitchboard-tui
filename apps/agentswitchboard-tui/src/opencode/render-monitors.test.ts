import { ManualClockScheduler } from "../../tests/support/manual-clock-scheduler.ts";
import { expect, test } from "bun:test";
import { OpenCodeStream } from "#app/opencode/open-code-stream";
import { SessionPublicationGate } from "#app/opencode/publication-gate";
import type { GatewayCommandResult } from "#gateway/transport/gateway-client";
import { PromptEchoRows } from "#app/driving/prompt-echo-rows";
import { SessionDrivingController } from "#app/driving/session-driving-controller";
import {
  LIVE_FOLLOW_MOVED,
  LiveFollowHandoffs,
  monitorExtraSession,
  type SessionTurnFollower,
} from "#app/opencode/render-monitors";
import { createShimStatusController } from "#app/opencode/shim-status-controller";
import type {
  AttachedSession,
  AttachmentAdmission,
  AttachmentObservation,
} from "#app/session/session-attachment";
import { SessionProjection } from "#app/session/session-projection";

/**
 * Gap C: the link holds one live follow, so observing the session on the screen ends the follow
 * of a tab the screen left with `closed`. That handoff must not read as a lost link: the tab is
 * marked stale, waits, and opens its observation again when the screen returns to it.
 */

const sessionB: AttachedSession = {
  id: "ses_b",
  title: "Tab B",
  workspace: { directory: "/handoff", projectId: "prj_handoff", name: "handoff" },
  created: 1_700_000_000_000,
};

const snapshotOfB = {
  session: sessionB,
  cursor: { epoch: 1n, sequence: 5n },
  entries: [],
};

/** An observation that hands out `observations`, then more as pushed, until closed. */
function observation(...observations: readonly AttachmentObservation[]): {
  readonly stream: ReadableStream<AttachmentObservation>;
  readonly push: (next: AttachmentObservation) => void;
  readonly end: () => void;
} {
  let push: (next: AttachmentObservation) => void = (): void => {};
  let end: () => void = (): void => {};
  const stream = new ReadableStream<AttachmentObservation>({
    start: (controller): void => {
      for (const next of observations) controller.enqueue(next);
      push = (next): void => controller.enqueue(next);
      end = (): void => controller.close();
    },
  });
  return { stream, push: (next) => push(next), end: () => end() };
}

/**
 * Tab B's monitor whose first observation ends with `reason`; records re-opens, stale marks and
 * closes of the first attachment. With `endingHeld`, the ending waits for `deliverEnding()`.
 */
function monitorEndingWith(
  reason: "closed" | "lost",
  options: { readonly endingHeld?: boolean; readonly driving?: SessionTurnFollower } = {},
) {
  const traces: Readonly<Record<string, unknown>>[] = [];
  const stale: string[] = [];
  const opened: string[] = [];
  let firstAttachmentCloses = 0;
  const lifetime = new AbortController();
  const clock = new ManualClockScheduler();
  const handoffs = new LiveFollowHandoffs();
  const events = new OpenCodeStream((): void => {}, { directory: "/handoff" }, [], { clock });
  const status = createShimStatusController({
    events,
    trace: (event) => traces.push(event),
    refusedWriteCount: () => 0,
  });
  const caughtUp = Promise.withResolvers<void>();
  const markStale = status.markSessionStale;
  status.markSessionStale = (sessionId, staleReason, refreshNow): void => {
    stale.push(staleReason);
    if (staleReason === "gateway-catching-up") caughtUp.resolve();
    markStale(sessionId, staleReason, refreshNow);
  };
  const ending: AttachmentObservation = { kind: "ended", reason };
  const first = options.endingHeld ? observation() : observation(ending);
  const reopened = observation({ kind: "snapshot", snapshot: snapshotOfB });
  const monitoring = monitorExtraSession({
    scheduler: clock,
    extra: {
      sessionId: "ses_b",
      attachment: {
        observations: first.stream,
        close: (): void => {
          firstAttachmentCloses += 1;
        },
      },
      reader: first.stream.getReader(),
      pageReader: undefined,
      projection: new SessionProjection(snapshotOfB),
      gate: new SessionPublicationGate({ scheduler: clock,
        now: () => 0,
        sessionId: "ses_b",
        sessionTitle: sessionB.title,
        binding: { machineId: "m", consumerId: "c", linkId: "l", attachmentId: "a", historyId: "h" },
        pageReader: { readPage: () => Promise.reject(new Error("no page in this check")) },
        channel: {
          enabled: () => false,
          emitBegin: () => {},
          emitCheck: () => {},
          emitStale: () => {},
          publishLiveEvent: () => {},
        },
      }),
    },
    port: {
      open: async (sessionId): Promise<AttachmentAdmission> => {
        opened.push(sessionId);
        return { kind: "attached", attachment: { observations: reopened.stream, close: reopened.end } };
      },
    },
    status,
    trace: (event) => traces.push(event),
    signal: lifetime.signal,
    isPluginWitnessActive: () => false,
    handoffs,
    ...(options.driving ? { driving: options.driving } : {}),
  });
  return {
    status,
    stale,
    opened,
    traces,
    handoffs,
    deliverEnding: (): void => first.push(ending),
    firstAttachmentCloses: (): number => firstAttachmentCloses,
    /** Settles once the tab's observation opened again and its reload was asked for. */
    reopened: caughtUp.promise,
    monitoring,
    handedOff: (): boolean => traces.some((trace) => trace.kind === "live-follow-handed-off"),
    async close(): Promise<void> {
      lifetime.abort();
      reopened.end();
      await monitoring;
    },
  };
}

/** Lets `turns` turns of the event loop pass. */
async function loopTurns(turns: number): Promise<void> {
  for (let turn = 0; turn < turns; turn++) {
    await new Promise<void>((resolve) => setImmediate(resolve));
  }
}

test("a follow handed to the session on the screen marks the tab stale, keeps the link connected, and reopens on return", async (): Promise<void> => {
  // Arrange
  const tab = monitorEndingWith("closed");

  // Act: the handoff arrives; the screen stays away for a while, then returns to B.
  await loopTurns(20);
  const openedWhileAway = [...tab.opened];
  tab.handoffs.returned("ses_b");
  await tab.reopened;

  // Assert
  expect(tab.handedOff()).toBe(true);
  expect(tab.stale).toEqual([LIVE_FOLLOW_MOVED, "gateway-catching-up"]);
  expect(tab.status.getStatus().link).toEqual({ kind: "connected" });
  expect(openedWhileAway).toEqual([]);
  expect(tab.opened).toEqual(["ses_b"]);
  await tab.close();
});

test("an observation that ended as lost is not a handoff: no wait for the screen, and no reopen as one", async (): Promise<void> => {
  // Arrange
  const tab = monitorEndingWith("lost");

  // Act
  await tab.monitoring;

  // Assert
  expect(tab.handedOff()).toBe(false);
  expect(tab.stale).toEqual(["gateway-observation-ended"]);
  expect(tab.opened).toEqual([]);
  await tab.close();
});

test("a return to a handed-off tab opens it again at once, with no backoff, and leaves the old attachment's page reads open (B1)", async (): Promise<void> => {
  // Arrange: the handoff has been read and the tab is parked.
  const tab = monitorEndingWith("closed");
  await loopTurns(20);
  const parked = tab.handedOff() && tab.opened.length === 0;

  // Act: the screen returns; a few event-loop turns pass, far short of any backoff timer.
  tab.handoffs.returned("ses_b");
  await loopTurns(10);

  // Assert
  expect(parked).toBe(true);
  expect(tab.opened).toEqual(["ses_b"]);
  expect(tab.stale).toEqual([LIVE_FOLLOW_MOVED, "gateway-catching-up"]);
  expect(tab.firstAttachmentCloses()).toBe(0);
  await tab.close();
});

test("a quick B → A → B whose return comes before B's monitor reads the handoff never parks B (B2)", async (): Promise<void> => {
  // Arrange: B's observation is open; its `closed` is still on the way.
  const tab = monitorEndingWith("closed", { endingHeld: true });
  await loopTurns(5);

  // Act: the screen leaves B for A and comes back to B, then B's monitor reads the handoff.
  tab.handoffs.returned("ses_a");
  tab.handoffs.returned("ses_b");
  tab.deliverEnding();
  await loopTurns(20);

  // Assert: B opened again at once and its reload was asked for; nothing is left parked.
  expect(tab.handedOff()).toBe(true);
  expect(tab.opened).toEqual(["ses_b"]);
  expect(tab.stale).toEqual([LIVE_FOLLOW_MOVED, "gateway-catching-up"]);
  await tab.close();
});

test("when an extra tab's observation is back, a command on it whose fate is unknown is asked about once and never resent (R43)", async (): Promise<void> => {
  // Arrange: a prompt on tab B was cut with the link; its fate is unknown.
  const calls: string[] = [];
  const answer = (tool: string, commandId: string, outcome: GatewayCommandResult["outcome"]) => {
    calls.push(tool);
    return Promise.resolve({ commandId, outcome });
  };
  const driving = new SessionDrivingController({
    port: {
      submit: (_sessionId, request) => answer("submit", request.requestId, { kind: "unknown", cause: "linkDropped" }),
      interrupt: (_sessionId, request) => answer("interrupt", request.requestId, { kind: "unreachable" }),
      status: (_sessionId, commandId) => answer("status", commandId, { kind: "onRecord", receipt: 6n }),
    },
    clock: { now: () => 1_765_000_000_000, callBoundPassed: () => new Promise((): void => {}) },
    randomBytes: (count) => new Uint8Array(count).fill(3),
    echoRows: new PromptEchoRows(),
    notify: (): void => {},
    trace: (): void => {},
    lifetime: new AbortController().signal,
  });
  await driving.sendPrompt({ sessionId: "ses_b", rowId: "msg_b", text: "cut", delivery: "sendNow" });
  const tab = monitorEndingWith("closed", { driving });
  await loopTurns(20);
  const callsWhileAway = [...calls];

  // Act: the screen returns to B and B's observation opens again.
  tab.handoffs.returned("ses_b");
  await tab.reopened;
  await loopTurns(10);

  // Assert
  expect(callsWhileAway).toEqual(["submit"]);
  expect(calls).toEqual(["submit", "status"]);
  expect(driving.commandStates().map((command) => command.state)).toEqual(["recorded"]);
  await tab.close();
});

test("a handoff read while the screen is on another session still parks the tab until it returns", async (): Promise<void> => {
  // Arrange
  const tab = monitorEndingWith("closed", { endingHeld: true });
  await loopTurns(5);

  // Act: the screen went B → A → B → A; only then does B's monitor read the handoff.
  tab.handoffs.returned("ses_a");
  tab.handoffs.returned("ses_b");
  tab.handoffs.returned("ses_a");
  tab.deliverEnding();
  await loopTurns(20);
  const openedWhileAway = [...tab.opened];
  tab.handoffs.returned("ses_b");
  await tab.reopened;

  // Assert
  expect(openedWhileAway).toEqual([]);
  expect(tab.opened).toEqual(["ses_b"]);
  await tab.close();
});
