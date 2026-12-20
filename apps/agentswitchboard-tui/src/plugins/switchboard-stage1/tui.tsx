/** @jsxImportSource @opentui/solid */
import { currentPicker } from "./picker-state.ts";
import { sanitizeTerminalText } from "../../session/terminal-text-sanitizer.ts";
import { createEffect, createRoot, createSignal, For, onCleanup, Show } from "solid-js";
import type { PluginApprovalState, PluginLinkState, PluginSessionDriving } from "../generated-plugin-contract.ts";
import { attachStage1PluginWithHandle, type PluginHostContext, type Stage1PluginHandle } from "./plugin-logic.ts";
import { formatApprovalStatusLine, formatDrivingStatusLine, formatLinkStatusLine } from "./status-line-format.ts";
import { isComposerEligible } from "./interrupt-key-layer.ts";
import { hitDepthLabel, SearchController, startFreshFirstLoad, type HitView } from "../search-plugin.ts";
import { switchboardPluginRpcContract } from "../generated-plugin-contract.ts";

/** The renderer's focus event (`@opentui/core` `CliRenderEvents.FOCUSED_RENDERABLE`). */
const FOCUSED_RENDERABLE_EVENT = "focused_renderable";

/** The composer's eligibility from the host's live signals (R46); see `isComposerEligible`. */
function composerEligible(context: PluginHostContext): boolean {
  const renderer = context.renderer;
  const route = context.ui.router.current?.();
  return isComposerEligible({
    ...(route === undefined ? {} : { routeType: route.type }),
    ...(renderer !== undefined && "currentFocusedEditor" in renderer
      ? { editorFocused: renderer.currentFocusedEditor !== null && renderer.currentFocusedEditor !== undefined }
      : {}),
    activeBindings: context.keymap.active?.() ?? [],
  });
}

/**
 * Calls `listener` at once on each focus change (a dialog opening takes focus), each change of
 * the keymap's input mode and each change of the composer's eligibility (shell mode in or out),
 * so the interrupt count restarts when any of them leaves and returns (R46).
 */
function watchInputTransitions(context: PluginHostContext, listener: () => void): () => void {
  context.renderer?.on(FOCUSED_RENDERABLE_EVENT, listener);
  const stopModeWatch = createRoot((dispose: () => void) => {
    let first = true;
    createEffect(() => {
      context.keymap.mode?.current();
      composerEligible(context);
      if (first) {
        first = false;
        return;
      }
      listener();
    });
    return dispose;
  });
  return (): void => {
    context.renderer?.off(FOCUSED_RENDERABLE_EVENT, listener);
    stopModeWatch();
  };
}

function displayLine(text: string, maxLineWidth = 4096): string {
  return sanitizeTerminalText(text, { singleLine: true, maxLineWidth });
}

function registerSessionPicker(context: PluginHostContext): () => void {
  const picker = currentPicker();
  if (!picker) return (): void => {};
  const { rows } = picker;
  const [selected, select] = createSignal(rows.findIndex((row) => row.endpoint !== undefined));
  const [visible, show] = createSignal(false);
  const move = (step: number): void => {
    for (let i = selected() + step; i >= 0 && i < rows.length; i += step) {
      if (rows[i]?.endpoint) {
        select(i);
        return;
      }
    }
  };
  const open = (): void => {
    const row = rows[selected()];
    if (row?.endpoint) context.ui.router.navigate({ type: "session", sessionID: row.id });
  };
  const navigate = (): void => context.ui.router.navigate({ type: "plugin", name: "session-picker" });
  const unregister = context.ui.router.register({
    name: "session-picker",
    render: () => {
      show(true);
      onCleanup(() => show(false));
      const start = (): number => Math.max(0, selected() - 8);
      return (
        <box flexDirection="column" padding={1} gap={1}>
          <text>Switchboard sessions</text>
          <Show when={picker.filterUnavailable}>
            <text>Workspace filter unavailable on this Gateway</text>
          </Show>
          <Show when={!rows.length}>
            <text>No sessions available</text>
          </Show>
          <box flexDirection="column">
            <For each={rows.slice(start(), start() + 15)}>
              {(row, index) => (
                <text>
                  {displayLine(
                    `${index() + start() === selected() ? ">" : " "} ${row.endpoint ?? "(endpoint unavailable)"}  ${row.title}`,
                  )}
                </text>
              )}
            </For>
          </box>
          <text>↑ ↓ Select Enter Open F6 Sessions</text>
        </box>
      );
    },
  });
  context.keymap.layer(() => ({
    mode: "global",
    enabled: visible,
    commands: [
      { bind: "up", title: "Previous session", run: () => move(-1) },
      { bind: "down", title: "Next session", run: () => move(1) },
      { bind: "return", title: "Open session", run: open },
    ],
  }));
  context.keymap.layer(() => ({
    mode: "global",
    enabled: () => !visible(),
    commands: [{ bind: "f6", title: "Switchboard sessions", run: navigate }],
  }));
  if (!picker.initialSession) navigate();
  picker.ready();
  return (): void => unregister?.();
}

export default {
  id: "switchboard.stage1",
  setup(context: PluginHostContext): () => void {
    // The plugin's one clock, made here and passed down (AGENTS.md, Time).
    const pluginClock = {
      now: (): number => performance.now(),
      sleep: (delayMs: number): Promise<void> => new Promise((resolve) => setTimeout(resolve, delayMs)),
    };
    const [linkState, setLinkState] = createSignal<PluginLinkState>({ kind: "connected" });
    const [approvalState, setApprovalState] = createSignal<PluginApprovalState>({ kind: "none" });
    const [staleSessions, setStaleSessions] = createSignal<readonly string[]>([]);
    const [revision, setRevision] = createSignal(0);
    const [selected, setSelected] = createSignal(0);
    const [searchVisible, setSearchVisible] = createSignal(false);
    const [currentSession, setCurrentSession] = createSignal("");
    const [driving, setDriving] = createSignal<PluginSessionDriving | undefined>(undefined);
    const [pressHint, setPressHint] = createSignal<string | undefined>(undefined);
    let handle: Stage1PluginHandle | undefined;

    const search = new SearchController({
      rpc: context.client.rpc(switchboardPluginRpcContract),
      sessionId: () => currentSession(),
      onChange: () => setRevision((value) => value + 1),
      showSession: (sessionID) => context.ui.router.navigate({ type: "session", sessionID }),
      startNativeLoad: (sessionId, beforeLoad) =>
        startFreshFirstLoad(
          {
            evict: context.data.session.evict,
            pendingSync: context.data.session.pending.sync,
            invalidate: context.data.session.message.invalidate,
            sync: context.data.session.message.sync,
          },
          (id) => handle?.firstLoadsSettled(id) ?? Promise.resolve(),
          sessionId,
          beforeLoad,
        ),
    });
    const hits = (): readonly HitView[] => {
      revision();
      return search.results.kind === "results" ? search.results.hits : [];
    };
    const selectedHit = (): HitView | undefined => hits()[selected()];

    context.keymap.layer(() => ({
      mode: "global",
      enabled: () => searchVisible(),
      commands: [
        // up/down, as in OpenCode's own list dialogs: a legacy terminal sends ctrl+j as a linefeed.
        {
          bind: "down",
          title: "Next hit",
          run: (): void => void setSelected((i) => Math.min(i + 1, Math.max(hits().length - 1, 0))),
        },
        { bind: "up", title: "Previous hit", run: (): void => void setSelected((i) => Math.max(i - 1, 0)) },
        {
          bind: "ctrl+e",
          title: "Show hit context",
          run: (): void => {
            const view = selectedHit();
            if (view) void search.showContext(view.hit);
          },
        },
        {
          bind: "ctrl+o",
          title: "Open in the transcript",
          run: (): void => {
            const view = selectedHit();
            if (view) void search.openInTranscript(view.hit);
          },
        },
      ],
    }));

    handle = attachStage1PluginWithHandle(context, {
      onStatus: (response): void => {
        setLinkState(response.link);
        setApprovalState(response.approval);
        setStaleSessions(response.staleSessionIds);
        setDriving(response.driving ?? undefined);
      },
      onPressHint: (message): void => void setPressHint(message),
      now: pluginClock.now,
      sleep: pluginClock.sleep,
      watchInputTransitions: (listener) => watchInputTransitions(context, listener),
      composerEligible: () => composerEligible(context),
      onStaleAdded: (sessionId): void => {
        setStaleSessions((prev: readonly string[]) => (prev.includes(sessionId) ? prev : [...prev, sessionId]));
      },
      onStaleCleared: (sessionId): void => {
        setStaleSessions((prev: readonly string[]) => prev.filter((id: string) => id !== sessionId));
      },
      watchLoadingEnd: (checkLoading, onEnded): void => {
        createRoot((dispose: () => void) => {
          createEffect(() => {
            if (!checkLoading()) {
              onEnded();
              queueMicrotask(dispose);
            }
          });
        });
      },
      loadTokenFor: (begin) => search.loadTokenFor(begin),
      onSearchOpen: (event) => search.onSearchOpenEvent(event),
      renderFooter: (input) => {
        if (input.sessionID) setCurrentSession(input.sessionID);
        const linkText = formatLinkStatusLine(linkState());
        const approvalText = formatApprovalStatusLine(approvalState());
        const stale = input.sessionID ? staleSessions().includes(input.sessionID) : false;
        const shownDriving = driving();
        const drivingText = formatDrivingStatusLine(
          shownDriving?.sessionId === input.sessionID ? shownDriving : undefined,
          pressHint(),
        );
        const pieces = [linkText];
        if (approvalText.length > 0) pieces.push(approvalText);
        if (drivingText.length > 0) pieces.push(drivingText);
        if (stale) pieces.push("[stale]");
        return <text>{displayLine(pieces.join(" | "))}</text>;
      },
      renderSearchPage: () => {
        const linkText = formatLinkStatusLine(linkState());
        const approvalText = formatApprovalStatusLine(approvalState()) || "Approvals: none";
        const staleText = staleSessions().length > 0 ? staleSessions().join(", ") : "none";
        return (
          <box flexDirection="column" padding={1} gap={1}>
            <text>Switchboard Stage 1 Status &amp; Search Shell</text>
            <text>{linkText}</text>
            <text>{approvalText}</text>
            <text>Stale tabs: {displayLine(staleText)}</text>
            <text>Session search shell (Stage 2 Router search lands in gw/DEL-07)</text>
          </box>
        );
      },
      renderSessionSearchPage: () => {
        setSearchVisible(true);
        onCleanup(() => setSearchVisible(false));
        const status = (): string => {
          revision();
          const results = search.results;
          switch (results.kind) {
            case "idle":
              return "Type to search this workspace's sessions.";
            case "searching":
              return `Searching for "${results.words}"…`;
            case "failed":
              return `Search failed: ${results.reason}`;
            case "results":
              return `${results.hits.length} hit(s) for "${results.words}"${results.truncated ? " (more matched)" : ""}`;
          }
        };
        const contextLines = (): readonly string[] => {
          revision();
          const view = search.context;
          switch (view.kind) {
            case "none":
              return [];
            case "loading":
              return ["Loading context…"];
            case "expired":
              return ["This hit is gone from the session."];
            case "failed":
              return [`Context failed: ${view.reason}`];
            case "loaded":
              return [
                ...(view.changed ? ["(the hit changed since the search)"] : []),
                ...view.rows.map((row) => `${row.isHit ? "»" : " "} ${row.role}: ${displayLine(row.text, 120)}`),
              ];
          }
        };
        const openLine = (): string => {
          revision();
          const open = search.open;
          switch (open.kind) {
            case "none":
              return "";
            case "tooDeep":
            case "declinedTooDeep":
              return open.message;
            case "opening":
              return "Opening in the transcript…";
            case "opened":
              return `Opened ${open.hitDepth} messages deep. Use Jump to message to land on it.`;
            case "notOpened":
              return `Not opened: ${open.reason}`;
          }
        };
        return (
          <box flexDirection="column" padding={1} gap={1}>
            <text>Switchboard Session Search</text>
            <input
              focused
              ref={(input: { focus: () => void; isDestroyed?: boolean }) => {
                void pluginClock.sleep(1).then(() => {
                  if (!input.isDestroyed) input.focus();
                });
              }}
              placeholder="Search sessions"
              onInput={(value: string) => {
                setSelected(0);
                void search.query(value);
              }}
            />
            <text>{displayLine(status())}</text>
            <For each={hits()}>
              {(view, index) => (
                <text>
                  {displayLine(
                    `${index() === selected() ? ">" : " "} ${index() + 1}. [${hitDepthLabel(view.hit)}] ${displayLine(view.hit.snippet, 100)} — ${view.open === "offered" ? "ctrl+o open in the transcript" : view.message}`,
                  )}
                </text>
              )}
            </For>
            <For each={contextLines()}>{(line) => <text>{displayLine(line)}</text>}</For>
            <Show when={openLine().length > 0}>
              <text>{displayLine(openLine())}</text>
            </Show>
          </box>
        );
      },
    });
    // The session on the screen is the one the footer renders for: each change of it is the
    // screen's switch, reported to the shim and on to the Gateway (M13, R10).
    const disposeFocusReport = createRoot((dispose: () => void) => {
      createEffect(() => {
        const sessionId = currentSession();
        if (sessionId) void handle?.reportScreenSession(sessionId);
      });
      return dispose;
    });
    const disposePicker = registerSessionPicker(context);
    const disposePlugin = handle.dispose;
    return (): void => {
      disposeFocusReport();
      disposePicker();
      disposePlugin();
    };
  },
};
