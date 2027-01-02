#!/usr/bin/env bun
/* oxlint-disable no-restricted-properties -- T-0368 */
// Run the signed native UI through a fixture relay on one real PTY. All observations
// come from current terminal cells, the private gateway log or the tracked processes.
import { shownForDecision } from "./approval-dialog-rows.ts";
import { driverNow } from "./driver-clock.ts";
import assert from "node:assert/strict";
import { hasNewPromptReceipt } from "./prompt-receipt.ts";
import { chromePath, usage } from "./native-journey-options.ts";
import { driveSessionActions } from "./session-action-journeys.ts";
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  realpathSync,
  rmdirSync,
  writeFileSync,
} from "node:fs";
import { join } from "node:path";
import { startProcess, until, verifyDigest, verifySocket } from "./fixture-terminal.ts";
import { buildSignedRelay, buildSignedUi, command } from "./launcher-artifacts.ts";
import {
  assertChronologicalOrder,
  assertNoTransportErrors,
  assertQuietStream,
  assertSearchJumpAnchored,
  assertTailRestored,
  assertTrimmedWindowBar,
  buildFixtureGateway,
  buildMultipageFixture,
  ManagedProcessGroup,
  parseJourneyArgs,
  pinArtifact,
  postIdleScripted,
  searchNeedle,
  trimLabel,
  type JourneyOptions,
  type SignedArtifact,
} from "./native-tui-harness.ts";
import { findDeveloperIdHash } from "./stage1-signing.ts";
import { encodeTerminalKeys } from "./wterm-key-encoder.ts";
import { terminalTap } from "./terminal-tap.ts";
import { renderOriginal } from "./wterm-original-capture.ts";
import { ManagedPty } from "./wterm-pty-session.ts";
import {
  ADOPTED_TUI_GRIDS,
  gridText,
  installedWtermVersions,
  parseGridDimensions,
  selectedPickerRow,
  snapshotGrid,
  type PickerSelection,
} from "./wterm-terminal-core.ts";

const picker = "Sessions";
const search = "Search sessions";
const prompt = "Verify native wterm prompt roundtrip";
const scripted = "Scripted live SSE update #521";
const initial = parseGridDimensions(ADOPTED_TUI_GRIDS[0]);

function saveJson(path: string, data: unknown): void {
  writeFileSync(path, JSON.stringify(data, null, 2) + "\n", { mode: 0o600, flag: "wx" });
}

interface RunContext {
  readonly root: string;
  readonly sourceHead: string;
  readonly ui: SignedArtifact;
  readonly gateway: Bun.Subprocess;
  readonly log: string;
  readonly home: string;
  readonly chrome?: string;
  readonly group: ManagedProcessGroup;
}

class NativeJourney {
  readonly completed: string[] = [];
  readonly captures: string[] = [];
  readonly childPid: number;
  readonly evidence: Record<string, unknown> = {};

  constructor(
    readonly pty: ManagedPty,
    readonly context: RunContext,
  ) {
    this.childPid = pty.proc.pid;
  }

  private tap(label: string): void {
    this.send("-l", terminalTap(this.currentScreen(label), label));
  }

  private send(...keys: string[]): void {
    this.pty.pty.write(encodeTerminalKeys(keys, { cursorKeysApp: this.pty.core?.cursorKeysApp() }));
  }

  private currentScreen(label: string): string {
    const { core, proc } = this.pty;
    assert(core && proc.exitCode === null && proc.signalCode === null, `${label} PTY exited`);
    assert(
      this.context.gateway.exitCode === null && this.context.gateway.signalCode === null,
      "gateway exited",
    );
    const frame = gridText(snapshotGrid(core));
    assertNoTransportErrors(frame, label);
    return frame;
  }

  private async observe(label: string, ready: (frame: string) => boolean): Promise<string> {
    const frame = await until(
      label,
      (): string | undefined => {
        const screen = this.currentScreen(label);
        return ready(screen) ? screen : undefined;
      },
      15000,
    );
    writeFileSync(join(this.context.root, label + ".txt"), frame, { mode: 0o600 });
    return frame;
  }

  private async settle(label: string): Promise<string> {
    let sample: { bytes: number; screen: string; since: number } | undefined;
    const frame = await until(
      `${label} stable frame`,
      (): string | undefined => {
        const bytes = this.pty.rawBytes().length;
        const screen = this.currentScreen(label);
        const now = performance.now();
        if (!sample || bytes !== sample.bytes || screen !== sample.screen) {
          sample = { bytes, screen, since: now };
          return undefined;
        }
        return now - sample.since >= 80 ? screen : undefined;
      },
      5000,
    );
    writeFileSync(join(this.context.root, label + ".txt"), frame, { mode: 0o600 });
    return frame;
  }

  private visible(label: string, ...texts: string[]): Promise<string> {
    return this.observe(label, (frame: string): boolean =>
      texts.every((text: string): boolean => frame.includes(text)),
    );
  }

  private gatewayLog(): string {
    return readFileSync(this.context.log, "utf8");
  }

  private async capture(checkpoint: string): Promise<void> {
    const { root, chrome, sourceHead, ui } = this.context;
    if (!chrome) return;
    await this.settle(checkpoint);
    const { core, current, resizes } = this.pty;
    assert(core);
    await renderOriginal({
      ...current,
      initialColumns: initial.columns,
      initialRows: initial.rows,
      chrome,
      output: join(root, "captures"),
      checkpoint,
      sourceHead,
      binarySha512: ui.sha512,
      bytes: this.pty.rawBytes(),
      resizes: [...resizes],
      grid: snapshotGrid(core),
    });
    this.captures.push(checkpoint);
  }

  private selectedRow(): PickerSelection | undefined {
    const { core } = this.pty;
    return core ? selectedPickerRow(snapshotGrid(core)) : undefined;
  }

  async startup(): Promise<void> {
    const pid = await until("native UI process", () => this.context.group.trackUi(this.pty.proc));
    this.evidence.uiPid = pid;
    await this.pty.corePromise;
    await this.observe("startup", (s) =>
      s.includes(picker) && s.includes("Daily fixture") && s.includes("Second daily session") &&
      Boolean(this.selectedRow()?.title.startsWith("Daily fixture")),
    );
    assert(this.pty.core?.usingAltScreen(), "expected alternate screen");
    assert(!existsSync(join(this.context.home, ".cache/agentswitchboard-tui")), "profile created");
    this.completed.push("1 picker");
    this.send("Enter");
    const tail = await this.visible("primary", "Wterm user prompt #519", "Wterm assistant reply #520");
    assertTailRestored(tail, 520, "primary");
  }

  async pagination(): Promise<void> {
    const scroll = async (key: "PageUp" | "PageDown"): Promise<string> => {
      let bursts = 0;
      await this.observe(key, (screen: string): boolean => {
        const trimmed = screen.includes(trimLabel);
        const turns = Array.from(screen.matchAll(/#(\d+)/g), (match: RegExpExecArray): number =>
          Number(match[1]),
        );
        if (turns.length >= 2 && (key === "PageUp" ? trimmed : !trimmed && turns.at(-1) === 520))
          return true;
        this.send(key, key, key);
        bursts++;
        return false;
      });
      const frame = await this.settle(key);
      this.evidence[key] = { bursts, turns: assertChronologicalOrder(frame, key) };
      return frame;
    };
    assertTrimmedWindowBar(await scroll("PageUp"), "trim");
    assertTailRestored(await scroll("PageDown"), 520, "down");
    this.completed.push("2 rapid paging and trim recovery");
  }

  async searchJump(): Promise<void> {
    this.send("-l", "/search", "Enter");
    await this.visible("search", search);
    this.send("-l", searchNeedle);
    await this.visible("query", search, searchNeedle);
    this.send("Enter");
    await this.visible("result", search, "Historical checkpoint #120");
    this.send("Enter");
    const frame = await this.observe(
      "jump",
      (screen: string): boolean =>
        !screen.includes(search) && screen.includes(searchNeedle) && screen.includes("#120"),
    );
    assertSearchJumpAnchored(frame, searchNeedle, 120, "jump");
    await this.visible("reload", trimLabel);
    this.tap(trimLabel);
    await this.observe(
      "reloaded",
      (screen: string): boolean => !screen.includes(search) && !screen.includes(trimLabel),
    );
    const restored = await this.observe(
      "restored",
      (screen: string): boolean => !screen.includes(search) && screen.includes("#520"),
    );
    assertTailRestored(restored, 520, trimLabel);
    this.completed.push("3 search jump and reload");
  }

  private async publish(expected: string, label: string): Promise<void> {
    const offset = this.gatewayLog().length;
    assert(!this.currentScreen(label).includes(expected), "stale live event");
    this.context.gateway.kill("SIGUSR1");
    await this.observe(
      label,
      (frame: string): boolean =>
        frame.includes(expected) && this.gatewayLog().slice(offset).includes("fixture-published "),
    );
  }

  async submitPrompt(): Promise<void> {
    this.send("-l", prompt);
    await this.visible("composed", prompt);
    const offset = this.gatewayLog().length;
    this.send("Enter");
    await this.observe(
      "submitted",
      (frame: string): boolean =>
        frame.includes(prompt) &&
        hasNewPromptReceipt(this.gatewayLog(), offset),
    );
    // drive_fixture records only a user message. The assistant comes from the scripted batch.
    await this.publish(scripted, "scripted");
    await this.visible("roundtrip", prompt, scripted);
    this.evidence.assistantSource = "scripted SIGUSR1 batch";
    this.evidence.preSignalAssistantAcknowledgement = "unverified by the fixture";
    this.completed.push("4 recorded prompt and scripted assistant delivery");
  }

  async approvals(): Promise<void> {
    const waiting = await this.observe(
      "requests",
      (s) => s.includes("How should the release go out?") || s.includes("Claude asks:"),
    );
    assert(!waiting.includes("Permission required"), "a second prompt shows the approval");
    this.send("C-p", "-l", "Approvals");
    await this.visible("approvals-palette", "Approvals");
    this.send("Enter");
    const first = await this.visible(
      "first",
      "Approval 1/3",
      "Run the test suite",
      "Allow once",
    );
    assert(!first.includes("Allow always"), "unverified persistent permission offered");
    this.tap("Next");
    await this.visible("second", "Approval 2/3", "Edit the agent settings");
    this.tap("Next");
    await this.visible(
      "form",
      "Question 1 of 5",
      "How should the release go out?",
      "Release name",
      "Tab next",
    );
    this.tap("Next");
    await this.visible("back-first", "Approval 1/3", "Run the test suite", "Allow once");
    await this.observe("read-first", shownForDecision("Approval 1/3", driverNow));
    this.tap("Allow once");
    this.send("Enter");
    await this.visible("decided", "Approval 1/2", "Edit the agent settings", "Allow once");
    await this.observe("read-second", shownForDecision("Approval 1/2", driverNow));
    this.tap("Allow once");
    this.send("Enter");
    await this.visible("question", "Question 1 of 5", "How should the release go out?", "Release name");
    await this.observe("read-form", shownForDecision("Question 1 of 5", driverNow));
    this.send("-l", "v1.0");
    await this.visible("release-name", "Question 1 of 5", "v1.0");
    this.send("Enter");
    await this.visible("build-number", "Question 2 of 5", "Build number");
    this.send("Enter");
    await this.visible("publish-now", "Question 3 of 5", "Publish now");
    this.send("Enter");
    await this.visible("channel", "Question 4 of 5", "Channel");
    this.send("Right", "Enter");
    await this.visible("colours", "Question 5 of 5", "Colours", "Enter confirm");
    this.send("Enter");
    await this.visible("review", "Review answers", "v1.0", "Enter send");
    this.send("Enter");
    await this.observe("resolved", (frame) => !frame.includes("Review answers") && !frame.includes("No waiting requests"));
    const tail = await this.observe(
      "dismissed",
      (frame: string): boolean =>
        frame.includes("Wterm assistant reply #520") &&
        !frame.includes("No waiting requests") &&
        !frame.includes("Permission required") &&
        !frame.includes("Claude asks:") &&
        !frame.includes("How should the release go out?"),
    );
    assertTailRestored(tail, 520, "after approvals");
    this.completed.push("5 resolved both permissions and question form");
  }

  async idle(seconds: number, afterPrompt: boolean): Promise<void> {
    const before = this.gatewayLog();
    const start = performance.now();
    await until(
      "quiet SSE interval",
      (): true | undefined => {
        this.currentScreen("idle");
        return performance.now() - start >= seconds * 1000 ? true : undefined;
      },
      seconds * 1000 + 5000,
    );
    const elapsedMs = performance.now() - start;
    assertQuietStream(before, this.gatewayLog());
    await this.publish(afterPrompt ? postIdleScripted() : scripted, "after-idle");
    assertQuietStream(before, this.gatewayLog());
    this.evidence.idle = { elapsedMs, exceeds45Seconds: elapsedMs > 45_000 };
    this.completed.push("6 idle and fresh live delivery");
  }

  async grids(): Promise<void> {
    this.send("-l", "/sessions", "Enter");
    await this.observe("active-primary", (s) =>
      s.includes(picker) && s.includes("Daily fixture") && s.includes("Second daily session") &&
      Boolean(this.selectedRow()?.title.startsWith("Daily fixture")),
    );
    this.send("Down");
    await this.observe("selected", () => Boolean(this.selectedRow()?.title.startsWith("Second daily session")));
    this.send("Enter");
    await this.observe("switched", (f) => !f.includes(picker) && f.includes("Daily fixture assistant reply"));
    for (const grid of ADOPTED_TUI_GRIDS) {
      const dimensions = parseGridDimensions(grid);
      const { columns, rows } = dimensions;
      const offset = this.pty.rawBytes().length;
      const resize = grid !== ADOPTED_TUI_GRIDS[0];
      if (resize) this.pty.resize(dimensions);
      const transcript = (frame: string): boolean =>
        !frame.includes(picker) && /Daily\s+fixture\s+assistant\s+reply/.test(frame);
      await this.observe(grid + "-transcript", (f) => (!resize || this.pty.rawBytes().length > offset) && transcript(f));
      assert.equal(this.pty.core?.getCols(), columns);
      assert.equal(this.pty.core?.getRows(), rows);
      assert.equal(this.pty.proc.pid, this.childPid);
      assert.equal(this.context.group.trackUi(this.pty.proc), this.evidence.uiPid, "UI child replaced");
      await this.capture(grid + "-transcript");
      this.send("-l", "/sessions", "Enter");
      await this.observe(grid + "-picker", (s) =>
        s.includes(picker) && s.includes("Daily fixture") && Boolean(this.selectedRow()?.title.startsWith("Second daily")),
      );
      const selectedTitle = this.selectedRow()?.title ?? "";
      assert(selectedTitle.length > 0 && selectedTitle.length <= columns, `${grid} selected row overflows width`);
      await this.capture(grid + "-picker");
      this.send("Escape");
      await this.observe(grid + "-closed", transcript);
    }
    assert.equal(this.pty.resizes.length, ADOPTED_TUI_GRIDS.length - 1);
    this.completed.push("7 same-child switch and six grids");
  }

  async sessionActions(): Promise<void> {
    await driveSessionActions({
      send: (...keys) => this.send(...keys),
      observe: (label, ready) => this.observe(label, ready),
      log: () => this.gatewayLog(),
      advance: () => this.context.gateway.kill("SIGUSR1"),
      completed: this.completed,
    });
  }

  async exitCleanly(): Promise<void> {
    const { pty, context } = this;
    if (context.chrome && this.captures.length === 0) await this.capture("primary-transcript");
    this.send("C-c");
    const started = performance.now();
    let repeated = false;
    await until("Ctrl+C exit", (): true | undefined => {
      if (pty.proc.exitCode !== null || pty.proc.signalCode !== null) return true;
      if (!repeated && performance.now() - started > 500) {
        repeated = true;
        this.send("C-c");
      }
      return undefined;
    });
    const exitCode = await pty.exitReceipt;
    const finalFlags = pty.terminalFlags();
    this.evidence.exit = {
      exitCode,
      signal: pty.proc.signalCode,
      initialFlags: pty.initialFlags,
      finalFlags,
      alternateScreen: pty.core?.usingAltScreen(),
      terminalClosed: pty.pty.closed,
    };
    assert.equal(exitCode, 0, "fixture-relay PTY exit");
    assert.equal(pty.proc.signalCode, null);
    assert.equal(pty.core?.usingAltScreen(), false, "alternate screen not restored");
    assert(!pty.pty.closed, "termios unavailable after PTY closure");
    assert.deepEqual(finalFlags, pty.initialFlags, "terminal flags changed");
    assert(!existsSync(join(context.home, ".cache/agentswitchboard-tui")), "profile created");
  }
}

async function drive(options: JourneyOptions, root: string, sourceHead: string): Promise<void> {
  const chrome = chromePath(options);
  const versions = installedWtermVersions();
  const identity = findDeveloperIdHash();
  assert(identity, "Developer ID Application 974QD84WVC required");
  const ui = pinArtifact(buildSignedUi(root, identity));
  const relay = pinArtifact(buildSignedRelay(root, identity));
  const gatewayBinary = buildFixtureGateway(root, identity);
  const binaries = [ui, relay, gatewayBinary];
  for (const binary of binaries) await verifyDigest(binary);
  const home = join(root, "home");
  mkdirSync(home, { mode: 0o700 });
  const fixture = join(root, "520-msg.json");
  saveJson(fixture, buildMultipageFixture());
  const log = join(root, "gateway.log");
  // The checkout plus evidence path can exceed Darwin's Unix socket path limit.
  const socketDirectory = mkdtempSync("/tmp/wterm-");
  const socket = join(socketDirectory, "gateway.sock");
  const group = new ManagedProcessGroup(socket);
  const errors: string[] = [];
  let journey: NativeJourney | undefined;
  let terminal: ManagedPty | undefined;
  const coreMode = options.mode === "all" || options.mode === "core";
  try {
    const gateway = group.track(
      startProcess(
        gatewayBinary,
        [
          "--fixture-socket",
          socket,
          "--fixture-file",
          fixture,
          "--endpoint-scope",
          "--daily-use-fixture",
          ...(coreMode ? ["--approvals-fixture"] : []),
        ],
        log,
      ),
    );
    await until("fixture gateway ready", (): true | undefined => {
      assert(
        gateway.exitCode === null && gateway.signalCode === null,
        "gateway exited before ready",
      );
      return readFileSync(log, "utf8").includes(`gateway-ready socket=${socket}`)
        ? true
        : undefined;
    });
    verifySocket(socket);
    terminal = new ManagedPty({
      argv: [relay.path, socket, ui.path, home],
      env: { HOME: home, TMPDIR: home, PATH: "/usr/bin:/bin", TERM: "xterm-256color" },
      initial,
      exitFile: join(root, "relay.exit"),
    });
    group.track(terminal.proc);
    journey = new NativeJourney(terminal, {
      root,
      sourceHead,
      ui,
      gateway,
      log,
      home,
      chrome,
      group,
    });
    await journey.startup();
    if (coreMode) {
      await journey.approvals();
      await journey.pagination();
      await journey.searchJump();
      await journey.submitPrompt();
    }
    if (options.idleSeconds > 0) await journey.idle(options.idleSeconds, coreMode);
    if (coreMode) await journey.sessionActions();
    if (options.mode === "all" || options.mode === "grids") await journey.grids();
    await journey.exitCleanly();
  } catch (error) {
    errors.push(String(error));
    if (terminal?.core) {
      writeFileSync(join(root, "failure.txt"), gridText(snapshotGrid(terminal.core)), {
        mode: 0o600,
      });
      writeFileSync(join(root, "failure.ansi"), terminal.rawBytes(), { mode: 0o600 });
    }
  } finally {
    try {
      await group.teardownAll();
      rmdirSync(socketDirectory);
    } catch (error) {
      errors.push(String(error));
    } finally {
      terminal?.stop();
    }
  }
  for (const binary of binaries) {
    try {
      await verifyDigest(binary);
    } catch (error) {
      errors.push(`${binary.path} ${String(error)}`);
    }
  }
  const survivors = group.survivingPids();
  if (survivors.length || existsSync(socket)) errors.push("process or socket survived teardown");
  if (existsSync(join(home, ".cache/agentswitchboard-tui"))) errors.push("profile created");
  if (command("git", ["rev-parse", "HEAD"]).stdout.trim() !== sourceHead)
    errors.push("HEAD changed");
  if (!errors.length) journey?.completed.push("8 clean exit, teardown and binary stability");
  const verdict = errors.length ? "FAIL" : "PASS";
  saveJson(join(root, "receipt.json"), {
    verdict,
    errors,
    sourceHead,
    options,
    versions,
    binaries,
    completed: journey?.completed,
    evidence: journey?.evidence,
    captures: journey?.captures,
    pids: group.trackedPids(),
    survivingPids: survivors.length,
    survivors,
    socketRemoved: !existsSync(socket),
    resizes: terminal?.resizes,
  });
  if (errors.length) throw new Error(errors.join("\n"));
  console.log("PASS native wterm journeys", root);
}

if (import.meta.main) {
  const options = parseJourneyArgs(process.argv.slice(2));
  if (options.kind === "help") console.log(usage);
  else {
    mkdirSync(options.out, { mode: 0o700 });
    const root = realpathSync(options.out);
    const sourceHead = command("git", ["rev-parse", "HEAD"]).stdout.trim();
    try {
      await drive(options, root, sourceHead);
    } catch (error) {
      const receipt = join(root, "receipt.json");
      if (!existsSync(receipt))
        saveJson(receipt, { verdict: "FAIL", sourceHead, options, error: String(error) });
      throw error;
    }
  }
}
