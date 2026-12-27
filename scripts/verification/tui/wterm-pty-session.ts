import { writeFileSync } from "node:fs";
import type { GhosttyCore } from "@wterm/ghostty";
import { driverNow } from "./driver-clock.ts";
import {
  createTerminalCore,
  replayTerminal,
  type GridDimensions,
  type TerminalResize,
} from "./wterm-terminal-core.ts";

interface PtyLaunch {
  readonly argv: readonly string[];
  readonly env: Record<string, string>;
  readonly initial: GridDimensions;
  readonly exitFile: string;
  /** The clock that stamps arriving chunks. */
  readonly now?: () => number;
}

function readTerminalFlags(terminal: Bun.Terminal): readonly number[] {
  const { inputFlags, outputFlags, localFlags, controlFlags } = terminal;
  return [inputFlags, outputFlags, localFlags, controlFlags];
}

export class ManagedPty {
  readonly proc: Bun.Subprocess;
  readonly pty: Bun.Terminal;
  readonly initialFlags: readonly number[];
  readonly initial: GridDimensions;
  current: GridDimensions;
  readonly resizes: TerminalResize[] = [];
  readonly corePromise: Promise<void>;
  readonly exitReceipt: Promise<number>;
  core?: GhosttyCore;
  /** Called after each chunk is in the core. `arrivedMs` was read before parsing it. */
  onOutput?: (arrivedMs: number) => void;
  private readonly rawChunks: Uint8Array[] = [];
  private totalBytes = 0;
  private stopped = false;

  constructor({ argv, env, initial, exitFile, now = driverNow }: PtyLaunch) {
    this.current = this.initial = initial;
    const options = {
      cols: initial.columns,
      rows: initial.rows,
      data: (_term: Bun.Terminal, chunk: Uint8Array): void => {
        if (this.stopped) return;
        const arrivedMs = now();
        const copy = Uint8Array.from(chunk);
        this.rawChunks.push(copy);
        this.totalBytes += copy.byteLength;
        if (this.core) {
          this.core.writeRaw(copy);
          this.drainReplies(this.core);
          this.onOutput?.(arrivedMs);
        }
      },
    };
    // Sample pristine flags before the child can enter raw mode. Bun must
    // create the child's controlling PTY inside spawn to deliver SIGWINCH.
    const baseline = new Bun.Terminal(options);
    try {
      this.initialFlags = readTerminalFlags(baseline);
    } finally {
      baseline.close();
    }
    this.proc = Bun.spawn([...argv], { env, terminal: options });
    if (!this.proc.terminal) {
      this.proc.kill("SIGKILL");
      throw new Error("Child has no PTY");
    }
    this.pty = this.proc.terminal;
    this.exitReceipt = this.proc.exited.then((code) => {
      writeFileSync(exitFile, String(code) + "\n", { mode: 0o600 });
      return code;
    });
    this.corePromise = this.initializeCore();
    // Both promises can settle before a journey asks for readiness or exit.
    // Keep their original rejections for those callers.
    void this.corePromise.catch(() => {});
    void this.exitReceipt.catch(() => {});
  }

  terminalFlags(): readonly number[] {
    return readTerminalFlags(this.pty);
  }

  private async initializeCore(): Promise<void> {
    const core = await createTerminalCore(this.initial.columns, this.initial.rows);
    if (this.stopped) {
      core.dispose();
      return;
    }
    try {
      replayTerminal(core, this.rawBytes(), this.resizes);
      this.drainReplies(core);
      this.core = core;
    } catch (error) {
      core.dispose();
      throw error;
    }
  }

  private drainReplies(core: GhosttyCore): void {
    for (let reply = core.getResponse(); reply !== null; reply = core.getResponse()) {
      if (!this.pty.closed && this.proc.exitCode === null) this.pty.write(reply);
    }
  }

  rawBytes(): Uint8Array {
    return Buffer.concat(this.rawChunks, this.totalBytes);
  }

  resize(dimensions: GridDimensions): void {
    const { columns, rows } = dimensions;
    this.pty.resize(columns, rows);
    this.resizes.push({ byteOffset: this.totalBytes, ...dimensions });
    this.current = dimensions;
    this.core?.resize(columns, rows);
  }

  stop(): void {
    this.stopped = true;
    if (this.proc.exitCode === null) this.proc.kill("SIGTERM");
    if (this.proc.exitCode === null) this.proc.kill("SIGKILL");
    this.pty.close();
    this.core?.dispose();
  }
}
