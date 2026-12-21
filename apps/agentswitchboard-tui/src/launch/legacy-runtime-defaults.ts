import type { TuiClockScheduler, TuiEntropyPort } from "#app/launch/tui-runtime-ports";
import {
  createSystemClockScheduler,
  createSystemEntropyPort,
} from "#app/launch/system-clock-scheduler";

// Compatibility for callers outside the desktop launch tree.
export function legacySystemClockScheduler(): TuiClockScheduler {
  return createSystemClockScheduler();
}

export function legacySystemEntropyPort(): TuiEntropyPort {
  return createSystemEntropyPort();
}
