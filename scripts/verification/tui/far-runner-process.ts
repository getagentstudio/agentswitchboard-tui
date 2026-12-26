// Which process on the far Mac is this run's own. A process id can be given to another program
// once its process ends, so an id alone never decides what is stopped.
import assert from "node:assert/strict";

/** What was recorded when the far runner was launched. */
export interface LaunchedProcess {
  readonly pid: number;
  /** As `ps -o lstart=` prints it, in UTC and in the C locale. */
  readonly startedAt: string;
  /** The program and its arguments, as `ps -o command=` prints them. */
  readonly program: string;
}

/** The far Mac's process list. `look` returns the start time and program, or nothing if gone. */
export interface FarProcesses {
  look(pid: number): string;
  /** Sends SIGTERM only if `look` would still return exactly `expected`, checked over there. */
  terminate(pid: number, expected: string): void;
  waitForExit(): Promise<void>;
}

const startTime = /^[A-Z][a-z]{2} [A-Z][a-z]{2} \d{1,2} \d{2}:\d{2}:\d{2} \d{4}$/;
const plainProgram = /^[\w./:=-]+( [\w./:=-]+)*$/;

const singleSpaced = (text: string): string => text.trim().replace(/\s+/g, " ");

export function launchedProcess(pid: unknown, startedAt: unknown, program: string): LaunchedProcess {
  assert(typeof pid === "number" && Number.isSafeInteger(pid) && pid > 1, "no runner pid");
  const started = typeof startedAt === "string" ? singleSpaced(startedAt) : "";
  assert(startTime.test(started), "no runner start time");
  assert(plainProgram.test(program), "unsafe runner program");
  return { pid, startedAt: started, program };
}

/** Shell words that print one process as `<start time> <program>`, with single spaces. */
export function lookCommand(pid: number): string {
  return `LC_ALL=C TZ=UTC0 ps -ww -p ${pid} -o lstart= -o command= | tr -s ' ' | sed 's/ $//'`;
}

/** The check and the signal are one remote command, so the id can't change hands in between. */
export function terminateCommand(pid: number, expected: string): string {
  assert(plainProgram.test(expected), "unsafe process description");
  return `if [ "$(${lookCommand(pid)})" = '${expected}' ]; then kill -TERM ${pid}; fi`;
}

/**
 * Stops the runner if it is still running. If its id now belongs to something else, nothing is
 * stopped, and the returned problem says what differs.
 */
export async function stopLaunched(
  { pid, startedAt, program }: LaunchedProcess,
  processes: FarProcesses,
): Promise<string | undefined> {
  const expected = `${startedAt} ${program}`;
  const mismatch = (found: string): string =>
    `far process ${pid} is not the one this run launched, so it was not stopped: ` +
    `recorded "${expected.slice(0, 120)}", found "${found.slice(0, 120)}"`;
  const found = singleSpaced(processes.look(pid));
  if (!found) return undefined;
  if (found !== expected) return mismatch(found);
  processes.terminate(pid, expected);
  await processes.waitForExit();
  const left = singleSpaced(processes.look(pid));
  if (!left) return undefined;
  return left === expected ? "the far runner is still alive" : mismatch(left);
}
