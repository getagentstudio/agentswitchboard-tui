import { commands } from "./command-titles.ts";
import assert from "node:assert/strict";

interface SessionDriver {
  send(...keys: string[]): void;
  observe(label: string, ready: (screen: string) => boolean): Promise<string>;
  log(): string;
  advance(): void;
  completed: string[];
}

export async function driveSessionActions(driver: SessionDriver): Promise<void> {
  const { send, observe, log, advance, completed } = driver;
  const visible = (label: string, text: string) =>
    observe(label, (screen) => screen.includes(text));
  const palette = async (label: string, title: string) => {
    send("C-p", "-l", title);
    await visible(label + "-palette", title);
    send("Enter");
  };
  const enqueue = async (label: string) => {
    const offset = log().length;
    send("-l", label);
    await visible(label + "-draft", label);
    send("C-x", "Enter");
    await observe(
      label,
      (screen) =>
        screen.includes("1 waiting") &&
        !screen.includes(label) &&
        log().slice(offset).includes("action=queuePrompt"),
    );
  };
  const change = async (title: string, action: string) => {
    const offset = log().length;
    await palette(action, title);
    return observe(
      action,
      (screen) =>
        !screen.includes("1 waiting") &&
        log()
          .slice(offset)
          .includes("action=" + action),
    );
  };
  // Without an idle wait, the second scripted batch is still pending. Its order is fixed
  // just after the first prompt, so publish it before any later prompt takes a higher one.
  if ((log().match(/fixture-live-batch items=/g) ?? []).length === 1) {
    advance();
    await visible("pending-text", "Post-idle live SSE update");
  }
  await enqueue("parked");
  advance();
  await visible("paused", "1 waiting · held: the Router was restarted");
  await palette("resume", commands.resume);
  await observe(
    "resumed",
    (s) => s.includes("1 waiting") && log().includes("action=resumeQueue"),
  );
  await change(commands.send, "sendQueuedNow");
  await enqueue("discard");
  await change(commands.delete, "deleteQueued");
  await enqueue("recover");
  await change(commands.pull, "pullBackQueued");
  const restored = await visible("draft-restored", "recover");
  assert.equal(restored.split("recover").length, 2, "one restored draft");
  completed.push("Queue send, delete, pull back and simulated restart resume");

  const start = log().length;
  send("Enter");
  await observe(
    "running",
    (s) => s.includes("esc interrupt") && log().slice(start).includes("action=autoPrompt"),
  );
  send("Escape");
  await visible("first-turn-armed", "Press again to interrupt");
  advance();
  await visible("turn-changed", "Turn changed");
  send("Escape");
  await visible("second-turn-armed", "Press again to interrupt");
  send("-l", "/sessions", "Enter");
  await visible("interrupt-reset", "Sessions");
  assert(!log().slice(start).includes("action=interruptTurn"), "stopped the replacement turn");
  send("Escape");
  await observe(
    "interrupt-ready",
    (s) => !s.includes("Sessions") && s.includes("esc interrupt"),
  );
  send("Escape");
  await visible("armed", "Press again to interrupt");
  send("Escape");
  await observe(
    "stopped",
    (s) => !s.includes("esc interrupt") && log().slice(start).includes("fixture-interrupted"),
  );
  assert.equal(
    log()
      .slice(start)
      .match(/action=interruptTurn/g)?.length,
    1,
  );
  assert(
    log().slice(start).includes("fixture-interrupted turn=01900000-0000-7000-8000-000000000099"),
  );
  completed.push("Turn change and focus reset, then double Escape stopped one named turn");

  await palette("rename", commands.rename);
  await visible("rename-dialog", "New session title");
  send("-l", "Daily fixture renamed", "Enter");
  await observe(
    "rename-live",
    (s) => s.includes("Daily fixture renamed") && log().includes("action=renameSession"),
  );
  send("-l", "/sessions", "Enter");
  await observe("rename-picker", (s) => s.includes("Sessions") && s.includes("Daily fixture renamed"));
  send("Escape");
  await observe("rename-closed", (s) => !s.includes("Sessions"));
  await palette("fork", commands.fork);
  const forkDialog = await observe(
    "whole-fork",
    (s) => s.includes(commands.fork) && s.includes("Create a new session") && /\bCancel\b.*\bFork\b/.test(s),
  );
  assert(!forkDialog.includes("Search"), "fork confirm dialog showed a Search input");
  assert(!forkDialog.includes("Full session"), "legacy fork select option still shown");
  send("Enter");
  await observe(
    "fork-refusal",
    (s) => s.includes("This agent can't copy a session.") && log().includes("action=forkSession"),
  );
  send("C-x", "u");
  await visible("rewind-refusal", "Rewind is unavailable.");
  assert(!log().includes("action=rewindSession"), "an unserved undo was sent");
  completed.push("Live title, fork and rewind refusal");
}
