/* oxlint-disable no-restricted-globals, no-restricted-properties -- T-0368 */
import { encodeBracketedPaste, encodeTerminalKeys } from "./wterm-key-encoder.ts";
import {
  checkedDimensions,
  gridText,
  snapshotGrid,
  type GridDimensions,
  type TerminalResize,
} from "./wterm-terminal-core.ts";
import { ManagedPty } from "./wterm-pty-session.ts";
import { spawnSync } from "node:child_process";
import {
  closeSync,
  existsSync,
  mkdirSync,
  openSync,
  readFileSync,
  realpathSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { isAbsolute, join } from "node:path";

export interface Executable {
  readonly path: string;
  readonly sha512: string;
}

export interface Terminal {
  readonly name: string;
  readonly pane: string;
  readonly traceFile: string;
  readonly exitFile: string;
}

export interface AppTrace {
  readonly kind: string;
  readonly pid: number;
  readonly [key: string]: unknown;
}

export function executable(path: string | undefined, sha512: string | undefined): Executable {
  if (!path || !isAbsolute(path) || !sha512 || !/^[a-f0-9]{128}$/i.test(sha512)) {
    throw new Error("Each executable needs an absolute path and a 128-digit SHA-512");
  }
  return { path: realpathSync(path), sha512: sha512.toLowerCase() };
}

export async function verifyDigest(binary: Executable): Promise<void> {
  const hash = new Bun.CryptoHasher("sha512");
  for await (const chunk of Bun.file(binary.path).stream()) hash.update(chunk);
  must(hash.digest("hex") === binary.sha512, "Executable digest changed");
}

export function must(verified: boolean, label: string): asserts verified {
  if (!verified) throw new Error(label);
}

export function completeLines(file: string): string[] {
  return existsSync(file) ? readFileSync(file, "utf8").split("\n").slice(0, -1) : [];
}

export function appTrace(terminal: Terminal): AppTrace[] {
  return completeLines(terminal.traceFile).map((line): AppTrace => {
    const value: unknown = JSON.parse(line);
    if (!isTrace(value)) throw new Error(`Invalid app trace for ${terminal.name}`);
    return value;
  });
}

function isTrace(value: unknown): value is AppTrace {
  return (
    typeof value === "object" &&
    value !== null &&
    "kind" in value &&
    typeof value.kind === "string" &&
    "pid" in value &&
    typeof value.pid === "number"
  );
}

export async function until<Value>(
  label: string,
  inspect: () => Value | undefined,
  milliseconds = 10_000,
): Promise<Value> {
  const end = performance.now() + milliseconds;
  while (performance.now() < end) {
    const value = inspect();
    if (value !== undefined) return value;
    await Bun.sleep(40);
  }
  throw new Error(`Timed out waiting for ${label}`);
}

export function startProcess(
  binary: Executable,
  argv: readonly string[],
  log: string,
): Bun.Subprocess {
  const descriptor = openSync(log, "wx", 0o600);
  try {
    return Bun.spawn([binary.path, ...argv], {
      stdin: "ignore",
      stdout: descriptor,
      stderr: descriptor,
    });
  } finally {
    closeSync(descriptor);
  }
}

export async function stopProcess(child: Bun.Subprocess): Promise<void> {
  if (child.exitCode === null) child.kill("SIGTERM");
  const forced = setTimeout((): void => {
    if (child.exitCode === null) child.kill("SIGKILL");
  }, 5_000);
  try {
    must((await child.exited) === 0, `Process ${child.pid} did not stop cleanly`);
  } finally {
    clearTimeout(forced);
  }
}

interface LaunchOptions {
  readonly env?: Record<string, string>;
  readonly columns?: number;
  readonly rows?: number;
}

export class TerminalHarness {
  private readonly sessions = new Map<Terminal, ManagedPty>();
  private readonly defaults: GridDimensions;

  constructor(
    private readonly app: Executable,
    private readonly temporary: string,
    private readonly evidence: string,
    options: Partial<GridDimensions> = {},
  ) {
    this.defaults = checkedDimensions(options.columns ?? 130, options.rows ?? 40);
    mkdirSync(evidence, { recursive: true, mode: 0o700 });
  }

  private session(terminal: Terminal): ManagedPty {
    const session = this.sessions.get(terminal);
    if (!session) throw new Error("Unknown or stopped terminal: " + terminal.name);
    return session;
  }

  launch(name: string, socket: string, extraArgs: readonly string[] = []): Terminal {
    return this.launchCommand(name, [
      this.app.path,
      "--gateway-socket",
      socket,
      "--session",
      "ses_fixture",
      "--trace",
      join(this.evidence, name + ".jsonl"),
      ...extraArgs,
    ]);
  }

  launchRelay(name: string, relay: string, socket: string, home: string): Terminal {
    return this.launchCommand(name, [relay, socket, this.app.path, home], {
      env: { PATH: "/usr/bin:/bin", HOME: home, TERM: "xterm-256color" },
    });
  }

  launchCommand(name: string, argv: readonly string[], options: LaunchOptions = {}): Terminal {
    const initial = checkedDimensions(
      options.columns ?? this.defaults.columns,
      options.rows ?? this.defaults.rows,
    );
    const env = options.env ?? {
      HOME: this.temporary,
      TMPDIR: this.temporary,
      PATH: "/usr/bin:/bin",
      TERM: "xterm-256color",
    };
    const terminal = {
      name,
      pane: "fixture:" + name,
      traceFile: join(this.evidence, name + ".jsonl"),
      exitFile: join(this.evidence, name + ".exit"),
    };
    this.sessions.set(
      terminal,
      new ManagedPty({ argv, env, initial, exitFile: terminal.exitFile }),
    );
    return terminal;
  }

  async ready(terminal: Terminal): Promise<void> {
    await this.session(terminal).corePromise;
  }

  sendKeys(terminal: Terminal, ...keys: string[]): void {
    const session = this.session(terminal);
    session.pty.write(encodeTerminalKeys(keys, { cursorKeysApp: session.core?.cursorKeysApp() }));
  }

  paste(terminal: Terminal, text: string): void {
    const session = this.session(terminal);
    session.pty.write(encodeBracketedPaste(text, session.core?.bracketedPaste() ?? true));
  }

  resize(terminal: Terminal, columns: number, rows: number): void {
    this.session(terminal).resize(checkedDimensions(columns, rows));
  }

  dimensions(terminal: Terminal): GridDimensions {
    const session = this.session(terminal);
    const core = session.core;
    return core ? { columns: core.getCols(), rows: core.getRows() } : { ...session.current };
  }

  initialDimensions(terminal: Terminal): GridDimensions {
    return { ...this.session(terminal).initial };
  }

  rawBytes(terminal: Terminal): Uint8Array {
    return this.session(terminal).rawBytes();
  }

  resizeHistory(terminal: Terminal): readonly TerminalResize[] {
    return this.session(terminal).resizes.map((entry) => ({ ...entry }));
  }

  usingAltScreen(terminal: Terminal): boolean {
    return this.session(terminal).core?.usingAltScreen() === true;
  }

  async visible(terminal: Terminal, label: string, ...required: string[]): Promise<string> {
    await this.ready(terminal);
    try {
      const screen = await until(label, (): string | undefined => {
        const visible = this.screen(terminal);
        return required.every((text) => visible.includes(text)) ? visible : undefined;
      });
      this.save(`${terminal.name}-${label}.txt`, screen);
      return screen;
    } catch (error) {
      try {
        this.save(`${terminal.name}-${label}-timeout.txt`, this.screen(terminal));
      } catch {
        // Ignore capture failure on timeout.
      }
      throw error;
    }
  }

  screen(terminal: Terminal): string {
    const core = this.session(terminal).core;
    return core ? gridText(snapshotGrid(core)) : "";
  }

  grid(terminal: Terminal): TerminalGrid | undefined {
    const core = this.session(terminal).core;
    return core ? snapshotGrid(core) : undefined;
  }

  async exited(
    terminal: Terminal,
    expected: number,
    options: { readonly requireProfileClosed?: boolean } = {},
  ): Promise<void> {
    const session = this.session(terminal);
    await until(
      "terminal exit",
      () => session.proc.exitCode ?? session.proc.signalCode ?? undefined,
    );
    const exit = await session.exitReceipt;
    must(exit === expected, `Unexpected terminal exit ${terminal.name}: ${exit}`);
    if (options.requireProfileClosed !== false) {
      must(
        appTrace(terminal).some((event) => event.kind === "profile-closed"),
        "App profile did not close",
      );
    }
  }

  async detach(terminal: Terminal): Promise<void> {
    this.sendKeys(terminal, "C-c");
    await this.exited(terminal, 0);
  }

  verifyImage(pid: number, binary: Executable): void {
    const lsofPath = Bun.which("lsof", { PATH: process.env.PATH ?? "" });
    if (!lsofPath) throw new Error("lsof is required");
    const image = spawnSync(lsofPath, ["-nP", "-a", "-p", String(pid), "-d", "txt", "-Fn"], {
      encoding: "utf8",
      timeout: 4_000,
    });
    must(
      image.status === 0 && image.stdout.split("\n").includes(`n${binary.path}`),
      "Wrong process image",
    );
  }

  verifyRunning(terminal: Terminal): number {
    const entry = appTrace(terminal)[0];
    if (!entry) throw new Error("No app launch receipt");
    must(this.usingAltScreen(terminal), "No alternate screen");
    this.verifyImage(entry.pid, this.app);
    must(
      appTrace(terminal).every((event) => event.pid === entry.pid),
      "App PID changed",
    );
    return entry.pid;
  }

  save(name: string, data: string): void {
    writeFileSync(join(this.evidence, name), data, { mode: 0o600 });
  }

  stop(): void {
    for (const session of this.sessions.values()) session.stop();
    this.sessions.clear();
  }
}

export function verifySocket(path: string): void {
  const metadata = statSync(path);
  must(metadata.isSocket() && (metadata.mode & 0o777) === 0o600, "Expected a private Unix socket");
}
