import { expect, test } from "bun:test";
import {
  launchedProcess,
  lookCommand,
  stopLaunched,
  terminateCommand,
  type FarProcesses,
} from "./far-runner-process.ts";
import { command } from "./launcher-artifacts.ts";

const program = "./far-runner scene::far_side --exact --test-threads=1";
const launchedAt = "Sat Dec 26 09:07:22 2026";
const launched = launchedProcess(4242, launchedAt, program);

/** A process list. `asked` holds every id a stop was asked for, `terminated` those really stopped. */
class FakeProcesses implements FarProcesses {
  readonly asked: number[] = [];
  readonly terminated: number[] = [];
  constructor(
    readonly running: Map<number, string>,
    private readonly ignoresSignals: boolean = false,
    private readonly beforeTerminate: () => void = () => {},
  ) {}
  look(pid: number): string {
    return this.running.get(pid) ?? "";
  }
  terminate(pid: number, expected: string): void {
    this.asked.push(pid);
    this.beforeTerminate();
    if (this.look(pid) !== expected) return;
    this.terminated.push(pid);
    if (!this.ignoresSignals) this.running.delete(pid);
  }
  waitForExit(): Promise<void> {
    return Promise.resolve();
  }
}

test("only the process launched by this run is stopped", async (): Promise<void> => {
  const own = new FakeProcesses(new Map([[4242, `${launchedAt} ${program}`]]));
  expect(await stopLaunched(launched, own)).toBeUndefined();
  expect(own.terminated).toEqual([4242]);

  const gone = new FakeProcesses(new Map());
  expect(await stopLaunched(launched, gone)).toBeUndefined();
  expect(gone.asked).toEqual([]);
});

test("another start time or another program under the same id is reported and left alone", async (): Promise<void> => {
  for (const other of [
    // A second run's runner: the same program, started later.
    `Sat Dec 26 09:07:23 2026 ${program}`,
    `${launchedAt} /usr/sbin/unrelated ./far-runner`,
    `${launchedAt} ${program} --extra`,
  ]) {
    const processes = new FakeProcesses(new Map([[4242, other]]));
    expect(await stopLaunched(launched, processes)).toContain("was not stopped");
    expect(processes.asked).toEqual([]);
  }
});

test("an id that changes hands between the look and the signal is left alone", async (): Promise<void> => {
  const running = new Map([[4242, `${launchedAt} ${program}`]]);
  const processes = new FakeProcesses(running, false, () => running.set(4242, `${launchedAt} other`));
  expect(await stopLaunched(launched, processes)).toContain("was not stopped");
  expect(processes.terminated).toEqual([]);
});

test("a runner that survives its signal is reported", async (): Promise<void> => {
  const stuck = new FakeProcesses(new Map([[4242, `${launchedAt} ${program}`]]), true);
  expect(await stopLaunched(launched, stuck)).toBe("the far runner is still alive");
});

test("a launch record needs a real id, a start time and a plain program", (): void => {
  // `ps` pads a one-digit day.
  expect(launchedProcess(7, "Sat Dec  5 09:07:22 2026 ", program).startedAt).toBe("Sat Dec 5 09:07:22 2026");
  for (const pid of [0, 1, -4, "42", undefined])
    expect(() => launchedProcess(pid, launchedAt, program)).toThrow("no runner pid");
  for (const startedAt of ["", undefined, "yesterday", `${launchedAt}'; id; '`])
    expect(() => launchedProcess(42, startedAt, program)).toThrow("no runner start time");
  expect(() => launchedProcess(42, launchedAt, "./far-runner '; id")).toThrow("unsafe runner program");
});

test("the remote commands find, spare and stop a real process", async (): Promise<void> => {
  const shell = (script: string): string => command("/bin/sh", ["-c", script]).stdout.trim();
  const child = Bun.spawn(["/bin/sleep", "1000"], { stdio: ["ignore", "ignore", "ignore"] });
  try {
    const found = shell(lookCommand(child.pid));
    expect(found).toEndWith(" /bin/sleep 1000");
    launchedProcess(child.pid, found.slice(0, -" /bin/sleep 1000".length), "/bin/sleep 1000");
    shell(terminateCommand(child.pid, `${launchedAt} /bin/sleep 1000`));
    expect(shell(lookCommand(child.pid))).toBe(found);
    shell(terminateCommand(child.pid, found));
    await child.exited;
    expect(child.signalCode).toBe("SIGTERM");
    expect(shell(lookCommand(child.pid))).toBe("");
  } finally {
    child.kill("SIGKILL");
  }
});
