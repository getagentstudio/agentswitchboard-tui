import { afterEach, beforeEach, expect, test } from "bun:test";
import { EventEmitter } from "node:events";
import { existsSync, mkdtempSync, readFileSync, rmSync, statSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { TicketFile, type RunEnd } from "./ticket-file.ts";

let directory = "";
let path = "";
beforeEach((): void => {
  directory = mkdtempSync(join(tmpdir(), "ticket-file-"));
  path = join(directory, "gateway.json");
});
afterEach((): void => rmSync(directory, { recursive: true, force: true }));

/** Stands in for `process`: events are emitted by the test and resent signals are recorded. */
class FakeRunEnd extends EventEmitter implements RunEnd {
  readonly resent: { readonly signal: string; readonly filePresent: boolean }[] = [];
  resend(signal: string): void {
    this.resent.push({ signal, filePresent: existsSync(path) });
  }
  handlers(): number {
    return this.eventNames().reduce((sum, name) => sum + this.listenerCount(name), 0);
  }
}

test("the ticket file is private, and removing it twice leaves no file and no handler", (): void => {
  const runEnd = new FakeRunEnd();
  const file = new TicketFile(path, "ticket", runEnd);
  expect(readFileSync(path, "utf8")).toBe("ticket");
  expect(statSync(path).mode & 0o777).toBe(0o600);
  file.remove();
  file.remove();
  expect(existsSync(path)).toBe(false);
  expect(runEnd.handlers()).toBe(0);
});

test("each ending signal removes the file first and then still ends the run", (): void => {
  for (const signal of ["SIGHUP", "SIGINT", "SIGTERM"]) {
    const runEnd = new FakeRunEnd();
    new TicketFile(path, "ticket", runEnd);
    runEnd.emit(signal);
    // Handled again, the resent signal would come back here and the run would never end.
    expect(runEnd.resent).toEqual([{ signal, filePresent: false }]);
    expect(runEnd.handlers()).toBe(0);
  }
});

test("a write that fails leaves no handler behind", (): void => {
  const runEnd = new FakeRunEnd();
  expect(() => new TicketFile(join(directory, "missing", "gateway.json"), "ticket", runEnd)).toThrow();
  expect(runEnd.handlers()).toBe(0);
});

/** A real process that writes the file, reports it and then does `then`. */
function startHolder(then: string): Bun.Subprocess<"ignore", "pipe", "ignore"> {
  const script = `
    import { TicketFile } from ${JSON.stringify(join(import.meta.dir, "ticket-file.ts"))};
    new TicketFile(${JSON.stringify(path)}, "ticket");
    const { existsSync } = await import("node:fs");
    console.log(existsSync(${JSON.stringify(path)}) ? "written" : "absent");
    ${then}`;
  return Bun.spawn([process.execPath, "-e", script], { stdin: "ignore", stdout: "pipe", stderr: "ignore" });
}

test("a real process leaves no ticket file when it throws, exits or is signalled", async (): Promise<void> => {
  for (const then of ['throw new Error("run failed");', "process.exit(3);"]) {
    const child = startHolder(then);
    expect(await new Response(child.stdout).text()).toBe("written\n");
    expect(await child.exited).not.toBe(0);
    expect(existsSync(path)).toBe(false);
  }
  for (const signal of ["SIGHUP", "SIGINT", "SIGTERM"] as const) {
    const child = startHolder("setInterval(() => {}, 1_000_000);");
    const reader = child.stdout.getReader();
    expect(new TextDecoder().decode((await reader.read()).value)).toBe("written\n");
    child.kill(signal);
    await child.exited;
    expect(child.signalCode).toBe(signal);
    expect(existsSync(path)).toBe(false);
  }
});
