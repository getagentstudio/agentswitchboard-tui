import type {
  TimerHandle,
  TuiClockScheduler,
  TuiEntropyPort,
  TimeoutSignalHandle,
} from "#app/launch/tui-runtime-ports";

function timerHandle(timer: unknown, cancel: () => void): TimerHandle {
  return {
    cancel,
    unref(): void {
      if (
        typeof timer === "object" &&
        timer !== null &&
        "unref" in timer &&
        typeof timer.unref === "function"
      )
        timer.unref();
    },
  };
}

export function createSystemClockScheduler(): TuiClockScheduler {
  const clock: TuiClockScheduler = {
    nowEpochMs: () => Date.now(),
    nowMonotonicMs: () => performance.now(),
    setTimeout(callback, delayMs): TimerHandle {
      const timer = setTimeout(callback, delayMs);
      return timerHandle(timer, () => clearTimeout(timer));
    },
    setInterval(callback, intervalMs): TimerHandle {
      const timer = setInterval(callback, intervalMs);
      return timerHandle(timer, () => clearInterval(timer));
    },
    sleep(delayMs): Promise<void> {
      return new Promise((resolve) => clock.setTimeout(resolve, delayMs));
    },
    sleepAbortable(delayMs, signal): Promise<boolean> {
      return new Promise((resolve) => {
        if (signal.aborted) return resolve(false);
        const timer = clock.setTimeout(() => {
          signal.removeEventListener("abort", abort);
          resolve(true);
        }, delayMs);
        const abort = (): void => {
          timer.cancel();
          resolve(false);
        };
        signal.addEventListener("abort", abort, { once: true });
      });
    },
    createTimeoutSignal(delayMs): TimeoutSignalHandle {
      const controller = new AbortController();
      const timer = clock.setTimeout(
        () => controller.abort(new DOMException("Timed out", "TimeoutError")),
        delayMs,
      );
      timer.unref?.();
      return { signal: controller.signal, cancel: () => timer.cancel() };
    },
  };
  return clock;
}

export function createSystemEntropyPort(): TuiEntropyPort {
  return { randomBytes: (count) => crypto.getRandomValues(new Uint8Array(count)) };
}
