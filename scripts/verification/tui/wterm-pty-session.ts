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
    this.pty = new Bun.Terminal({
      cols: initial.columns,
      rows: initial.rows,
      data: (_term, chunk): void => {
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
    });
    try {
      // The child can enter raw mode before spawn returns.
      this.initialFlags = this.terminalFlags();
      this.proc = Bun.spawn([...argv], { env, terminal: this.pty });
      if (this.proc.terminal !== this.pty) {
        this.proc.kill("SIGKILL");
        throw new Error("Child did not attach to the measured PTY");
      }
    } catch (error) {
      this.pty.close();
      throw error;
    }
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
    const { inputFlags, outputFlags, localFlags, controlFlags } = this.pty;
    return [inputFlags, outputFlags, localFlags, controlFlags];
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
