import { describe, expect, test } from "bun:test";
import { createTestKeymap } from "../../../../vendors/opencode/packages/tui/node_modules/@opentui/keymap/src/testing/index.js";
import {
  registerEnabledFields,
  registerMetadataFields,
} from "../../../../vendors/opencode/packages/tui/node_modules/@opentui/keymap/src/addons/index.js";
import {
  InterruptKeyLayer,
  isComposerEligible,
  SHELL_MODE_EXIT_DESCRIPTION,
} from "#app/plugins/switchboard-stage1/interrupt-key-layer";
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
  const transitionListeners: (() => void)[] = [];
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
      watchInputTransitions: (listener) => {
        transitionListeners.push(listener);
        return () => {};
      },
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
    /** Focus or the input mode changed, as the TUI tells the plugin. */
    inputTransition: (): void => {
      for (const listener of transitionListeners) listener();
    },
    advance: (ms: number): void => {
      nowMs += ms;
    },
  };
}

interface OpenCodeLayerCommand {
  readonly id?: string;
  readonly bind?: string | false;
  readonly run: () => false | void;
}

/**
 * A layer as OpenCode's `createLayer` compiles it for `@opentui/keymap` (vendors/opencode
 * packages/tui/src/context/keymap.tsx:215-262): each named command is bound to the person's
 * configured keys for its id, else to its own `bind`, else to nothing.
 */
function compiledAsOpenCode(layer: Record<string, unknown>, configured: readonly string[]) {
  const commands = ((layer.commands ?? []) as readonly OpenCodeLayerCommand[]).flatMap((command) =>
    command.id === undefined ? [] : [{ ...command, id: command.id }],
  );
  const keysFor = (command: OpenCodeLayerCommand & { readonly id: string }): readonly string[] => {
    if (command.bind === false) return [];
    // The test configures only the interrupt command; any other id has no setting.
    const setting = command.id === "session.interrupt" ? configured : [];
    if (setting.length > 0) return setting;
    return typeof command.bind === "string" ? [command.bind] : [];
  };
  return {
    priority: typeof layer.priority === "number" ? layer.priority : 0,
    commands: commands.map((command) => ({ name: command.id, run: () => command.run() })),
    bindings: commands.flatMap((command) => keysFor(command).map((key) => ({ key, cmd: command.id }))),
  };
}

/**
 * The real `@opentui/keymap` with the TUI's own composer interrupt (priority 0, as the prompt
 * registers it) and our interrupt layer, both bound from the person's `session.interrupt`
 * setting; the session on the screen runs turn-1 when `running`.
 */
function keymapScreen(configured: readonly string[], running: boolean, startInShellMode = false) {
  // The addons the TUI's own keymap registers (`@opentui/keymap/opentui` createDefaultOpenTuiKeymap).
  const harness = createTestKeymap({ defaultKeys: true });
  registerEnabledFields(harness.keymap);
  registerMetadataFields(harness.keymap);
  const interrupts: { readonly sessionId: string; readonly turnId: string }[] = [];
  let tuiRuns = 0;
  // The composer holds focus. In shell mode it adds its priority-1 Escape to leave shell mode,
  // targeted at itself (OpenCode `component/prompt/index.tsx:985-1001`).
  const composer = harness.root.append(harness.host.createTarget("composer"));
  harness.host.focus(composer);
  let inShellMode = false;
  let leaveShellLayer: (() => void) | undefined;
  const enterShellMode = (): void => {
    inShellMode = true;
    leaveShellLayer = harness.keymap.registerLayer({
      priority: 1,
      target: composer,
      bindings: [
        {
          key: "escape",
          desc: SHELL_MODE_EXIT_DESCRIPTION,
          cmd: () => {
            inShellMode = false;
            leaveShellLayer?.();
          },
        },
      ],
    });
  };
  if (startInShellMode) enterShellMode();
  harness.keymap.registerLayer(
    compiledAsOpenCode(
      { commands: [{ id: "session.interrupt", run: () => void (tuiRuns += 1) }] },
      configured,
    ),
  );
  const layer = new InterruptKeyLayer(
    {
      keymap: {
        layer: (factory) => harness.keymap.registerLayer(compiledAsOpenCode(factory(), configured)),
      },
      // Read from the real keymap's reachable bindings, as the plugin reads `keymap.active()`.
      composerEligible: () =>
        isComposerEligible({
          activeBindings: harness.keymap
            .getActiveKeys({ includeMetadata: true })
            .map((key) => ({ description: typeof key.bindingAttrs?.desc === "string" ? key.bindingAttrs.desc : undefined })),
        }),
      sessionRunning: () => running,
      sendInterrupt: async (input) => {
        interrupts.push(input);
        return { kind: "stopRecorded" };
      },
    },
    {
      screenSession: () => "ses_a",
      driving: () => runningTurn("turn-1"),
      showPressHint: () => {},
    },
    { now: () => 0 },
  );
  const detach = layer.attach();
  return {
    interrupts,
    inShellMode: (): boolean => inShellMode,
    tuiInterruptRuns: (): number => tuiRuns,
    press: (key: string, ctrl: boolean): void => void harness.host.press(key, { ctrl }),
    cleanup: (): void => {
      detach();
      harness.cleanup();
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

    // Assert: the TUI's own command id, with no key of its own (the person's setting decides).
    expect(plugin.command.id).toBe("session.interrupt");
    expect(plugin.command.bind).toBeUndefined();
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

  test("focus or the input mode leaving and returning between the presses sends no stop, with no status in between", async (): Promise<void> => {
    // Arrange
    const plugin = attachedPlugin();
    await plugin.handle.reportScreenSession("ses_a");
    plugin.status(runningTurn("turn-1"));

    // Act: a dialog takes focus and gives it back between the presses; no status arrives.
    plugin.command.run();
    plugin.inputTransition();
    plugin.inputTransition();
    const returning = plugin.command.run();
    await Promise.resolve();
    const stopsAfterReturning = plugin.interrupts.length;
    const third = plugin.command.run();
    await Promise.resolve();

    // Assert: the returning press only arms; the next one, with nothing in between, stops.
    expect(returning).toBeUndefined();
    expect(stopsAfterReturning).toBe(0);
    expect(plugin.hints).toEqual(["Press Esc again to interrupt", undefined, "Press Esc again to interrupt", "Stopping…", undefined]);
    expect(third).toBeUndefined();
    expect(plugin.interrupts).toEqual([{ sessionId: "ses_a", turnId: "turn-1" }]);
  });

  test.each([
    { setting: "the default", configured: ["escape"], pressed: [["escape"], ["escape"]], stops: 1 },
    { setting: "rebound to ctrl+x, pressing Escape", configured: ["ctrl+x"], pressed: [["escape"], ["escape"]], stops: 0 },
    { setting: "rebound to ctrl+x, pressing it", configured: ["ctrl+x"], pressed: [["x", true], ["x", true]], stops: 1 },
    { setting: "disabled", configured: [], pressed: [["escape"], ["escape"]], stops: 0 },
  ] as const)(
    "through the real keymap, the person's interrupt key setting decides: $setting gives $stops stop(s), and the TUI's own interrupt never runs",
    async ({ configured, pressed, stops }): Promise<void> => {
      // Arrange
      const screen = keymapScreen(configured, true);

      // Act
      for (const [key, ctrl] of pressed) screen.press(key, ctrl === true);
      await Promise.resolve();

      // Assert
      expect(screen.interrupts).toHaveLength(stops);
      expect(screen.tuiInterruptRuns()).toBe(0);
      screen.cleanup();
    },
  );

  test("through the real keymap, Escape in shell mode leaves shell mode and sends no stop; the next Escape only arms", async (): Promise<void> => {
    // Arrange: a turn runs, the composer is focused and in shell mode.
    const screen = keymapScreen(["escape"], true, true);

    // Act
    screen.press("escape", false);
    const shellModeAfterFirst = screen.inShellMode();
    screen.press("escape", false);
    await Promise.resolve();

    // Assert
    expect(shellModeAfterFirst).toBe(false);
    expect(screen.interrupts).toEqual([]);
    expect(screen.tuiInterruptRuns()).toBe(0);
    screen.cleanup();
  });

  test("through the real keymap, a rebound interrupt key in shell mode is never counted and goes on to the TUI", async (): Promise<void> => {
    // Arrange: the person's interrupt key is ctrl+x; shell mode does not bind it.
    const screen = keymapScreen(["ctrl+x"], true, true);

    // Act
    screen.press("x", true);
    screen.press("x", true);
    await Promise.resolve();

    // Assert: zero stops; both presses reached the TUI's own interrupt (which leaves shell mode).
    expect(screen.interrupts).toEqual([]);
    expect(screen.tuiInterruptRuns()).toBe(2);
    screen.cleanup();
  });

  test("through the real keymap, a press the plugin does not count (no running session) goes on to the TUI's own interrupt", (): void => {
    // Arrange
    const screen = keymapScreen(["escape"], false);

    // Act
    screen.press("escape", false);

    // Assert
    expect(screen.interrupts).toEqual([]);
    expect(screen.tuiInterruptRuns()).toBe(1);
    screen.cleanup();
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
