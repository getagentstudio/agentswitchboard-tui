import type {
  TimerHandle,
  TimeoutSignalHandle,
  TuiClockScheduler,
  TuiEntropyPort,
  TuiScreenHostPort,
} from "#app/launch/tui-runtime-ports";

interface PendingTimer {
  due: number;
  readonly callback: () => void;
  readonly interval?: number;
}

export class ManualClockScheduler implements TuiClockScheduler {
  private readonly timers = new Set<PendingTimer>();
  private elapsed = 0;
  private epoch = 0;

  nowEpochMs(): number {
    return this.epoch + this.elapsed;
  }
  nowMonotonicMs(): number {
    return this.elapsed;
  }
  setEpochMs(ms: number): void {
    this.epoch = ms - this.elapsed;
  }
  pendingCount(): number {
    return this.timers.size;
  }

  advanceBy(ms: number): void {
    if (!Number.isFinite(ms) || ms < 0) throw new Error("Invalid time advance");
    const end = this.elapsed + ms;
    for (;;) {
      let next: PendingTimer | undefined;
      for (const timer of this.timers) {
        if (timer.due <= end && (!next || timer.due < next.due)) next = timer;
      }
      if (!next) break;
      this.elapsed = next.due;
      if (next.interval === undefined) this.timers.delete(next);
      else next.due += next.interval;
      next.callback();
    }
    this.elapsed = end;
  }

  /** Let pending stream pulls and promise continuations register timers before advancing. */
  async tick(ms: number): Promise<void> {
    await new Promise<void>((resolve) => setImmediate(resolve));
    this.advanceBy(ms);
    await new Promise<void>((resolve) => setImmediate(resolve));
  }

  private schedule(timer: PendingTimer): TimerHandle {
    this.timers.add(timer);
    return {
      cancel: (): void => {
        this.timers.delete(timer);
      },
    };
  }

  setTimeout(callback: () => void, delayMs: number): TimerHandle {
    return this.schedule({ callback, due: this.elapsed + Math.max(0, delayMs) });
  }

  setInterval(callback: () => void, interval: number): TimerHandle {
    if (interval <= 0) throw new Error("Invalid interval");
    return this.schedule({ callback, interval, due: this.elapsed + interval });
  }

  sleep(delayMs: number): Promise<void> {
    return new Promise((resolve) => this.setTimeout(resolve, delayMs));
  }

  sleepAbortable(delayMs: number, signal: AbortSignal): Promise<boolean> {
    return new Promise((resolve) => {
      if (signal.aborted) return resolve(false);
      const timer = this.setTimeout(() => {
        signal.removeEventListener("abort", abort);
        resolve(true);
      }, delayMs);
      const abort = (): void => {
        timer.cancel();
        resolve(false);
      };
      signal.addEventListener("abort", abort, { once: true });
    });
  }

  createTimeoutSignal(delayMs: number): TimeoutSignalHandle {
    const controller = new AbortController();
    const timer = this.setTimeout(
      () => controller.abort(new DOMException("Timed out", "TimeoutError")),
      delayMs,
    );
    return { signal: controller.signal, cancel: () => timer.cancel() };
  }
}

export function createDeterministicEntropyPort(): TuiEntropyPort {
  let byte = 0;
  return { randomBytes: (count) => Uint8Array.from({ length: count }, () => byte++ & 255) };
}

export function createFakeScreenHostPort(
  runScreen: TuiScreenHostPort["runScreen"],
): TuiScreenHostPort {
  return { runScreen, materializePlugin: () => undefined };
}
