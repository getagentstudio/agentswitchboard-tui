/** @jsxImportSource @opentui/solid */
import { createEffect, createRoot, createSignal } from "solid-js";
import type { PluginApprovalState, PluginLinkState } from "../generated-plugin-contract.ts";
import {
  attachStage1Plugin,
  formatApprovalStatusLine,
  formatLinkStatusLine,
  type PluginHostContext,
} from "./plugin-logic.ts";

export default {
  id: "switchboard.stage1",
  setup(context: PluginHostContext): () => void {
    const [linkState, setLinkState] = createSignal<PluginLinkState>({ kind: "connected" });
    const [approvalState, setApprovalState] = createSignal<PluginApprovalState>({ kind: "none" });
    const [staleSessions, setStaleSessions] = createSignal<readonly string[]>([]);

    return attachStage1Plugin(context, {
      onStatus: (response): void => {
        setLinkState(response.link);
        setApprovalState(response.approval);
        setStaleSessions(response.staleSessionIds);
      },
      onStaleAdded: (sessionId): void => {
        setStaleSessions((prev: readonly string[]) =>
          prev.includes(sessionId) ? prev : [...prev, sessionId],
        );
      },
      onStaleCleared: (sessionId): void => {
        setStaleSessions((prev: readonly string[]) =>
          prev.filter((id: string) => id !== sessionId),
        );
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
      renderFooter: (input) => {
        const linkText = formatLinkStatusLine(linkState());
        const approvalText = formatApprovalStatusLine(approvalState());
        const stale = input.sessionID ? staleSessions().includes(input.sessionID) : false;
        const pieces = [linkText];
        if (approvalText.length > 0) pieces.push(approvalText);
        if (stale) pieces.push("[stale]");
        return <text>{pieces.join(" | ")}</text>;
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
            <text>Stale tabs: {staleText}</text>
            <text>Session search shell (Stage 2 Router search lands in gw/DEL-07)</text>
          </box>
        );
      },
    });
  },
};
