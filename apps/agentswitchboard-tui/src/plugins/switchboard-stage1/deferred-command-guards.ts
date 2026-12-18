import type { PluginHostContext } from "./plugin-logic.ts";

export function guardDeferredCommands(context: PluginHostContext): (() => void) | void {
  const toast = context.ui.toast;
  if (!toast) return;
  return context.keymap.layer(() => ({
    mode: "global",
    priority: 1,
    enabled: () => context.ui.router.current?.().type === "session",
    commands: ["session.copy", "session.export", "session.undo", "session.redo"].map((id) => ({
      id,
      palette: true,
      group: "Session",
      title:
        id === "session.copy"
          ? "Copy session transcript"
          : id === "session.export"
            ? "Export session transcript"
            : id === "session.undo"
              ? "Undo previous message"
              : "Redo",
      ...(id !== "session.copy" ? { slash: { name: id.slice("session.".length) } } : {}),
      run: (): void =>
        toast.show({
          variant: "warning",
          title: "Refused on this screen",
          message:
            id === "session.undo" || id === "session.redo"
              ? "Rewind is unavailable. No history was changed."
              : "Whole transcript export and copy are unavailable. Use /copy for the last reply.",
        }),
    })),
  }));
}
