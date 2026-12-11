/**
 * Our plugin's count of interrupt presses (R46, M17): two presses within the window, both
 * against the same Router-named running turn of the same session, in the same input mode, send
 * one stop naming that turn. Anything that changes between the presses (the turn, the session on
 * the screen, the input mode, or the turn no longer being named) restarts the count, so a first
 * press can never stop a turn that started after it. Effect-free and clock-injected (R25).
 */

/** How long a first press waits for the second, as the TUI's own count does. */
export const DOUBLE_PRESS_WINDOW_MS = 5_000;

export const PRESS_AGAIN_MESSAGE = "Press Esc again to interrupt";
export const TURN_NOT_KNOWN_MESSAGE = "Running turn not known yet; no stop sent";

/** What the screen shows at the moment of a press. */
export interface InterruptPressContext {
  /** The session on the screen; undefined before the screen shows one. */
  readonly sessionId: string | undefined;
  /** The keymap's input mode; the count runs only in the base mode. */
  readonly mode: string;
  /** Whether the composer is focused in its normal state (not shell mode, no dialog). */
  readonly composerEligible: boolean;
  /** Whether the TUI shows the session as running. */
  readonly sessionRunning: boolean;
  /** The Router's id for the session's running turn, as the shim named it. */
  readonly runningTurnId: string | undefined;
}

export type InterruptPressOutcome =
  /** Not ours to count: left to the TUI (no running session, another mode, shell mode, a dialog). */
  | { readonly kind: "leaveToTui" }
  /** Counted and refused: a turn runs but the shim has not named it (after a reconnect). */
  | { readonly kind: "refused"; readonly message: string }
  /** The first press: armed for this turn; nothing is sent. */
  | { readonly kind: "armed"; readonly message: string }
  /** The second press for the same turn: send one stop naming it. */
  | { readonly kind: "interrupt"; readonly sessionId: string; readonly turnId: string };

export const BASE_MODE = "base";

interface ArmedPress {
  readonly sessionId: string;
  readonly turnId: string;
  readonly mode: string;
  readonly atMs: number;
}

export class DoublePressInterruptGuard {
  private armedPress: ArmedPress | undefined;

  constructor(
    private readonly clock: { readonly now: () => number },
    private readonly windowMs: number = DOUBLE_PRESS_WINDOW_MS,
  ) {}

  /** Whether a first press is waiting for its second, within the window. */
  get armed(): boolean {
    const armed = this.armedPress;
    return armed !== undefined && this.clock.now() - armed.atMs <= this.windowMs;
  }

  /**
   * Tells the guard what the screen shows now (a status change, a switch of session or mode).
   * Any change from what the armed press saw restarts the count at once.
   */
  observe(context: InterruptPressContext): void {
    const armed = this.armedPress;
    if (armed === undefined) return;
    if (
      context.sessionId !== armed.sessionId ||
      context.runningTurnId !== armed.turnId ||
      context.mode !== armed.mode ||
      !context.composerEligible ||
      !context.sessionRunning
    ) {
      this.armedPress = undefined;
    }
  }

  /** Restarts the count. */
  reset(): void {
    this.armedPress = undefined;
  }

  press(context: InterruptPressContext): InterruptPressOutcome {
    this.observe(context);
    const sessionId = context.sessionId;
    if (
      sessionId === undefined ||
      context.mode !== BASE_MODE ||
      !context.composerEligible ||
      !context.sessionRunning
    ) {
      this.armedPress = undefined;
      return { kind: "leaveToTui" };
    }
    const turnId = context.runningTurnId;
    if (turnId === undefined) {
      this.armedPress = undefined;
      return { kind: "refused", message: TURN_NOT_KNOWN_MESSAGE };
    }
    const nowMs = this.clock.now();
    const armed = this.armedPress;
    if (armed !== undefined && nowMs - armed.atMs <= this.windowMs) {
      this.armedPress = undefined;
      return { kind: "interrupt", sessionId, turnId };
    }
    this.armedPress = { sessionId, turnId, mode: context.mode, atMs: nowMs };
    return { kind: "armed", message: PRESS_AGAIN_MESSAGE };
  }
}
