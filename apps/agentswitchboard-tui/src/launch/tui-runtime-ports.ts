import type { TuiInput } from "#opencode-tui";
import type { LaunchProfile } from "#app/launch/launch-profile";
import type { TextMetrics } from "#app/session/text-width-metrics";

export interface TimerHandle {
  cancel(): void;
  unref?(): void;
}

export interface TimeoutSignalHandle {
  readonly signal: AbortSignal;
  cancel(): void;
}

export interface TuiClockScheduler {
  nowEpochMs(): number;
  nowMonotonicMs(): number;
  setTimeout(callback: () => void, delayMs: number): TimerHandle;
  setInterval(callback: () => void, intervalMs: number): TimerHandle;
  sleep(delayMs: number): Promise<void>;
  sleepAbortable(delayMs: number, signal: AbortSignal): Promise<boolean>;
  createTimeoutSignal(delayMs: number): TimeoutSignalHandle;
}

export interface TuiEntropyPort {
  randomBytes(count: number): Uint8Array;
}

export interface TuiSignalPort {
  onResetScreenStream(listener: () => void): () => void;
}

export interface TuiScreenHostPort {
  runScreen(input: TuiInput, profile: LaunchProfile, signal: AbortSignal): Promise<void>;
  materializePlugin(temporaryDirectory: string): string | undefined;
}

export interface TuiRuntimePorts {
  readonly clock: TuiClockScheduler;
  readonly entropy: TuiEntropyPort;
  readonly textMetrics: TextMetrics;
  readonly screenHost: TuiScreenHostPort;
  readonly signals: TuiSignalPort;
  readonly processId: number;
}
