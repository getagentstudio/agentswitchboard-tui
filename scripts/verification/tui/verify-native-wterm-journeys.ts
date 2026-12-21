#!/usr/bin/env bun
// Run the signed native UI through a fixture relay on one real PTY. All observations
// come from current terminal cells, the private gateway log or the tracked processes.
import assert from "node:assert/strict";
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
import { renderOriginal } from "./wterm-original-capture.ts";
import { ManagedPty } from "./wterm-pty-session.ts";
import {
  ADOPTED_TUI_GRIDS,
  gridText,
  installedWtermVersions,
  parseGridDimensions,
  snapshotGrid,
} from "./wterm-terminal-core.ts";

const usage = `Usage: bun scripts/verification/tui/verify-native-wterm-journeys.ts --out <new-absolute-dir>
       [--mode all|core|idle|grids] [--idle-seconds N] [--screenshots|--no-screenshots]
       bun scripts/verification/tui/verify-native-wterm-journeys.ts --help

Requires macOS, Developer ID Application team 974QD84WVC, Bun, @wterm 0.6.1,
Rust, mbx or cargo gc, the pinned OpenCode checkout and OPENTUI_LIB_DIR.
Uses a signed fixture gateway, fixture relay and native release UI in an isolated home.
No production services. Writes private receipt.json, gateway.log and screen evidence.

All modes check startup, the two-session F6 picker, entry into 520 messages and Ctrl+C
exit, terminal restoration, tracked PIDs, socket cleanup and binary digest stability.
  core   Resolve two permissions and a five-field question with F7 before rapid
         PageUp/PageDown trim and restoration, Ctrl+F hit #120, Ctrl+L, prompt
         submission and a scripted SIGUSR1 assistant update.
  idle   Quiet SSE survival and a fresh SIGUSR1 delivery after the wait.
  grids  Switch sessions and resize one child across ${ADOPTED_TUI_GRIDS.join(", ")}.
  all    Run all eight journeys (default).
Idle defaults to 50 seconds for all/idle and 0 for core/grids. A positive override
adds the wait to quick modes. Only waits over 45 seconds test that timeout.
All/grids capture transcript and F6 original-wterm-dom-png pairs if Chrome is found.
--screenshots requires Chrome (CHROME_BIN or system Chrome). --no-screenshots keeps text only.`;

const picker = "Sessions  F6";
const search = "Search sessions";
const prompt = "Verify native wterm prompt roundtrip";
const scripted = "Scripted live SSE update #521";
const initial = parseGridDimensions(ADOPTED_TUI_GRIDS[0]);

function saveJson(path: string, data: unknown): void {
  writeFileSync(path, JSON.stringify(data, null, 2) + "\n", { mode: 0o600, flag: "wx" });
}

function chromePath(options: JourneyOptions): string | undefined {
  if (options.screenshots === "off") return undefined;
  const chrome = [
    process.env.CHROME_BIN,
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    Bun.which("google-chrome"),
    Bun.which("chromium"),
  ].find((path: string | undefined | null): path is string => Boolean(path && existsSync(path)));
  assert(chrome || options.screenshots !== "required", "Chrome required by --screenshots");
  return chrome;
}

function terminalFlags(terminal: Bun.Terminal): readonly number[] {
  return [terminal.inputFlags, terminal.outputFlags, terminal.localFlags, terminal.controlFlags];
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
  readonly initialFlags: readonly number[];
  readonly evidence: Record<string, unknown> = {};

  constructor(
    readonly pty: ManagedPty,
    readonly context: RunContext,
  ) {
    this.childPid = pty.proc.pid;
    this.initialFlags = terminalFlags(pty.pty);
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
      binarySha256: ui.sha256,
      bytes: this.pty.rawBytes(),
      resizes: [...resizes],
      grid: snapshotGrid(core),
    });
    this.captures.push(checkpoint);
  }

  async startup(): Promise<void> {
    const pid = await until("native UI process", (): number | undefined =>
      this.context.group.trackUi(this.pty.proc),
    );
    this.evidence.uiPid = pid;
    await this.pty.corePromise;
    await this.visible("startup", picker, "> Daily fixture", "Second daily session");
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
        if (turns.length >= 2 && (key === "PageUp" ? trimmed : !trimmed && turns.at(-1) === 520)) return true;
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
    this.send("C-f");
    await this.visible("search", search);
    this.send("Tab", "-l", searchNeedle);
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
    this.send("C-f");
    await this.visible("reload", search, trimLabel);
    this.send("C-l");
    await this.observe(
      "reloaded",
      (screen: string): boolean => screen.includes(search) && !screen.includes(trimLabel),
    );
    this.send("Escape");
    const restored = await this.observe(
      "restored",
      (screen: string): boolean => !screen.includes(search) && screen.includes("#520"),
    );
    assertTailRestored(restored, 520, "Ctrl+L");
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
    const offset = this.gatewayLog().length;
    this.send("-l", prompt);
    await this.visible("composed", prompt);
    this.send("Enter");
    await this.observe(
      "submitted",
      (frame: string): boolean =>
        frame.includes(prompt) &&
        /fixture-command .*action=autoPrompt receipt=521\b/.test(this.gatewayLog().slice(offset)),
    );
    // drive_fixture records only a user message. The assistant comes from the scripted batch.
    await this.publish(scripted, "scripted");
    await this.visible("roundtrip", prompt, scripted);
    this.evidence.assistantSource = "scripted SIGUSR1 batch";
    this.evidence.preSignalAssistantAcknowledgement = "unverified by the fixture";
    this.completed.push("4 recorded prompt and scripted assistant delivery");
  }

  async approvals(): Promise<void> {
    await this.visible("requests", "F7 Review requests", "Permission required");
    this.send("F7");
    const first = await this.visible("first", "Approval 1/3", "Run the test suite", "[a] Allow once");
    assert(!first.includes("Allow always"), "unverified persistent permission offered");
    this.send("Right");
    await this.visible("second", "Approval 2/3", "Edit the agent settings");
    this.send("Right");
    await this.visible(
      "form",
      "Question 3/3",
      "How should the release go out?",
      "Release name",
      "Build number",
      "Publish now",
      "Channel",
      "Colours",
      "Tab edit #1",
    );
    this.send("Left");
    await this.visible("back-second", "Approval 2/3");
    this.send("Left");
    await this.visible("back-first", "Approval 1/3", "Run the test suite", "[a] Allow once");
    this.send("a");
    await this.visible("decided", "Approval 1/2", "Edit the agent settings", "[a] Allow once");
    this.send("a");
    await this.visible("question", "Question 1/1", "How should the release go out?", "Tab edit #1");
    this.send("Tab", "-l", "v1.0");
    await this.visible("release-name", "Tab edit #1", "v1.0");
    this.send("Enter");
    await this.visible("build-number", "Tab edit #2");
    this.send("Enter");
    await this.visible("publish-now", "Tab edit #3");
    this.send("Enter");
    await this.visible("channel", "Tab edit #4");
    // The same answer input keeps focus. The option list itself already contains "1".
    this.send("-l", "1", "Enter");
    await this.visible("colours", "Tab edit #5", "Enter send");
    this.send("Enter");
    await this.visible("resolved", "No waiting requests");
    this.send("Escape");
    const tail = await this.observe(
      "dismissed",
      (frame: string): boolean =>
        frame.includes("Wterm assistant reply #520") &&
        !frame.includes("No waiting requests") &&
        !frame.includes("Permission required") &&
        !frame.includes("F7 Review requests"),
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
    this.send("F6");
    await this.visible("active-primary", picker, "> Daily fixture", "Second daily session");
    this.send("Down");
    await this.visible("selected", picker, "> Second daily session");
    this.send("Enter");
    await this.observe(
      "switched",
      (frame: string): boolean => !frame.includes(picker) && frame.includes("Daily fixture assistant reply"),
    );
    for (const grid of ADOPTED_TUI_GRIDS) {
      const dimensions = parseGridDimensions(grid);
      const { columns, rows } = dimensions;
      const offset = this.pty.rawBytes().length;
      const resize = grid !== ADOPTED_TUI_GRIDS[0];
      if (resize) this.pty.resize(dimensions);
      const transcript = (frame: string): boolean =>
        !frame.includes(picker) && /Daily\s+fixture\s+assistant\s+reply/.test(frame);
      await this.observe(
        grid + "-transcript",
        (frame: string): boolean => (!resize || this.pty.rawBytes().length > offset) && transcript(frame),
      );
      assert.equal(this.pty.core?.getCols(), columns);
      assert.equal(this.pty.core?.getRows(), rows);
      assert.equal(this.pty.proc.pid, this.childPid);
      assert.equal(this.context.group.trackUi(this.pty.proc), this.evidence.uiPid, "UI child replaced");
      await this.capture(grid + "-transcript");
      this.send("F6");
      const dialog = await this.visible(grid + "-picker", picker, "Daily fixture", "> Second daily session");
      if (columns <= 48) assert.match(dialog, /> Second daily session.*…/, `${grid} missing truncation`);
      await this.capture(grid + "-picker");
      this.send("Escape");
      await this.observe(grid + "-closed", transcript);
    }
    assert.equal(this.pty.resizes.length, ADOPTED_TUI_GRIDS.length - 1);
    this.completed.push("7 same-child switch and six grids");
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
    const finalFlags = terminalFlags(pty.pty);
    this.evidence.exit = {
      exitCode,
      signal: pty.proc.signalCode,
      initialFlags: this.initialFlags,
      finalFlags,
      alternateScreen: pty.core?.usingAltScreen(),
      terminalClosed: pty.pty.closed,
    };
    assert.equal(exitCode, 0, "fixture-relay PTY exit");
    assert.equal(pty.proc.signalCode, null);
    assert.equal(pty.core?.usingAltScreen(), false, "alternate screen not restored");
    assert(!pty.pty.closed, "termios unavailable after PTY closure");
    assert.deepEqual(finalFlags, this.initialFlags, "terminal flags changed");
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
      assert(gateway.exitCode === null && gateway.signalCode === null, "gateway exited before ready");
      return readFileSync(log, "utf8").includes(`gateway-ready socket=${socket}`) ? true : undefined;
    });
    verifySocket(socket);
    terminal = new ManagedPty({
      argv: [relay.path, socket, ui.path, home],
      env: { HOME: home, TMPDIR: home, PATH: "/usr/bin:/bin", TERM: "xterm-256color" },
      initial,
      exitFile: join(root, "relay.exit"),
    });
    group.track(terminal.proc);
    journey = new NativeJourney(terminal, { root, sourceHead, ui, gateway, log, home, chrome, group });
    await journey.startup();
    if (coreMode) {
      await journey.approvals();
      await journey.pagination();
      await journey.searchJump();
      await journey.submitPrompt();
    }
    if (options.idleSeconds > 0) await journey.idle(options.idleSeconds, coreMode);
    if (options.mode === "all" || options.mode === "grids") await journey.grids();
    await journey.exitCleanly();
  } catch (error) {
    errors.push(String(error));
    if (terminal?.core) {
      writeFileSync(join(root, "failure.txt"), gridText(snapshotGrid(terminal.core)), { mode: 0o600 });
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
  if (command("git", ["rev-parse", "HEAD"]).stdout.trim() !== sourceHead) errors.push("HEAD changed");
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
