import { describe, expect, test } from "bun:test";
import type { PluginSessionDriving, PluginStatusResponse } from "#app/plugins/generated-plugin-contract";
import { INTERRUPT_COMMAND_ID } from "#app/plugins/switchboard-stage1/interrupt-key-layer";
import { attachStage1PluginWithHandle } from "#app/plugins/switchboard-stage1/plugin-logic";
import { formatDrivingStatusLine } from "#app/plugins/switchboard-stage1/status-line-format";

interface KeyCommand {
  readonly id?: string;
  readonly bind?: string;
  readonly run: () => false | undefined;
}

/**
 * The real plugin attached to a host that records its layers, events and RPC calls: the shim's
 * status names the running turn, and the interrupt key's command is pressed by hand (R46).
 */
function attachedPlugin(sessionStatus: "idle" | "running" = "running") {
  const listeners = new Map<string, (event: { readonly data: unknown }) => void>();
  const layers: Record<string, unknown>[] = [];
  const interrupts: { readonly sessionId: string; readonly turnId: string }[] = [];
  const hints: (string | undefined)[] = [];
  let nowMs = 0;
  const handle = attachStage1PluginWithHandle(
    {
      client: {
        rpc: () => ({
          status: () => new Promise<never>(() => {}),
          witnessAck: async () => ({ recorded: true }),
          witnessAnswer: async () => ({ accepted: true }),
          focus: async () => ({ switchNumber: 1, staleReload: false }),
          interrupt: async (input) => {
            interrupts.push(input);
            return { kind: "stopRecorded" } as const;
          },
          search: () => Promise.reject(new Error("not part of this check")),
          hitContext: () => Promise.reject(new Error("not part of this check")),
          openHit: () => Promise.reject(new Error("not part of this check")),
        }),
      },
      data: {
        on: (event, listener) => {
          listeners.set(event, listener);
          return () => listeners.delete(event);
        },
        session: {
          message: { list: () => [] },
          status: () => sessionStatus,
          pending: { list: () => [] },
        },
      },
      keymap: {
        layer: (factory) => {
          layers.push(factory());
          return () => {};
        },
      },
      ui: { slot: () => () => {}, router: { register: () => () => {}, navigate: () => {} } },
    },
    {
      onStatus: () => {},
      onStaleAdded: () => {},
      onStaleCleared: () => {},
      watchLoadingEnd: () => {},
      renderFooter: () => null,
      renderSearchPage: () => null,
      onPressHint: (message) => hints.push(message),
      now: () => nowMs,
    },
  );
  const command = layers
    .flatMap((layer) => (layer.commands ?? []) as readonly KeyCommand[])
    .find((candidate) => candidate.id === INTERRUPT_COMMAND_ID);
  if (command === undefined) throw new Error("the plugin registered no interrupt key");
  const status = (driving: PluginSessionDriving | undefined): void => {
    const response: PluginStatusResponse = {
      link: { kind: "connected" },
      approval: { kind: "none" },
      staleSessionIds: [],
      ...(driving === undefined ? {} : { driving }),
    };
    listeners.get("rpc.switchboard.stage1.statusChanged")?.({ data: response });
  };
  return {
    handle,
    command,
    interrupts,
    hints,
    status,
    advance: (ms: number): void => {
      nowMs += ms;
    },
  };
}

const runningTurn = (turnId: string, sessionId = "ses_a"): PluginSessionDriving => ({
  sessionId,
  state: { kind: "idle" },
  runningTurnId: turnId,
});

describe("our interrupt key (R46): the plugin counts the presses and names the turn", () => {
  test("two presses for the turn the shim named send one stop naming it; the first press only shows the hint", async (): Promise<void> => {
    // Arrange
    const plugin = attachedPlugin();
    await plugin.handle.reportScreenSession("ses_a");
    plugin.status(runningTurn("turn-1"));

    // Act
    const first = plugin.command.run();
    const afterFirst = plugin.interrupts.length;
    plugin.advance(1_000);
    const second = plugin.command.run();
    await Promise.resolve();

    // Assert
    expect(plugin.command.bind).toBe("escape");
    expect([first, second]).toEqual([undefined, undefined]);
    expect(afterFirst).toBe(0);
    expect(plugin.hints[0]).toBe("Press Esc again to interrupt");
    expect(plugin.interrupts).toEqual([{ sessionId: "ses_a", turnId: "turn-1" }]);
  });

  test("a new turn named between the presses sends no stop: the second press only arms", async (): Promise<void> => {
    // Arrange
    const plugin = attachedPlugin();
    await plugin.handle.reportScreenSession("ses_a");
    plugin.status(runningTurn("turn-1"));

    // Act
    plugin.command.run();
    plugin.status(runningTurn("turn-2"));
    plugin.command.run();
    await Promise.resolve();

    // Assert
    expect(plugin.interrupts).toEqual([]);
  });

  test("a switch of the screen's session between the presses sends no stop", async (): Promise<void> => {
    // Arrange
    const plugin = attachedPlugin();
    await plugin.handle.reportScreenSession("ses_a");
    plugin.status(runningTurn("turn-1"));

    // Act
    plugin.command.run();
    await plugin.handle.reportScreenSession("ses_b");
    await plugin.handle.reportScreenSession("ses_a");
    plugin.command.run();
    await Promise.resolve();

    // Assert
    expect(plugin.interrupts).toEqual([]);
  });

  test("a turn named for another session is not taken; an idle session's key is left to the TUI", async (): Promise<void> => {
    // Arrange
    const plugin = attachedPlugin();
    const idle = attachedPlugin("idle");
    await plugin.handle.reportScreenSession("ses_a");
    await idle.handle.reportScreenSession("ses_a");
    plugin.status(runningTurn("turn-1", "ses_other"));

    // Act
    plugin.command.run();
    plugin.command.run();
    const leftToTui = idle.command.run();

    // Assert
    expect(plugin.interrupts).toEqual([]);
    expect(plugin.hints.at(-1)).toBe("Running turn not known yet; no stop sent");
    expect(leftToTui).toBe(false);
  });

  test("the status line shows the session's driving and the press hint", (): void => {
    // Act
    const lines = [
      formatDrivingStatusLine({ sessionId: "s", state: { kind: "queued", count: 2 } }, undefined),
      formatDrivingStatusLine({ sessionId: "s", state: { kind: "sending", count: 1 } }, "Press Esc again to interrupt"),
      formatDrivingStatusLine({ sessionId: "s", state: { kind: "stopping", message: "Stopping… (not confirmed)" } }, undefined),
      formatDrivingStatusLine({ sessionId: "s", state: { kind: "mayHaveBeenSent", count: 1, message: "m" } }, undefined),
      formatDrivingStatusLine({ sessionId: "s", state: { kind: "idle" } }, undefined),
    ];

    // Assert
    expect(lines).toEqual([
      "Queued (2)",
      "Sending… | Press Esc again to interrupt",
      "Stopping… (not confirmed)",
      "May have been sent (1)",
      "",
    ]);
  });
});
