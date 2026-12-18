import type { TuiInput } from "#opencode-tui";

export type LaunchConfigInfo = Awaited<ReturnType<TuiInput["config"]["get"]>>;

/**
 * The attach-only invariants every config read returns, however the screen's settings dialog
 * changes the rest. `session.permissions` is held at "prompt": the TUI's auto-accept would answer
 * a waiting approval "once" with no person behind it, so it is off and cannot be turned on in our
 * build (`R51` case 8).
 */
function lockAttachInvariants(config: LaunchConfigInfo): LaunchConfigInfo {
  return {
    ...config,
    plugins: [],
    experimental: { "client-mcp": false },
    attention: { sound: false, notifications: false },
    prompt: { editor: false },
    session: { ...config.session, permissions: "prompt", new_location: "inherit" },
  };
}

/** The in-memory TUI config for one attach-only launch. */
export function createLaunchConfig(): TuiInput["config"] {
  let current: LaunchConfigInfo = lockAttachInvariants({});
  return {
    get: async (): Promise<LaunchConfigInfo> => structuredClone(current),
    update: async (mutate): Promise<LaunchConfigInfo> => {
      const next = structuredClone(current);
      mutate(next);
      // Display toggles (verbosity, grouping, diff wrap) stay; the invariants are put back.
      current = lockAttachInvariants(next);
      return structuredClone(current);
    },
  };
}

/** The TUI's launch arguments: the session to open, and never `auto` (`R51` case 8). */
export function createLaunchArgs(sessionId: string | undefined): TuiInput["args"] {
  return sessionId === undefined ? {} : { sessionID: sessionId };
}
