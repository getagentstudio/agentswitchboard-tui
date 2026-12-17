import { describe, expect, test } from "bun:test";
import {
  DoublePressInterruptGuard,
  PRESS_AGAIN_MESSAGE,
  TURN_NOT_KNOWN_MESSAGE,
  type InterruptPressContext,
} from "#app/plugins/switchboard-stage1/interrupt-press-guard";

/** The one clock the guard reads; the test moves it by hand. */
function manualClock(): { readonly now: () => number; advance(ms: number): void } {
  let nowMs = 1_000;
  return {
    now: () => nowMs,
    advance: (ms) => {
      nowMs += ms;
    },
  };
}

const running = (fields: Partial<InterruptPressContext> = {}): InterruptPressContext => ({
  sessionId: "ses_a",
  mode: "base",
  composerEligible: true,
  sessionRunning: true,
  runningTurnId: "turn-1",
  ...fields,
});

describe("DoublePressInterruptGuard (R46): two presses against one Router-named turn send one stop", () => {
  test("the first press arms only; the second within 5 s for the same turn interrupts that turn and disarms", (): void => {
    // Arrange
    const clock = manualClock();
    const guard = new DoublePressInterruptGuard(clock);

    // Act
    const first = guard.press(running());
    clock.advance(4_999);
    const second = guard.press(running());
    const third = guard.press(running());

    // Assert
    expect(first).toEqual({ kind: "armed", message: PRESS_AGAIN_MESSAGE });
    expect(second).toEqual({ kind: "interrupt", sessionId: "ses_a", turnId: "turn-1" });
    expect(third.kind).toBe("armed");
  });

  test("a turn change between the presses restarts the count: the second press only arms for the new turn", (): void => {
    // Arrange
    const guard = new DoublePressInterruptGuard(manualClock());

    // Act
    guard.press(running({ runningTurnId: "turn-1" }));
    const afterTurnChange = guard.press(running({ runningTurnId: "turn-2" }));

    // Assert
    expect(afterTurnChange.kind).toBe("armed");
  });

  test("a turn change seen between the presses (a status update) disarms at once", (): void => {
    // Arrange
    const guard = new DoublePressInterruptGuard(manualClock());
    guard.press(running());

    // Act
    guard.observe(running({ runningTurnId: "turn-2" }));
    guard.observe(running({ runningTurnId: "turn-1" }));
    const second = guard.press(running());

    // Assert
    expect(second.kind).toBe("armed");
  });

  test("a switch of session or of input mode between the presses restarts the count", (): void => {
    // Arrange
    const guard = new DoublePressInterruptGuard(manualClock());

    // Act
    guard.press(running());
    const otherSession = guard.press(running({ sessionId: "ses_b" }));
    guard.reset();
    guard.press(running());
    guard.observe(running({ mode: "shell" }));
    const backInBase = guard.press(running());

    // Assert
    expect(otherSession.kind).toBe("armed");
    expect(backInBase.kind).toBe("armed");
  });

  test("a second press after the window only arms again", (): void => {
    // Arrange
    const clock = manualClock();
    const guard = new DoublePressInterruptGuard(clock);

    // Act
    guard.press(running());
    clock.advance(5_001);
    const late = guard.press(running());

    // Assert
    expect(late.kind).toBe("armed");
    expect(guard.armed).toBe(true);
  });

  test("a running session whose turn is not named yet is refused and never arms; no running session is left to the TUI", (): void => {
    // Arrange
    const guard = new DoublePressInterruptGuard(manualClock());

    // Act
    const unnamed = [guard.press(running({ runningTurnId: undefined })), guard.press(running({ runningTurnId: undefined }))];
    const idle = guard.press(running({ sessionRunning: false }));
    const shell = guard.press(running({ mode: "shell" }));
    guard.press(running());
    const composerShellMode = guard.press(running({ composerEligible: false }));

    // Assert
    expect(composerShellMode).toEqual({ kind: "leaveToTui" });
    expect(unnamed).toEqual([
      { kind: "refused", message: TURN_NOT_KNOWN_MESSAGE },
      { kind: "refused", message: TURN_NOT_KNOWN_MESSAGE },
    ]);
    expect(idle).toEqual({ kind: "leaveToTui" });
    expect(shell).toEqual({ kind: "leaveToTui" });
    expect(guard.armed).toBe(false);
  });
});
