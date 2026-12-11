import type { PluginInterruptResponse, PluginSessionDriving } from "../generated-plugin-contract.ts";
import {
  BASE_MODE,
  DoublePressInterruptGuard,
  type InterruptPressContext,
} from "./interrupt-press-guard.ts";

/**
 * Our interrupt command takes the TUI's own command id. The keymap binds a named command to the
 * person's configured keys for its id (OpenCode `context/keymap.tsx` createLayer), so the key is
 * exactly the person's interrupt key: rebound, it follows; set to "none", nothing is bound and
 * there is no Escape fallback (R46). The keymap runs every command of one name as a chain, highest
 * layer priority first, until one does not answer `false` (`@opentui/keymap` executeCommandChain):
 * ours runs first, and a press we do not count continues to the TUI's own interrupt.
 */
export const INTERRUPT_COMMAND_ID = "session.interrupt";

/** Takes keys ahead of the TUI's own composer layer. */
const INTERRUPT_LAYER_PRIORITY = 100;

export interface InterruptKeyHost {
  readonly keymap: {
    readonly layer: (factory: () => Record<string, unknown>) => (() => void) | void;
    readonly mode?: { readonly current: () => string };
  };
  readonly sessionRunning: (sessionId: string) => boolean;
  readonly sendInterrupt: (input: {
    readonly sessionId: string;
    readonly turnId: string;
  }) => Promise<PluginInterruptResponse>;
  /**
   * Calls `listener` at once on each focus change and input-mode change (a dialog opening takes
   * focus); answers how to stop. Absent, only status and session changes restart the count.
   */
  readonly watchInputTransitions?: (listener: () => void) => (() => void) | void;
}

export interface InterruptKeyState {
  /** The session on the screen. */
  readonly screenSession: () => string | undefined;
  /** The shim's latest driving for the screen's session. */
  readonly driving: () => PluginSessionDriving | undefined;
  /** What the plugin shows for the last press, or undefined to clear it. */
  readonly showPressHint: (message: string | undefined) => void;
}

/**
 * Our interrupt key (R46): a keymap layer above the TUI's composer whose command counts presses
 * with `DoublePressInterruptGuard` and, on the second press for the same turn, asks the shim
 * to stop that turn by name. A press the plugin takes never reaches the TUI's own interrupt; a
 * press it does not count (no running session, another input mode) continues to the TUI.
 */
export class InterruptKeyLayer {
  readonly guard: DoublePressInterruptGuard;

  constructor(
    private readonly host: InterruptKeyHost,
    private readonly state: InterruptKeyState,
    clock: { readonly now: () => number },
  ) {
    this.guard = new DoublePressInterruptGuard(clock);
  }

  /** Registers the layer and follows input transitions; answers its cleanup. */
  attach(): () => void {
    const stopWatching = this.host.watchInputTransitions?.(() => this.noteInputTransition());
    const removeLayer = this.registerLayer();
    return (): void => {
      if (typeof stopWatching === "function") stopWatching();
      if (typeof removeLayer === "function") removeLayer();
    };
  }

  private registerLayer(): (() => void) | void {
    return this.host.keymap.layer(() => ({
      priority: INTERRUPT_LAYER_PRIORITY,
      commands: [
        {
          id: INTERRUPT_COMMAND_ID,
          title: "Switchboard: interrupt the running turn (press twice)",
          group: "Switchboard",
          run: (): false | undefined => (this.press() ? undefined : false),
        },
      ],
    }));
  }

  /**
   * Focus moved or the input mode changed (R46): an armed press is forgotten at once, so a
   * press after focus or mode leaves and returns only arms, even with no status in between.
   */
  noteInputTransition(): void {
    if (!this.guard.armed) return;
    this.guard.reset();
    this.state.showPressHint(undefined);
  }

  /** The screen changed (status, session, mode): a stale first press is forgotten at once. */
  observe(): void {
    const wasArmed = this.guard.armed;
    this.guard.observe(this.pressContext());
    if (wasArmed && !this.guard.armed) this.state.showPressHint(undefined);
  }

  /** One press; answers whether the plugin took it (false leaves it to the TUI). */
  press(): boolean {
    const outcome = this.guard.press(this.pressContext());
    switch (outcome.kind) {
      case "leaveToTui":
        this.state.showPressHint(undefined);
        return false;
      case "refused":
      case "armed":
        this.state.showPressHint(outcome.message);
        return true;
      case "interrupt":
        this.state.showPressHint("Stopping…");
        void this.host
          .sendInterrupt({ sessionId: outcome.sessionId, turnId: outcome.turnId })
          .then(
            (answer) => this.state.showPressHint(interruptAnswerHint(answer)),
            (): void => this.state.showPressHint("Stopping… (not confirmed)"),
          );
        return true;
    }
  }

  private pressContext(): InterruptPressContext {
    const sessionId = this.state.screenSession();
    const driving = this.state.driving();
    const runningTurnId =
      driving !== undefined && driving.sessionId === sessionId ? (driving.runningTurnId ?? undefined) : undefined;
    return {
      sessionId,
      mode: this.host.keymap.mode?.current() ?? BASE_MODE,
      sessionRunning: sessionId !== undefined && this.host.sessionRunning(sessionId),
      runningTurnId,
    };
  }
}

function interruptAnswerHint(answer: PluginInterruptResponse): string | undefined {
  switch (answer.kind) {
    case "stopRecorded":
      return undefined;
    case "stopping":
    case "refused":
      return answer.message;
  }
}
