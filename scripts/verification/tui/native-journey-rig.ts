/* oxlint-disable no-restricted-properties -- T-0368 */
// One private fixture gateway with one or more signed native UI processes in front of it.
// Each scenario owns its gateway, socket, home and evidence directory, so scenarios can run
// side by side. Observations come from terminal cells, the gateway log or gateway_stats.
import assert from "node:assert/strict";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { startProcess, until, verifySocket } from "./fixture-terminal.ts";
import { gatewayCounters, type GatewayCounters } from "./gateway-tool-client.ts";
import { ManagedProcessGroup, type SignedArtifact } from "./native-tui-harness.ts";
import { noticeText } from "./interface-words.ts";
import { flatten } from "./slice3-command-driver.ts";
import { encodeBracketedPaste, encodeTerminalKeys } from "./wterm-key-encoder.ts";
import { terminalTap } from "./terminal-tap.ts";
import { renderOriginal } from "./wterm-original-capture.ts";
import { ManagedPty } from "./wterm-pty-session.ts";
import {
  gridText,
  parseGridDimensions,
  selectedPickerRow,
  snapshotGrid,
  type AdoptedTuiGrid,
  type PickerSelection,
  type TerminalGrid,
} from "./wterm-terminal-core.ts";

// A UI that copies text must not replace the clipboard of whoever runs this.
const denyPasteboard =
  '(version 1)(allow default)(deny mach-lookup (global-name "com.apple.pasteboard.1"))';

export const pickerTitle = "Sessions";

export interface RigArtifacts {
  readonly ui: SignedArtifact;
  readonly relay: SignedArtifact;
  readonly gateway: SignedArtifact;
}

export interface RigContext {
  readonly root: string;
  readonly sourceHead: string;
  readonly artifacts: RigArtifacts;
  readonly chrome?: string;
}

export interface PendingCapture {
  readonly checkpoint: string;
  readonly bytes: Uint8Array;
  readonly grid: TerminalGrid;
}

/** Keeps the bytes and cells now, so Chrome can render them after the last action. */
export async function takeCapture(screen: NativeScreen, checkpoint: string, live = false): Promise<PendingCapture> {
  if (!live) await screen.settle(checkpoint);
  const { core } = screen.pty;
  assert(core, "no terminal core");
  return { checkpoint, bytes: screen.pty.rawBytes(), grid: snapshotGrid(core) };
}

export interface CaptureOwner {
  readonly root: string;
  readonly sourceHead: string;
  readonly chrome: string;
  readonly ui: SignedArtifact;
}

/** One PNG for each capture, named by commit, checkpoint and grid. */
export async function renderPending(
  { root, sourceHead, chrome, ui }: CaptureOwner,
  pending: readonly PendingCapture[],
): Promise<readonly string[]> {
  const output = join(root, "captures");
  const names: string[] = [];
  for (const { checkpoint, bytes, grid } of pending) {
    const { columns, rows } = grid;
    const cell = `${sourceHead.slice(0, 12)}-${checkpoint}-${columns}x${rows}`;
    const shared = { chrome, output, checkpoint: cell, sourceHead, binarySha512: ui.sha512 };
    await renderOriginal({ ...shared, columns, rows, bytes, grid });
    names.push(cell + ".png");
  }
  return names;
}

/** One relay and its UI child on one PTY. */
export class NativeScreen {
  uiPid = 0;
  private readonly group: ManagedProcessGroup;
  private frames = 0;

  constructor(
    readonly pty: ManagedPty,
    private readonly evidence: string,
    private readonly alive: () => void,
  ) {
    // The gateway owns the socket. This group only ends the relay and its UI.
    this.group = new ManagedProcessGroup(join(evidence, "no-socket"));
    this.group.track(pty.proc);
  }

  async started(): Promise<void> {
    this.uiPid = await until("native UI process", () => this.group.trackUi(this.pty.proc));
    await this.pty.corePromise;
  }

  tap(label: string): void {
    this.send("-l", terminalTap(this.raw(), label));
  }

  send(...keys: string[]): void {
    this.pty.pty.write(encodeTerminalKeys(keys, { cursorKeysApp: this.pty.core?.cursorKeysApp() }));
  }

  /** Separate writes, so the UI sees typing rather than one paste-sized burst. */
  async type(text: string): Promise<void> {
    for (const character of text) {
      this.send("-l", character);
      await Bun.sleep(8);
    }
  }

  paste(text: string): void {
    this.pty.pty.write(encodeBracketedPaste(text, this.pty.core?.bracketedPaste() ?? true));
  }

  raw(): string {
    const { core, proc } = this.pty;
    assert(core && proc.exitCode === null && proc.signalCode === null, "native UI exited");
    this.alive();
    return gridText(snapshotGrid(core));
  }

  selectedRow(): PickerSelection | undefined {
    const { core, proc } = this.pty;
    assert(core && proc.exitCode === null && proc.signalCode === null, "native UI exited");
    this.alive();
    return selectedPickerRow(snapshotGrid(core));
  }

  /** The frame as one line, so text that wraps at a narrow grid still matches. */
  flat(): string {
    return flatten(this.raw());
  }

  async observe(
    label: string,
    ready: (flat: string, raw: string) => boolean,
    milliseconds: number = 12_000,
  ): Promise<string> {
    let last = "";
    try {
      const raw = await until(
        label,
        (): string | undefined => {
          last = this.raw();
          return ready(flatten(last), last) ? last : undefined;
        },
        milliseconds,
      );
      this.keep(label, raw);
      return raw;
    } catch (error) {
      this.keep(label + "-failed", last);
      throw error;
    }
  }

  visible(label: string, ...texts: string[]): Promise<string> {
    return this.observe(label, (flat, raw) => {
      const notices = noticeText(raw.split("\n"));
      return texts.every((text) => flat.includes(text) || notices.some((notice) => notice.includes(text)));
    });
  }

  gone(label: string, ...texts: string[]): Promise<string> {
    return this.observe(label, (flat, raw) => {
      const notices = noticeText(raw.split("\n"));
      return texts.every((text) => !flat.includes(text) && notices.every((notice) => !notice.includes(text)));
    });
  }

  /** The frame once no output has arrived for `quietMs`. */
  async settle(label: string, quietMs: number = 400): Promise<string> {
    let bytes = -1;
    let since = performance.now();
    return this.observe(label, () => {
      const size = this.pty.rawBytes().length;
      if (size !== bytes) {
        bytes = size;
        since = performance.now();
      }
      return performance.now() - since >= quietMs;
    });
  }

  private keep(label: string, frame: string): void {
    const order = String(++this.frames).padStart(2, "0");
    writeFileSync(join(this.evidence, `${order}-${label}.txt`), frame, { mode: 0o600 });
  }

  async pickSession(title: string): Promise<void> {
    // Two chats open the picker at startup. Typing before it is painted would filter it instead.
    const pickerOpen = (raw: string): boolean =>
      raw.includes(pickerTitle) && raw.includes("Search sessions");
    if (!this.frames) await this.observe("startup-picker", (_flat, raw) => pickerOpen(raw));
    if (!pickerOpen(this.raw())) {
      this.send("-l", "/sessions", "Enter");
      await this.observe("picker", (_flat, raw) => pickerOpen(raw));
    }
    const row = (): string => this.selectedRow()?.title ?? "";
    await until("picker rows", () => (row() ? true : undefined));
    for (let moves = 0; !row().startsWith(title); moves++) {
      assert(moves < 8, `${title} not reachable in the picker (selected: ${row()})`);
      this.send(moves < 4 ? "Down" : "Up");
      await Bun.sleep(120);
    }
    this.send("Enter");
    await this.observe("picked", (_flat, raw) => !pickerOpen(raw));
  }

  async command(title: import("./command-titles.ts").CommandTitle): Promise<void> {
    this.send("C-p");
    await this.type(title);
    // Once as the typed words and once as the command they found.
    await this.observe("palette", (flat) => flat.split(title).length > 2);
    this.send("Enter");
  }

  /** Cycles Wave 2 R69 low verbosity default so collapsed tool rows render expanded. */
  async expandTools(level: "medium" | "high" = "high"): Promise<void> {
    const steps = level === "high" ? ["Verbosity: Low", "Verbosity: Medium"] : ["Verbosity: Low"];
    for (const label of steps) {
      this.send("C-p");
      await this.type(label);
      await this.observe("verbosity-palette", (flat) => flat.split(label).length > 2);
      this.send("Enter");
      await this.gone("verbosity-closed", label);
    }
  }

  /** Ctrl+C twice at most, then the exit code, alternate screen and terminal flags. */
  async exitCleanly(): Promise<void> {
    this.send("C-c");
    const start = performance.now();
    let repeated = false;
    const { proc } = this.pty;
    await until("Ctrl+C exit", (): true | undefined => {
      if (proc.exitCode !== null || proc.signalCode !== null) return true;
      if (!repeated && performance.now() - start > 500) {
        repeated = true;
        this.send("C-c");
      }
      return undefined;
    });
    assert.equal(await this.pty.exitReceipt, 0, "native UI exit");
    assert.equal(this.pty.core?.usingAltScreen(), false, "alternate screen not restored");
    assert.deepEqual(this.pty.terminalFlags(), this.pty.initialFlags, "terminal flags changed");
  }

  survivors(): readonly number[] {
    return this.group.survivingPids();
  }

  async stop(): Promise<void> {
    try {
      await this.group.teardownAll();
    } finally {
      this.pty.stop();
    }
  }
}

export interface ScreenLaunch {
  readonly artifacts: Pick<RigArtifacts, "ui" | "relay">;
  readonly socket: string;
  readonly evidence: string;
  readonly grid: AdoptedTuiGrid;
  /** Throws when the gateway behind the screen is gone. */
  readonly alive: () => void;
  /** The relay writes its FD 3 timing log here. The path must be unused. */
  readonly timingLog?: string;
}

/** The untouched signed UI, started by the signed relay on its own PTY and private home. */
export async function launchNativeScreen(launch: ScreenLaunch): Promise<NativeScreen> {
  const { artifacts, socket, evidence, grid, alive, timingLog } = launch;
  const { ui, relay } = artifacts;
  const home = join(evidence, "home");
  mkdirSync(home, { recursive: true, mode: 0o700 });
  const timing = timingLog ? ["--timing-log", timingLog] : [];
  const sandbox = ["/usr/bin/sandbox-exec", "-p", denyPasteboard];
  const pty = new ManagedPty({
    argv: [...sandbox, relay.path, socket, ui.path, home, ...timing],
    env: { HOME: home, TMPDIR: home, PATH: "/usr/bin:/bin", TERM: "xterm-256color" },
    initial: parseGridDimensions(grid),
    exitFile: join(evidence, "relay.exit"),
  });
  const screen = new NativeScreen(pty, evidence, alive);
  try {
    await screen.started();
  } catch (error) {
    await screen.stop();
    throw error;
  }
  return screen;
}

export class JourneyRig {
  readonly socket: string;
  readonly log: string;
  readonly evidence: string;
  gateway?: Bun.Subprocess;
  private readonly socketDirectory: string;
  private readonly group: ManagedProcessGroup;
  private readonly screens: NativeScreen[] = [];
  private readonly pending: PendingCapture[] = [];
  private lostGatewayExpected = false;

  constructor(
    readonly context: RigContext,
    readonly name: string,
  ) {
    this.evidence = join(context.root, name);
    mkdirSync(this.evidence, { mode: 0o700 });
    // The evidence path can exceed Darwin's Unix socket path limit.
    this.socketDirectory = mkdtempSync("/tmp/wterm-");
    this.socket = join(this.socketDirectory, "gateway.sock");
    this.log = join(this.evidence, "gateway.log");
    this.group = new ManagedProcessGroup(this.socket);
  }

  writeFixture(name: string, fixture: unknown): string {
    const path = join(this.evidence, name);
    writeFileSync(path, JSON.stringify(fixture), { mode: 0o600, flag: "wx" });
    return path;
  }

  async startGateway(flags: readonly string[]): Promise<void> {
    const { gateway: binary } = this.context.artifacts;
    const gateway = this.group.track(
      startProcess(binary, ["--fixture-socket", this.socket, ...flags], this.log),
    );
    this.gateway = gateway;
    await until("fixture gateway ready", (): true | undefined => {
      assert(gateway.exitCode === null && gateway.signalCode === null, this.gatewayLog());
      return this.gatewayLog().includes(`gateway-ready socket=${this.socket}`) ? true : undefined;
    });
    verifySocket(this.socket);
  }

  async openScreen(name: string = "ui", grid: AdoptedTuiGrid = "120x36"): Promise<NativeScreen> {
    const screen = await launchNativeScreen({
      artifacts: this.context.artifacts,
      socket: this.socket,
      evidence: join(this.evidence, name),
      grid,
      alive: () => {
        const running = this.gateway?.exitCode === null && this.gateway.signalCode === null;
        assert(running || this.lostGatewayExpected, "gateway exited");
      },
    });
    this.screens.push(screen);
    return screen;
  }

  gatewayLog(): string {
    return existsSync(this.log) ? readFileSync(this.log, "utf8") : "";
  }

  async logged(label: string, offset: number, pattern: RegExp): Promise<RegExpExecArray> {
    return until(label, () => pattern.exec(this.gatewayLog().slice(offset)) ?? undefined);
  }

  counters(): Promise<GatewayCounters> {
    return gatewayCounters(this.socket);
  }

  /** Polls gateway_stats until `ready`, since the UI's own reads finish after a frame shows. */
  async countersWhen(
    label: string,
    ready: (counters: GatewayCounters) => boolean,
    milliseconds: number = 8_000,
  ): Promise<GatewayCounters> {
    const end = performance.now() + milliseconds;
    for (;;) {
      const counters = await this.counters();
      if (ready(counters)) return counters;
      assert(performance.now() < end, `${label}: ${JSON.stringify(counters)}`);
      await Bun.sleep(60);
    }
  }

  /** SIGUSR1: the next scripted live batch, or a notice when the script is spent. */
  async publish(): Promise<void> {
    const offset = this.gatewayLog().length;
    this.gateway?.kill("SIGUSR1");
    await this.logged("published event", offset, /fixture-published /);
  }

  /** SIGUSR2: the root session gets a new history. The other session is untouched. */
  resetRootHistory(): void {
    this.gateway?.kill("SIGUSR2");
  }

  async loseGateway(): Promise<void> {
    this.lostGatewayExpected = true;
    this.gateway?.kill("SIGKILL");
    await this.gateway?.exited;
  }

  async capture(screen: NativeScreen, checkpoint: string, live = false): Promise<void> {
    this.pending.push(await takeCapture(screen, checkpoint, live));
  }

  async renderCaptures(): Promise<readonly string[]> {
    const { chrome, root, sourceHead, artifacts } = this.context;
    if (!chrome) return [];
    return renderPending({ root, sourceHead, chrome, ui: artifacts.ui }, this.pending.splice(0));
  }

  async close(): Promise<readonly string[]> {
    const errors: string[] = [];
    const attempt = async (work: () => Promise<void> | void): Promise<void> => {
      try {
        await work();
      } catch (error) {
        errors.push(String(error));
      }
    };
    for (const screen of this.screens) {
      await attempt(() => screen.stop());
      if (screen.survivors().length) errors.push("UI process survived teardown");
    }
    await attempt(() => this.group.teardownAll());
    await attempt(() => rmdirSync(this.socketDirectory));
    if (this.group.survivingPids().length || existsSync(this.socket))
      errors.push("gateway process or socket survived teardown");
    return errors;
  }
}
