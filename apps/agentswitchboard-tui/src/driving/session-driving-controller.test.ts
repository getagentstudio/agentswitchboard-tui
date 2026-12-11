import { describe, expect, test } from "bun:test";
import type {
  GatewayCommandResult,
  RouterCommandRequest,
} from "#gateway/transport/gateway-client";
import { COMMAND_INLINE_MAX_BYTES } from "#app/driving/command-request-builders";
import { PromptEchoRows } from "#app/driving/prompt-echo-rows";
import {
  SessionDrivingController,
  type DrivingNotice,
  type SessionDrivingPort,
} from "#app/driving/session-driving-controller";

type Outcome = GatewayCommandResult["outcome"];

interface PortCall {
  readonly tool: "submit" | "interrupt" | "status";
  readonly sessionId: string;
  readonly commandId: string;
  readonly request?: RouterCommandRequest;
}

const UUID_V7 = /^[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;

/**
 * A scripted Gateway: each call takes the next outcome, or waits on a held answer the test
 * releases. A call bound the test passes by hand stands in for the 10 s clock.
 */
function scriptedDriving(outcomes: (Outcome | "hold" | { readonly outcome: Outcome; readonly routerReply: unknown })[]): {
  readonly controller: SessionDrivingController;
  readonly calls: PortCall[];
  readonly notices: DrivingNotice[];
  readonly echoRows: PromptEchoRows;
  passCallBound(): void;
  releaseHeld(outcome: Outcome, routerReply?: unknown): void;
} {
  const calls: PortCall[] = [];
  const notices: DrivingNotice[] = [];
  const held: ((result: GatewayCommandResult) => void)[] = [];
  const bounds: (() => void)[] = [];
  const answer = (call: PortCall): Promise<GatewayCommandResult> => {
    calls.push(call);
    const next = outcomes.shift() ?? { kind: "unreachable" };
    if (next === "hold") return new Promise((resolve) => held.push(resolve));
    if ("outcome" in next) {
      return Promise.resolve({ commandId: call.commandId, outcome: next.outcome, routerReply: next.routerReply });
    }
    return Promise.resolve({ commandId: call.commandId, outcome: next });
  };
  const port: SessionDrivingPort = {
    submit: (sessionId, request) => answer({ tool: "submit", sessionId, commandId: request.requestId, request }),
    interrupt: (sessionId, request) =>
      answer({ tool: "interrupt", sessionId, commandId: request.requestId, request }),
    status: (sessionId, commandId) => answer({ tool: "status", sessionId, commandId }),
  };
  const echoRows = new PromptEchoRows();
  let seed = 0;
  const controller = new SessionDrivingController({
    port,
    clock: {
      now: () => 1_765_000_000_000,
      callBoundPassed: () => new Promise((resolve) => bounds.push(resolve)),
    },
    randomBytes: (count) => Uint8Array.from({ length: count }, () => (seed += 37) & 0xff),
    echoRows,
    notify: (notice) => notices.push(notice),
    trace: (): void => {},
    lifetime: new AbortController().signal,
  });
  return {
    controller,
    calls,
    notices,
    echoRows,
    passCallBound: (): void => {
      for (const pass of bounds.splice(0)) pass();
    },
    releaseHeld: (outcome, routerReply): void => {
      const resolve = held.shift();
      const last = calls.at(-1);
      if (resolve === undefined || last === undefined) throw new Error("no held call");
      resolve({ commandId: last.commandId, outcome, ...(routerReply === undefined ? {} : { routerReply }) });
    },
  };
}

const settle = (): Promise<void> => new Promise((resolve) => setImmediate(resolve));

describe("SessionDrivingController (R42-R46, R50, R56, R57)", () => {
  test("Enter sends one auto prompt under a fresh UUIDv7 with the TUI row as its alias; the queue key queues", async (): Promise<void> => {
    // Arrange
    const driving = scriptedDriving([
      { kind: "onRecord", receipt: 9007199254740993n },
      { kind: "onRecord", receipt: 8n },
    ]);

    // Act
    const sent = await driving.controller.sendPrompt({ sessionId: "ses_a", rowId: "msg_row1", text: "hello", delivery: "sendNow" });
    const queued = await driving.controller.sendPrompt({ sessionId: "ses_a", rowId: "msg_row2", text: "later", delivery: "queue" });

    // Assert
    expect(sent).toMatchObject({ kind: "recorded", receipt: 9007199254740993n, showQueuedRow: true });
    expect(queued.kind).toBe("recorded");
    expect(driving.calls.map((call) => call.tool)).toEqual(["submit", "submit"]);
    const [first, second] = driving.calls;
    expect(first?.commandId).toMatch(UUID_V7);
    expect(second?.commandId).toMatch(UUID_V7);
    expect(first?.commandId).not.toBe(second?.commandId);
    expect(first?.request).toMatchObject({
      displayAlias: "msg_row1",
      action: { kind: "autoPrompt", parts: [{ kind: "text", text: "hello" }] },
    });
    expect(second?.request).toMatchObject({ action: { kind: "queuePrompt" } });
  });

  test("a refusal and a not-admitted answer each come back with the reason and the TUI row released", async (): Promise<void> => {
    // Arrange
    const driving = scriptedDriving([
      { kind: "refused", reason: "ticketRequired" },
      { kind: "notAdmitted" },
    ]);

    // Act
    const refused = await driving.controller.sendPrompt({ sessionId: "ses_a", rowId: "r1", text: "a", delivery: "sendNow" });
    const notAdmitted = await driving.controller.sendPrompt({ sessionId: "ses_a", rowId: "r2", text: "b", delivery: "sendNow" });

    // Assert
    expect(refused).toEqual({
      kind: "refused",
      reason: "Not sent: this screen holds no permission to drive the session. Your text is back in the composer.",
    });
    expect(notAdmitted.kind).toBe("refused");
    expect(driving.echoRows.waitingCount("ses_a")).toBe(0);
    expect(driving.calls).toHaveLength(2);
  });

  test("no answer within the bound is 'may have been sent'; the late answer is told, never resent (R43, R44)", async (): Promise<void> => {
    // Arrange
    const driving = scriptedDriving(["hold"]);

    // Act
    const pending = driving.controller.sendPrompt({ sessionId: "ses_a", rowId: "r1", text: "slow", delivery: "sendNow" });
    await settle();
    driving.passCallBound();
    const answer = await pending;
    driving.releaseHeld({ kind: "onRecord", receipt: 42n });
    await settle();

    // Assert
    expect(answer.kind).toBe("mayHaveBeenSent");
    expect(driving.calls.map((call) => call.tool)).toEqual(["submit"]);
    expect(driving.notices).toEqual([
      expect.objectContaining({ title: "Your earlier prompt reached the Router", variant: "success" }),
    ]);
    expect(driving.controller.commandStates()).toEqual([
      expect.objectContaining({ purpose: "prompt", state: "recorded" }),
    ]);
  });

  test("after a reconnect an unknown command is asked about by its id, once, and never sent again (R43)", async (): Promise<void> => {
    // Arrange
    const driving = scriptedDriving([
      { kind: "unknown", cause: "linkDropped" },
      { kind: "cannotTellYet" },
      { kind: "notAdmitted" },
    ]);
    const first = await driving.controller.sendPrompt({ sessionId: "ses_a", rowId: "r1", text: "cut", delivery: "sendNow" });

    // Act
    await driving.controller.recheckUnknownCommands();
    await driving.controller.recheckUnknownCommands();
    await driving.controller.recheckUnknownCommands();

    // Assert
    expect(first.kind).toBe("mayHaveBeenSent");
    expect(driving.calls.map((call) => call.tool)).toEqual(["submit", "status", "status"]);
    expect(new Set(driving.calls.map((call) => call.commandId)).size).toBe(1);
    expect(driving.notices).toEqual([expect.objectContaining({ title: "Your earlier prompt was not sent" })]);
    expect(driving.controller.commandStates()[0]?.state).toBe("notAdmitted");
  });

  test("a recheck whose status answer is a recorded refusal settles the command as refused, not sent (R43)", async (): Promise<void> => {
    // Arrange: the Gateway answers "on record"; the Router's standing beneath it is "refused".
    const driving = scriptedDriving([
      { kind: "unknown", cause: "linkDropped" },
      {
        outcome: { kind: "onRecord", receipt: 77n },
        routerReply: {
          kind: "answered",
          outcome: { kind: "onRecord", eventNumber: 77, standing: "refused", refusal: "turnEnded" },
        },
      },
    ]);
    await driving.controller.sendPrompt({ sessionId: "ses_a", rowId: "r1", text: "late", delivery: "sendNow" });

    // Act
    await driving.controller.recheckUnknownCommands();

    // Assert
    expect(driving.calls.map((call) => call.tool)).toEqual(["submit", "status"]);
    expect(driving.controller.commandStates()[0]?.state).toBe("refused");
    expect(driving.notices).toEqual([
      expect.objectContaining({
        title: "Your earlier prompt was not sent",
        message: "the Router refused it (turnEnded)",
      }),
    ]);
  });

  test("a prompt over 384 KiB is asked about first; the same text again sends it once (R50)", async (): Promise<void> => {
    // Arrange
    const driving = scriptedDriving([{ kind: "onRecord", receipt: 3n }]);
    const large = "x".repeat(COMMAND_INLINE_MAX_BYTES + 1);
    const prompt = { sessionId: "ses_a", rowId: "r1", text: large, delivery: "sendNow" } as const;

    // Act
    const asked = await driving.controller.sendPrompt(prompt);
    const callsAfterAsk = driving.calls.length;
    const otherAsked = await driving.controller.sendPrompt({ ...prompt, text: `${large}y` });
    const askedAgain = await driving.controller.sendPrompt({ ...prompt, text: `${large}y`, rowId: "r2" });
    const huge = await driving.controller.sendPrompt({ ...prompt, text: "z".repeat(5 * 1024 * 1024) });

    // Assert
    expect(asked.kind).toBe("askBeforeLargeSend");
    expect(callsAfterAsk).toBe(0);
    expect(otherAsked.kind).toBe("askBeforeLargeSend");
    expect(askedAgain.kind).toBe("recorded");
    expect(driving.calls).toHaveLength(1);
    expect(huge.kind).toBe("refused");
    expect(driving.calls).toHaveLength(1);
  });

  test("a stop names the Router's running turn, is refused before it is named, and an unanswered stop is not sent twice (R46)", async (): Promise<void> => {
    // Arrange
    const driving = scriptedDriving(["hold", { kind: "onRecord", receipt: 9n }]);

    // Act
    const beforeNamed = await driving.controller.stopRunningTurn("ses_a");
    driving.controller.noteTurn("ses_a", "busy", "turn-1");
    const pending = driving.controller.stopRunningTurn("ses_a");
    await settle();
    driving.passCallBound();
    const unknown = await pending;
    const pressedAgain = await driving.controller.stopRunningTurn("ses_a");
    driving.controller.noteTurn("ses_a", "busy", "turn-2");
    const nextTurn = await driving.controller.stopRunningTurn("ses_a");
    driving.controller.forgetRunningTurn("ses_a");
    const afterReconnect = await driving.controller.stopRunningTurn("ses_a");

    // Assert
    expect(beforeNamed).toEqual({ kind: "refused", reason: "The running turn is not known yet; no stop was sent" });
    expect(unknown).toEqual({ kind: "stopping", turnId: "turn-1", reason: "Stopping… (not confirmed)" });
    expect(pressedAgain.kind).toBe("stopping");
    expect(nextTurn).toEqual({ kind: "stopRecorded", turnId: "turn-2", receipt: 9n });
    expect(afterReconnect.kind).toBe("refused");
    expect(driving.calls.map((call) => [call.tool, call.request?.action])).toEqual([
      ["interrupt", { kind: "interruptTurn", targetTurnId: "turn-1" }],
      ["interrupt", { kind: "interruptTurn", targetTurnId: "turn-2" }],
    ]);
  });

  test("rename sends the Router's title and refuses an empty one; fork names the message it cuts at (R56, R57)", async (): Promise<void> => {
    // Arrange
    const driving = scriptedDriving([
      { kind: "onRecord", receipt: 5n },
      { kind: "onRecord", receipt: 6n },
    ]);

    // Act
    const empty = await driving.controller.rename("ses_a", "   ");
    const renamed = await driving.controller.rename("ses_a", "  New title ");
    const forked = await driving.controller.fork("ses_a", "msg_7");

    // Assert
    expect(empty.kind).toBe("refused");
    expect(renamed).toMatchObject({ kind: "recorded", receipt: 5n });
    expect(forked).toMatchObject({ kind: "recorded", receipt: 6n });
    expect(driving.calls.map((call) => call.request?.action)).toEqual([
      { kind: "renameSession", title: "New title" },
      { kind: "forkSession", cutItemId: "msg_7" },
    ]);
  });

  test("a recorded fork's answer carries the session the Router made (R57)", async (): Promise<void> => {
    // Arrange
    const driving = scriptedDriving([
      {
        outcome: { kind: "onRecord", receipt: 6n },
        routerReply: { kind: "answered", ending: { kind: "forked", eventNumber: 6, child: { sessionId: "ses_child" } } },
      },
    ]);

    // Act
    const forked = await driving.controller.fork("ses_a", undefined);

    // Assert
    expect(forked).toMatchObject({ kind: "recorded", effect: { kind: "forked", sessionId: "ses_child" } });
  });

  test("a queued prompt waits under the TUI's row id; send now names its request id and version, and it leaves only on record (R48)", async (): Promise<void> => {
    // Arrange
    const queuedReply = { kind: "answered", ending: { kind: "queued", eventNumber: 8, order: 1, version: 2 } };
    const refusedReply = { kind: "answered", ending: { kind: "refused", reason: "versionMismatch", next: "refreshAndResend" } };
    const releasedReply = { kind: "answered", ending: { kind: "queueChanged", eventNumber: 10, change: { kind: "released" } } };
    const driving = scriptedDriving([
      { outcome: { kind: "onRecord", receipt: 8n }, routerReply: queuedReply },
      { outcome: { kind: "onRecord", receipt: 9n }, routerReply: refusedReply },
      { outcome: { kind: "onRecord", receipt: 10n }, routerReply: releasedReply },
    ]);
    await driving.controller.sendPrompt({ sessionId: "ses_a", rowId: "msg_q", text: "later", delivery: "queue" });
    const queueCommandId = driving.calls[0]?.commandId;

    // Act
    const waiting = driving.controller.waitingPrompts("ses_a");
    const notHeld = await driving.controller.changeQueuedPrompt("ses_a", "msg_other", "sendNow");
    const refused = await driving.controller.changeQueuedPrompt("ses_a", "msg_q", "sendNow");
    const afterRefusal = driving.controller.waitingPrompts("ses_a").length;
    const released = await driving.controller.changeQueuedPrompt("ses_a", "msg_q", "sendNow");

    // Assert
    expect(waiting).toEqual([
      { inboxId: "msg_q", targetRequestId: queueCommandId, version: 2, text: "later", queuedAtMs: 1_765_000_000_000 },
    ]);
    expect(notHeld.kind).toBe("refused");
    expect(refused).toMatchObject({ kind: "refused", reason: expect.stringContaining("versionMismatch") });
    expect(afterRefusal).toBe(1);
    expect(released).toMatchObject({ kind: "recorded", effect: { kind: "queueReleased" } });
    expect(driving.controller.waitingPrompts("ses_a")).toEqual([]);
    expect(driving.calls.slice(1).map((call) => call.request?.action)).toEqual([
      { kind: "sendQueuedNow", targetRequestId: queueCommandId, expectedVersion: 2 },
      { kind: "sendQueuedNow", targetRequestId: queueCommandId, expectedVersion: 2 },
    ]);
  });

  test("a deleted queued prompt leaves the list and its TUI row; one whose Router row lands leaves the list too (R48)", async (): Promise<void> => {
    // Arrange
    const queued = (version: number): unknown => ({ kind: "answered", ending: { kind: "queued", eventNumber: 1, order: 1, version } });
    const deletedReply = { kind: "answered", ending: { kind: "queueChanged", eventNumber: 3, change: { kind: "deleted" } } };
    const driving = scriptedDriving([
      { outcome: { kind: "onRecord", receipt: 1n }, routerReply: queued(1) },
      { outcome: { kind: "onRecord", receipt: 2n }, routerReply: queued(1) },
      { outcome: { kind: "onRecord", receipt: 3n }, routerReply: deletedReply },
    ]);
    await driving.controller.sendPrompt({ sessionId: "ses_a", rowId: "msg_d", text: "drop me", delivery: "queue" });
    await driving.controller.sendPrompt({ sessionId: "ses_a", rowId: "msg_l", text: "land me", delivery: "queue" });

    // Act
    const deleted = await driving.controller.changeQueuedPrompt("ses_a", "msg_d", "delete");
    driving.echoRows.claim("ses_a", "land me");

    // Assert
    expect(deleted.kind).toBe("recorded");
    expect(driving.calls[2]?.request?.action).toMatchObject({ kind: "deleteQueued", expectedVersion: 1 });
    expect(driving.controller.waitingPrompts("ses_a")).toEqual([]);
    expect(driving.echoRows.waitingCount("ses_a")).toBe(0);
  });

  test("a delete whose answer was lost takes effect when the status question finds it on record, once, with nothing resent (R43, R48)", async (): Promise<void> => {
    // Arrange
    const queuedReply = { kind: "answered", ending: { kind: "queued", eventNumber: 1, order: 1, version: 1 } };
    const deletedStanding = {
      kind: "answered",
      ending: { kind: "queueChanged", eventNumber: 2, change: { kind: "deleted" } },
    };
    const driving = scriptedDriving([
      { outcome: { kind: "onRecord", receipt: 1n }, routerReply: queuedReply },
      { kind: "unreachable" },
      { outcome: { kind: "onRecord", receipt: 2n }, routerReply: deletedStanding },
    ]);
    const removed: string[] = [];
    driving.controller.onQueueEntryRemoved((sessionId, inboxId, change) => removed.push(`${sessionId}/${inboxId}/${change}`));
    await driving.controller.sendPrompt({ sessionId: "ses_a", rowId: "msg_q", text: "later", delivery: "queue" });

    // Act
    const lost = await driving.controller.changeQueuedPrompt("ses_a", "msg_q", "delete");
    const waitingWhileUnknown = driving.controller.waitingPrompts("ses_a").length;
    await driving.controller.recheckUnknownCommands();
    await driving.controller.recheckUnknownCommands();

    // Assert
    expect(lost.kind).toBe("mayHaveBeenSent");
    expect(waitingWhileUnknown).toBe(1);
    expect(driving.controller.waitingPrompts("ses_a")).toEqual([]);
    expect(driving.echoRows.waitingCount("ses_a")).toBe(0);
    expect(removed).toEqual(["ses_a/msg_q/delete"]);
    expect(driving.calls.map((call) => call.tool)).toEqual(["submit", "submit", "status"]);
  });

  test("a delete answered only after the call bound takes effect when its late answer arrives, never resent (R44, R48)", async (): Promise<void> => {
    // Arrange
    const queuedReply = { kind: "answered", ending: { kind: "queued", eventNumber: 1, order: 1, version: 1 } };
    const driving = scriptedDriving([{ outcome: { kind: "onRecord", receipt: 1n }, routerReply: queuedReply }, "hold"]);
    const removed: string[] = [];
    driving.controller.onQueueEntryRemoved((_sessionId, inboxId) => removed.push(inboxId));
    await driving.controller.sendPrompt({ sessionId: "ses_a", rowId: "msg_q", text: "later", delivery: "queue" });

    // Act
    const pending = driving.controller.changeQueuedPrompt("ses_a", "msg_q", "delete");
    await settle();
    driving.passCallBound();
    const answer = await pending;
    const waitingAtBound = driving.controller.waitingPrompts("ses_a").length;
    driving.releaseHeld(
      { kind: "onRecord", receipt: 2n },
      { kind: "answered", ending: { kind: "queueChanged", eventNumber: 2, change: { kind: "deleted" } } },
    );
    await settle();

    // Assert
    expect(answer.kind).toBe("mayHaveBeenSent");
    expect(waitingAtBound).toBe(1);
    expect(driving.controller.waitingPrompts("ses_a")).toEqual([]);
    expect(driving.echoRows.waitingCount("ses_a")).toBe(0);
    expect(removed).toEqual(["msg_q"]);
    expect(driving.calls.map((call) => call.tool)).toEqual(["submit", "submit"]);
  });

  test("a queued prompt whose Router row lands before its queue answer never joins the waiting list (R47, R48)", async (): Promise<void> => {
    // Arrange
    const driving = scriptedDriving(["hold"]);

    // Act: the row lands under its alias while the queue answer is still on its way.
    const pending = driving.controller.sendPrompt({ sessionId: "ses_a", rowId: "msg_q", text: "fast", delivery: "queue" });
    await settle();
    driving.echoRows.claimByAlias("ses_a", "msg_q");
    driving.releaseHeld(
      { kind: "onRecord", receipt: 1n },
      { kind: "answered", ending: { kind: "queued", eventNumber: 1, order: 1, version: 1 } },
    );
    const answer = await pending;

    // Assert
    expect(answer).toMatchObject({ kind: "recorded", showQueuedRow: false });
    expect(driving.echoRows.waitingCount("ses_a")).toBe(0);
    expect(driving.controller.waitingPrompts("ses_a")).toEqual([]);
  });

  test("a stop for the turn the presses were counted against is refused once another turn runs (R46)", async (): Promise<void> => {
    // Arrange
    const driving = scriptedDriving([{ kind: "onRecord", receipt: 4n }]);
    driving.controller.noteTurn("ses_a", "busy", "turn-1");
    driving.controller.noteTurn("ses_a", "busy", "turn-2");

    // Act
    const stale = await driving.controller.stopRunningTurn("ses_a", "turn-1");
    const current = await driving.controller.stopRunningTurn("ses_a", "turn-2");

    // Assert
    expect(stale).toEqual({ kind: "refused", reason: "The running turn changed between the presses; no stop was sent" });
    expect(current).toMatchObject({ kind: "stopRecorded", turnId: "turn-2" });
    expect(driving.calls.map((call) => call.request?.action)).toEqual([{ kind: "interruptTurn", targetTurnId: "turn-2" }]);
  });

  test("the status bar's driving names the running turn and shows the most pressing state, told on each change", async (): Promise<void> => {
    // Arrange
    const queuedReply = { kind: "answered", ending: { kind: "queued", eventNumber: 1, order: 1, version: 1 } };
    const driving = scriptedDriving([{ outcome: { kind: "onRecord", receipt: 1n }, routerReply: queuedReply }, "hold"]);
    const told: string[] = [];
    driving.controller.onDrivingChange((sessionId) => told.push(sessionId));

    // Act
    const idle = driving.controller.drivingState("ses_a");
    await driving.controller.sendPrompt({ sessionId: "ses_a", rowId: "msg_q", text: "later", delivery: "queue" });
    const queued = driving.controller.drivingState("ses_a");
    driving.controller.noteTurn("ses_a", "busy", "turn-1");
    const stop = driving.controller.stopRunningTurn("ses_a");
    await settle();
    driving.passCallBound();
    await stop;
    const stopping = driving.controller.drivingState("ses_a");

    // Assert
    expect(idle).toEqual({ sessionId: "ses_a", state: { kind: "idle" } });
    expect(queued).toEqual({ sessionId: "ses_a", state: { kind: "queued", count: 1 } });
    expect(stopping).toEqual({
      sessionId: "ses_a",
      state: { kind: "stopping", message: "Stopping… (not confirmed)" },
      runningTurnId: "turn-1",
    });
    expect(told.length).toBeGreaterThan(0);
    expect(new Set(told)).toEqual(new Set(["ses_a"]));
  });
});
