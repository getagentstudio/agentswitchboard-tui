// The gateway reads its workspace ticket from a file, so that file holds the ticket in clear. It
// has to go on every way out: a finished run, a thrown error, `process.exit` and the signals that
// end a run from outside. Only SIGKILL can't be handled, so callers remove it as early as they can.
import { rmSync, writeFileSync } from "node:fs";

const endingSignals = ["SIGHUP", "SIGINT", "SIGTERM"] as const;
type EndingSignal = (typeof endingSignals)[number];

/** The part of `process` this needs, so a test can end the run without ending itself. */
export interface RunEnd {
  on(event: "exit" | EndingSignal, listener: () => void): unknown;
  off(event: "exit" | EndingSignal, listener: () => void): unknown;
  /** Delivers the signal again once nothing here handles it, so the run still ends by it. */
  resend(signal: EndingSignal): void;
}

const thisProcess: RunEnd = {
  on: (event, listener) => process.on(event, listener),
  off: (event, listener) => process.off(event, listener),
  resend: (signal) => process.kill(process.pid, signal),
};

export class TicketFile {
  private readonly onExit = (): void => this.remove();
  private readonly onSignal = new Map<EndingSignal, () => void>();

  /** Writes the file only after its removal is arranged, so no write is left uncovered. */
  constructor(
    private readonly path: string,
    contents: string,
    private readonly runEnd: RunEnd = thisProcess,
  ) {
    for (const signal of endingSignals) {
      this.onSignal.set(signal, () => {
        this.remove();
        runEnd.resend(signal);
      });
    }
    runEnd.on("exit", this.onExit);
    for (const [signal, listener] of this.onSignal) runEnd.on(signal, listener);
    try {
      writeFileSync(path, contents, { mode: 0o600 });
    } catch (error) {
      this.remove();
      throw error;
    }
  }

  /** Safe to call again. The handlers stay until the file is really gone. */
  remove(): void {
    rmSync(this.path, { force: true });
    this.runEnd.off("exit", this.onExit);
    for (const [signal, listener] of this.onSignal) this.runEnd.off(signal, listener);
  }
}
