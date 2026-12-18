#!/usr/bin/env bun
import assert from "node:assert/strict";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { buildSignedRelay, buildSignedUi, command } from "./launcher-artifacts.ts";
import { resolveOrBuildBinaries } from "./signed-binary-gate.ts";
import { parseReliabilityArgs, matchedAnswer } from "./reliability-journey-oracles.ts";
import {
  TerminalHarness,
  appTrace,
  completeLines,
  until,
  verifyDigest,
  type AppTrace,
  type Terminal,
  type Executable,
} from "./fixture-terminal.ts";
import { dailyRouteProbes } from "./daily-route-probes.ts";
import { assertDailyApprovalCapture } from "./daily-approval-capture.ts";
import { signedRun, withFixture, digestBinary, type DailyRun } from "./daily-fixture-run.ts";

const first = "ses_fixture";
const second = "ses_fixture_second";

class Screen {
  constructor(
    readonly harness: TerminalHarness,
    readonly pane: Terminal,
    readonly runtime: string,
  ) {}
  keys(...keys: string[]): void {
    this.harness.sendKeys(this.pane, ...keys);
  }
  visible(label: string, ...words: string[]): Promise<string> {
    return this.harness.visible(this.pane, label, ...words);
  }
  async selectSlash(name: string, description?: string): Promise<void> {
    // The command row has two rails. The composer also contains the typed token.
    const hasOption = (raw: string): boolean =>
      raw.split("\n").some((line) => {
        const [, option, after] = line.split("┃");
        return (
          after !== undefined &&
          option?.trim().split(/\s+/)[0] === "/" + name &&
          (description === undefined || option.includes(description))
        );
      });
    this.keys("/" + name);
    const menu = await until(name + " autocomplete", () => {
      const raw = this.harness.screen(this.pane);
      return hasOption(raw) ? raw : undefined;
    });
    this.harness.save(name + "-menu.txt", menu);
    this.keys("Enter");
    await until(name + " selected", () => !hasOption(this.harness.screen(this.pane)) || undefined);
  }
  trace(): AppTrace[] {
    return appTrace(this.pane);
  }
  tmux(...args: string[]): string {
    return command("tmux", ["-f", "/dev/null", "-S", join(this.runtime, "tmux.sock"), ...args]).stdout;
  }
  event(label: string, from: number, predicate: (event: AppTrace) => boolean): Promise<AppTrace> {
    return until(label, () => this.trace().slice(from).find(predicate), 15000);
  }
  async witness(id: string, from: number, receipt?: string): Promise<void> {
    await this.event(
      "confirmed projection for " + id,
      from,
      (e) =>
        e.sessionId === id &&
        matchedAnswer(e) &&
        e.positionFrozen === false &&
        (receipt === undefined ? Boolean(e.groupId) : e.confirmedPosition === receipt),
    );
  }
  async prompt(label: string, id: string, parts: string): Promise<AppTrace> {
    const from = this.trace().length;
    this.keys(label, "Enter");
    const recorded = await this.event(label, from, (e) => e.kind === "prompt-recorded" && e.sessionId === id);
    const submitted = this.trace()
      .slice(from)
      .find((e) => e.kind === "prompt-submission" && e.commandId === recorded.commandId && e.sessionId === id);
    assert(submitted, "Missing matching outbound prompt");
    assert.equal(submitted.parts, parts);
    await this.witness(id, from, String(recorded.receipt));
    return submitted;
  }
  async stable(label: string, needle: string): Promise<void> {
    // Sample after the response and both toast producers. A transient earlier notice cannot pass.
    let since: number | undefined;
    const capture = await until(label, () => {
      const raw = this.harness.screen(this.pane);
      if (!raw.includes(needle)) {
        since = undefined;
        return undefined;
      }
      const now = performance.now();
      since ??= now;
      return now - since >= 350 ? raw : undefined;
    });
    this.harness.save(label + ".txt", capture);
  }
  async refusal(label: string, action: string[] | (() => Promise<void>), message: string): Promise<void> {
    const start = this.trace().length;
    if (typeof action === "function") await action();
    else this.keys(...action);
    if (label === "export") {
      const dialog = await until(label, () => {
        const text = this.harness.screen(this.pane);
        return text.includes(message) ? "refusal" : text.includes("Export session") ? "dialog" : undefined;
      });
      if (dialog === "dialog") this.keys("Enter");
    }
    await this.stable(label, message);
    const events = this.trace().slice(start);
    assert(
      !events.some(
        (e) =>
          e.kind === "gateway-request" &&
          ["session_command_submit", "session_command_interrupt"].includes(String(e.tool)),
      ),
      label + " forwarded to gateway",
    );
    assert(!events.some((e) => e.kind === "route" && String(e.path).endsWith("/export") && e.status !== 400));
    if (label === "compact")
      assert(events.some((e) => e.kind === "route" && String(e.path).endsWith("/compact") && e.status === 409));
  }
}

async function single(screen: Screen): Promise<void> {
  await screen.visible("attached", "Fixture history before attachment");
  await screen.witness(first, 0);
  await screen.prompt("single daily proof", first, "text");
  await screen.refusal("compact", ["C-x", "c"], "Compaction is unavailable");
  await screen.refusal("undo", ["C-x", "u"], "Rewind");
  await screen.refusal("shell", ["!", "echo refused", "Enter"], "shell is refused");
  // A failed shell submission restores both the text and the mode asynchronously.
  const restored = await screen.visible("shell-restored", "echo refused", "esc exit shell mode");
  const inputRow = restored.split("\n").findLastIndex((line) => line.includes("┃  echo refused"));
  assert(inputRow >= 0, "Missing restored shell input");
  const empty = (raw: string): boolean => raw.split("\n")[inputRow]?.trim() === "┃";
  screen.keys("C-u");
  await until("shell composer cleared", () => empty(screen.harness.screen(screen.pane)) || undefined);
  screen.keys("Escape");
  const normal = await until("normal composer restored", () => {
    const raw = screen.harness.screen(screen.pane);
    return empty(raw) && raw.includes("ctrl+p commands") && !raw.includes("esc exit shell mode") ? raw : undefined;
  });
  screen.harness.save("normal-composer.txt", normal);
  screen.keys("/unadvertised probe");
  await screen.visible("unknown-input", "/unadvertised probe");
  await screen.refusal("unknown", ["Enter"], "command is not available");
  screen.keys("C-u");
  await until("unknown command cleared", () => empty(screen.harness.screen(screen.pane)) || undefined);
  screen.keys("C-p");
  screen.keys("Copy session transcript");
  await screen.visible("filtered", "Copy session transcript");
  await screen.refusal("transcript", ["Enter"], "Whole transcript");
  await until(
    "copy notice dismissed",
    () => !screen.harness.screen(screen.pane).includes("Whole transcript") || undefined,
  );
  await screen.refusal("export", () => screen.selectSlash("export", "Export session transcript"), "Whole transcript");
  screen.keys("C-x", "l");
  await screen.visible("sessions", "Sessions");
  screen.keys("C-d");
  await screen.visible("confirm-delete", "again to confirm");
  await screen.refusal("delete", ["C-d"], "Deleting a session is refused");
}

async function picker(screen: Screen, log: string): Promise<void> {
  await screen.visible("picker", "Switchboard sessions", "Daily fixture", "Second daily session");
  screen.keys("Enter");
  await screen.witness(first, 0);
  screen.keys("F6");
  await screen.visible("reopen", "Switchboard sessions");
  screen.keys("Down", "Enter");
  await screen.witness(second, 0);
  await screen.visible("second", "Daily fixture assistant reply");
  for (const id of [first, second]) {
    const directory = "/claude-local/" + id;
    for (const resource of ["agent", "model", "provider", "command", "skill"]) {
      await screen.event(
        "refresh " + resource,
        0,
        (e) => e.kind === "catalog-updated" && e.type === resource + ".updated" && e.directory === directory,
      );
    }
  }
  await screen.selectSlash("copy", "Copy last assistant message");
  await screen.stable("copy-last", "Message copied to clipboard!");
  const selection = screen.trace().length;
  screen.keys("C-x", "a");
  await screen.visible("agents", "plan", "code");
  screen.keys("plan", "Enter", "C-x", "m");
  await screen.visible("models", "claude-sonnet-4");
  screen.keys("claude-sonnet-4", "Enter");
  await screen.visible("model-selected", "claude-sonnet-4 Switchboard Gateway");
  // Selecting a model with variants auto-opens the "Select variant" dialog.
  await screen.visible("effort", "Select variant", "high");
  screen.keys("high", "Enter");
  await until(
    "variant dialog closed",
    () => !screen.harness.screen(screen.pane).includes("Select variant") || undefined,
  );
  const picked = await screen.prompt("selected settings", second, "text");
  assert.deepEqual([picked.mode, picked.model, picked.effort], ["plan", "claude-sonnet-4", "high"]);
  const changes = screen.trace().slice(selection);
  assert(
    completeLines(log).some((line) =>
      line.startsWith("fixture-command id=" + picked.commandId + " action=autoPrompt receipt="),
    ),
  );
  const beforeSubmit = changes.slice(
    0,
    changes.findIndex((e) => e.kind === "prompt-submission" && e.commandId === picked.commandId),
  );
  assert(!beforeSubmit.some((e) => e.kind === "gateway-request" && e.tool === "session_command_submit"));
  for (const suffix of ["/agent", "/model"]) {
    assert(
      changes.some(
        (e) =>
          e.kind === "route" && e.method === "POST" && e.path === "/api/session/" + second + suffix && e.status === 204,
      ),
      "missing local selection " + suffix,
    );
  }
  assert(!changes.some((e) => e.kind === "selection-event"));
  screen.keys("@code-review");
  await screen.visible("skill-choice", "@code-review");
  screen.keys("Tab");
  await screen.prompt("skill proof", second, "text,skill");
  await screen.visible("skill-sent", "[skill:code-review]");
  const slash = screen.trace().length;
  // Server commands insert the name and a trailing space. Submit only after adding the argument.
  await screen.selectSlash("review-diff");
  screen.keys("proof");
  await screen.visible("review-input", "/review-diff proof");
  screen.keys("Enter");
  const executed = await screen.event(
    "recorded slash",
    slash,
    (e) => e.kind === "slash-recorded" && e.name === "review-diff" && e.sessionId === second,
  );
  await screen.witness(second, slash, String(executed.receipt));
  assert(
    screen
      .trace()
      .slice(slash)
      .some((e) => e.kind === "route" && e.path === "/api/session/" + second + "/command" && e.status === 204),
  );
  const files = screen.trace().length;
  screen.keys("@src/mai");
  await screen.event(
    "remote file root",
    files,
    (e) =>
      e.kind === "remote-files" &&
      e.directory === "/claude-local/" + second &&
      e.remoteDirectory === "/workspace/demo" &&
      Number(e.count) > 0,
  );
  await screen.visible("file-choice", "src/main.rs");
  screen.keys("Tab");
  await screen.prompt("file proof", second, "text,fileRef");
  await screen.visible("file-sent", "[file:src/main.rs]");
  const image = join(screen.runtime, "probe.png");
  writeFileSync(
    image,
    Buffer.from(
      "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aCuQAAAAASUVORK5CYII=",
      "base64",
    ),
    { mode: 0o600 },
  );
  screen.tmux("set-buffer", image);
  screen.tmux("paste-buffer", "-p", "-t", screen.pane.pane);
  await screen.visible("png-composer", "[Image 1]");
  await screen.prompt("png proof", second, "text,inlineAttachment");
  await screen.visible("png-sent", "[attachment:probe.png]");
  const start = screen.trace().length;
  await screen.selectSlash("new", "New session");
  await until("new composer", () => !screen.harness.screen(screen.pane).includes("png proof") || undefined);
  screen.keys("first created prompt", "Enter");
  const created = await screen.event("created from second", start, (e) => e.kind === "daily-created");
  assert.equal(created.parent, second);
  const id = String(created.sessionId);
  assert.match(id, /^ses_/);
  assert(
    completeLines(log).some(
      (line) =>
        line.startsWith("gateway-dispatch tool=session_create ") && line.endsWith("operation=" + created.operationId),
    ),
  );
  const sent = await screen.event("created prompt", start, (e) => e.kind === "prompt-recorded" && e.sessionId === id);
  assert(
    completeLines(log).some(
      (line) => line === "fixture-command id=" + sent.commandId + " action=autoPrompt receipt=" + sent.receipt,
    ),
  );
  await screen.witness(id, start, String(sent.receipt));
  await screen.witness(id, start);
  const events = screen.trace().slice(start);
  assert(events.some((e) => e.kind === "catalog-updated" && e.directory === "/claude-local/" + id));
  assert(events.some((e) => e.kind === "page-served" && e.sessionId === id && e.status === 200));
  await screen.visible("created", "first created prompt");
}

async function approval(screen: Screen): Promise<void> {
  screen.tmux("resize-window", "-t", screen.pane.pane, "-x", "80", "-y", "24");
  await screen.visible("permission", "Permission required");
  screen.keys("C-f");
  await screen.visible("expanded", "minimize", "▸ Fingerprint:");
  const cells = screen.tmux("display-message", "-p", "-t", screen.pane.pane, "#{pane_width}x#{pane_height}");
  assert.equal(cells.trim(), "80x24");
  const raw = screen.harness.screen(screen.pane);
  screen.harness.save("approval-80x24.txt", raw);
  assertDailyApprovalCapture(raw);
}

async function runPane(
  run: DailyRun,
  mode: "single" | "picker" | "approval" | "none",
  app: Executable,
  relay: Executable,
): Promise<void> {
  await withFixture(
    run,
    mode,
    mode === "approval" ? "spoof" : mode === "none" ? "none" : "daily",
    async (socket, runtime, log) => {
      const harness = new TerminalHarness(app, runtime, join(run.output, mode));
      let pane: Terminal | undefined;
      try {
        if (mode === "picker") {
          const home = join(runtime, "home");
          const plugin = join(home, ".opencode/plugins/planted");
          mkdirSync(plugin, { recursive: true, mode: 0o700 });
          writeFileSync(join(plugin, "tui.tsx"), 'throw new Error("External plugin reached")', { mode: 0o600 });
          pane = harness.launchRelay(mode, relay.path, socket, home);
        } else pane = harness.launch(mode, socket);
        const screen = new Screen(harness, pane, runtime);
        await screen.event("started", 0, (e) => e.kind === "profile");
        await screen.event("client connected", 0, (e) => e.kind === "sse-connected");
        const pid = harness.verifyRunning(pane);
        if (mode === "picker") await picker(screen, log);
        else if (mode === "single") await single(screen);
        else if (mode === "approval") await approval(screen);
        else {
          await screen.visible("fallback", "Fixture history before attachment");
          await screen.witness(first, 0);
          await screen.refusal("unsupported-command", ["/review-diff test", "Enter"], "command is not available");
        }
        const trace = screen.trace();
        assert(
          !trace.some((e) => e.kind === "witness-answer" && (!matchedAnswer(e) || e.positionFrozen !== false)),
          "unconfirmed witness",
        );
        assert(!trace.some((e) => e.kind === "selection-event"));
        harness.verifyImage(pid, app);
        run.evidence[mode] = { pid, witnesses: trace.filter(matchedAnswer).length };
        if (mode === "none" || mode === "single")
          run.evidence[mode + "RouteChecks"] = await dailyRouteProbes(socket, mode === "single");
      } catch (error) {
        if (pane) harness.save("failure.txt", harness.screen(pane));
        throw error;
      } finally {
        harness.stop();
      }
    },
  );
}

await signedRun("daily-use-commands", async (run) => {
  const stage = await resolveOrBuildBinaries(parseReliabilityArgs(["--mode", "j3"]), run.work);
  const ui = await digestBinary(buildSignedUi(run.work, run.identity).path);
  const relay = await digestBinary(buildSignedRelay(run.work, run.identity).path);
  run.evidence.binaries = { single: stage.app.sha256, picker: ui.sha256, relay: relay.sha256 };
  const failed: string[] = [];
  for (const mode of ["single", "picker", "approval", "none"] as const) {
    try {
      await runPane(run, mode, mode === "picker" ? ui : stage.app, relay);
    } catch (error) {
      failed.push(mode + " " + String(error));
    }
  }
  for (const binary of [stage.app, ui, relay]) await verifyDigest(binary);
  assert.deepEqual(failed, []);
});
