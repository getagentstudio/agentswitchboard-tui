/* oxlint-disable no-restricted-properties -- T-0368 */
// The far end of the two-Mac chain: the signed daemon and its scripted Router, run by
// `signed_two_mac_far_side` on this Mac or over ssh. Its stdout is a private control pipe that
// carries short-lived tickets, so its lines are parsed in memory and never written anywhere.
import assert from "node:assert/strict";
import { basename } from "node:path";
import { driverNow } from "./driver-clock.ts";
import {
  launchedProcess,
  lookCommand,
  stopLaunched,
  terminateCommand,
  type FarProcesses,
  type LaunchedProcess,
} from "./far-runner-process.ts";
import { until, type Executable } from "./fixture-terminal.ts";
import { jsonObject, type JsonObject } from "./gateway-tool-client.ts";
import { command } from "./launcher-artifacts.ts";
import { compareClocks, type ClockComparison } from "./paired-sample-stats.ts";
import type { TwoMacArtifacts } from "./two-mac-artifacts.ts";

const ticketLifeMs = 300_000;
const redacted = "[ticket]";

/** A workspace ticket. Printing, serialising or inspecting one shows only `[ticket]`. */
export class WorkspaceTicket {
  readonly #text: string;

  constructor(
    text: string,
    readonly expiresAtMs: number,
  ) {
    assert(text.length > 0, "empty ticket");
    this.#text = text;
  }

  /** Only for the private gateway configuration. */
  reveal(): string {
    return this.#text;
  }
  toString(): string {
    return redacted;
  }
  toJSON(): string {
    return redacted;
  }
  [Symbol.for("nodejs.util.inspect.custom")](): string {
    return redacted;
  }
}

export interface FarReady {
  readonly daemonAddress: string;
  readonly machineId: string;
  readonly peerRecord: JsonObject;
  readonly quicConfig: string;
  readonly ticket: WorkspaceTicket;
}

function text(line: JsonObject, name: string): string {
  const value = line[name];
  assert(typeof value === "string" && value, `far side sent no ${name}`);
  return value;
}

function ticketIn(line: JsonObject, expiryName: string): WorkspaceTicket {
  const expiry = line[expiryName];
  assert(typeof expiry === "number" && Number.isSafeInteger(expiry), "far side sent no expiry");
  return new WorkspaceTicket(text(line, "ticket"), expiry);
}

function publishedMs({ epoch_us }: JsonObject): number {
  assert(typeof epoch_us === "number" && epoch_us > 0, "no publish time");
  return epoch_us / 1000;
}

export function parseReady(line: JsonObject): FarReady {
  assert.equal(line.event, "ready", "far side is not ready");
  return {
    daemonAddress: text(line, "daemon_addr"),
    machineId: text(line, "machine_id"),
    peerRecord: jsonObject(line.peer_record, "peer record"),
    quicConfig: text(line, "daemon_quic_config"),
    ticket: ticketIn(line, "ticket_expires_at_ms"),
  };
}

/**
 * The JSON objects in a control stream. libtest may print its own words before one on the same
 * line, so each is read from its first brace. The unfinished rest is returned for the next call.
 */
export function takeControlLines(buffered: string): { lines: readonly JsonObject[]; rest: string } {
  const parts = buffered.split("\n");
  const rest = parts.pop() ?? "";
  const lines = parts.flatMap((part): JsonObject[] => {
    const start = part.indexOf('{"');
    if (start < 0) return [];
    try {
      return [jsonObject(JSON.parse(part.slice(start)), "control line")];
    } catch {
      // Never quote the line: it may hold a ticket.
      throw new Error("far side sent a broken control line");
    }
  });
  return { lines, rest };
}

/** The end of the far side's stderr, with every ticket it issued removed before anything is cut. */
export function safeTail(stderr: string, issued: Iterable<string>): string {
  let safe = stderr;
  for (const ticket of issued) safe = safe.replaceAll(ticket, redacted);
  return safe.slice(-1200);
}

export type FarSession = "s-forty" | "s-quiet" | "s-deep";
type FarCommand =
  | { readonly cmd: "issue_ticket" | "snapshot" | "stats_signal" | "quit" }
  | { readonly cmd: "hold_pages"; readonly hold: boolean }
  | {
      readonly cmd: "push_live" | "append";
      readonly session: FarSession;
      readonly text: string;
    };

interface FarLaunch {
  readonly label: "this Mac" | "far Mac";
  readonly argv: readonly string[];
  readonly env: Record<string, string>;
  /** Removes what this run put on the host, once the runner is gone. */
  readonly cleanUp: (runner?: LaunchedProcess) => Promise<void>;
}

export class FarSide {
  readonly label: FarLaunch["label"];
  ready?: FarReady;
  private runner?: LaunchedProcess;
  private buffered = "";
  private stderr = "";
  private failure?: Error;
  private readonly received: JsonObject[] = [];
  /** Kept only to remove them from error text. */
  readonly #issued = new Set<string>();
  private readonly child: Bun.Subprocess<"pipe", "pipe", "pipe">;
  private readonly cleanUp: FarLaunch["cleanUp"];
  private stats?: string;

  constructor({ label, argv, env, cleanUp }: FarLaunch) {
    this.label = label;
    this.cleanUp = cleanUp;
    this.child = Bun.spawn([...argv], { env, stdin: "pipe", stdout: "pipe", stderr: "pipe" });
    void this.follow(this.child.stdout, (part) => this.receive(part));
    void this.follow(this.child.stderr, (part) => {
      // Far longer than a ticket, so one cut at the start never reaches the reported tail.
      this.stderr = (this.stderr + part).slice(-65_536);
    });
  }

  private async follow(stream: ReadableStream<Uint8Array>, take: (part: string) => void): Promise<void> {
    const decoder = new TextDecoder();
    const reader = stream.getReader();
    try {
      for (let next = await reader.read(); !next.done; next = await reader.read())
        take(decoder.decode(next.value, { stream: true }));
    } catch (error) {
      this.failure ??= error instanceof Error ? error : new Error("far side stream failed");
    }
  }

  private receive(part: string): void {
    const { lines, rest } = takeControlLines(this.buffered + part);
    this.buffered = rest;
    for (const { ticket } of lines) if (typeof ticket === "string" && ticket) this.#issued.add(ticket);
    this.received.push(...lines);
  }

  private async next(event: string, milliseconds: number = 15_000): Promise<JsonObject> {
    const end = performance.now() + milliseconds;
    for (;;) {
      const line = this.received.shift();
      if (line) {
        assert(line.event === event, `${this.label}: expected ${event}, got ${String(line.event)}`);
        return line;
      }
      if (this.failure) throw this.failure;
      const running = this.child.exitCode === null && this.child.signalCode === null;
      assert(running, `${this.label} runner exited before ${event}: ${safeTail(this.stderr, this.#issued)}`);
      assert(performance.now() < end, `${this.label}: no ${event} in time`);
      await Bun.sleep(1);
    }
  }

  async start(): Promise<FarReady> {
    const started = await this.next("runner", 30_000);
    this.runner = launchedProcess(started.pid, started.started_at, runnerProgram);
    this.ready = parseReady(await this.next("ready", 60_000));
    return this.ready;
  }

  private async send(wire: FarCommand, event: string): Promise<JsonObject> {
    this.child.stdin.write(JSON.stringify(wire) + "\n");
    await this.child.stdin.flush();
    return this.next(event);
  }

  async issueTicket(): Promise<WorkspaceTicket> {
    return ticketIn(await this.send({ cmd: "issue_ticket" }, "ticket"), "expires_at_ms");
  }

  /** Saves a message. Returns the far clock's time, read just before it was published. */
  async append(session: FarSession, words: string): Promise<number> {
    return publishedMs(await this.send({ cmd: "append", session, text: words }, "appended"));
  }

  /** Publishes unsaved text for an item that has no saved row. Returns the far clock's time. */
  async pushLive(session: FarSession, words: string): Promise<number> {
    return publishedMs(await this.send({ cmd: "push_live", session, text: words }, "pushed"));
  }

  async statsLine(): Promise<string> {
    return text(await this.send({ cmd: "stats_signal" }, "stats"), "daemon_stats");
  }

  /** A ticket's expiry is the far clock plus a fixed life, read inside the round trip. */
  async compareClocks(samples: number = 25): Promise<ClockComparison> {
    const trips = [];
    for (let sample = 0; sample < samples; sample++) {
      const sentMs = driverNow();
      const { expiresAtMs } = await this.issueTicket();
      trips.push({ sentMs, farMs: expiresAtMs - ticketLifeMs, receivedMs: driverNow() });
    }
    return compareClocks(trips);
  }

  /** Ends the daemon and the runner, then removes this run's files. Safe to call twice. */
  async quit(): Promise<string> {
    if (this.stats !== undefined) return this.stats;
    try {
      const line = await this.send({ cmd: "quit" }, "quit");
      assert.equal(line.exit_status, 0, `${this.label} daemon exit`);
      this.stats = text(line, "daemon_stats");
      return this.stats;
    } finally {
      this.stats ??= "";
      // Closing stdin also makes the runner stop its daemon and exit.
      await this.child.stdin.end();
      try {
        const exited = (): true | undefined => (this.child.exitCode === null ? undefined : true);
        await until(`${this.label} runner exit`, exited, 15_000);
      } catch {
        this.child.kill("SIGTERM");
      }
      await this.cleanUp(this.runner);
    }
  }
}

const runnerArguments = [
  "two_mac_far_runner::signed_two_mac_far_side",
  "--exact",
  "--ignored",
  "--nocapture",
  "--test-threads=1",
];
const runnerProgram = ["./far-runner", ...runnerArguments].join(" ");

/** `exec` keeps the shell's pid and start time, so those printed are the runner's own. */
export function runnerScript(directory: string, bindAddress: string): string {
  assert(/^\/[\w./+-]+$/.test(directory), "unsafe directory");
  assert(/^(\d{1,3}\.){3}\d{1,3}:0$/.test(bindAddress), "bind address must be <IPv4>:0");
  return [
    "umask 077",
    `cd ${directory}`,
    `printf '{"event":"runner","pid":%s,"started_at":"%s"}\\n' "$$" ` +
      `"$(LC_ALL=C TZ=UTC0 ps -p $$ -o lstart=)"`,
    `exec env TMPDIR=${directory} TWO_MAC_DAEMON_BIN=${directory}/agentstudio-daemon ` +
      `TWO_MAC_BIND_ADDR=${bindAddress} ${runnerProgram}`,
  ].join(" && ");
}

const minimalEnv = { PATH: "/usr/bin:/bin" };

export function startHere(directory: string): FarSide {
  return new FarSide({
    label: "this Mac",
    argv: ["/bin/sh", "-c", runnerScript(directory, "127.0.0.1:0")],
    env: minimalEnv,
    // The binaries live in the run's own directory, which keeps them as evidence.
    cleanUp: async (runner) => {
      if (runner) await until("local runner gone", () => (alive(runner.pid) ? undefined : true));
    },
  });
}

function alive(pid: number): boolean {
  try {
    process.kill(pid, 0);
    return true;
  } catch {
    return false;
  }
}

export interface FarHost {
  /** The ssh host name, from the reader's own ssh configuration. */
  readonly ssh: string;
  /** The far Mac's address on the network under test. */
  readonly address: string;
}

type SentFile = Pick<Executable, "path" | "sha512">;

/** Prints the SHA-512 of each file, by its name in the current directory. */
export function sha512Command(files: readonly SentFile[]): string {
  return `shasum -a 512 ${files.map(({ path }) => basename(path)).join(" ")}`;
}

/** Refuses the run unless `sha512Command` printed every file's own SHA-512. */
export function assertArrivedIntact(sums: string, files: readonly SentFile[]): void {
  const lines = new Set(sums.split("\n"));
  for (const { path, sha512 } of files) {
    assert(/^[0-9a-f]{128}$/.test(sha512), `${basename(path)} has no SHA-512`);
    assert(lines.has(`${sha512}  ${basename(path)}`), `${basename(path)} changed on the way`);
  }
}

const remoteDirectory = /^\/private\/tmp\/two-mac-far\.[A-Za-z0-9]{8}$/;

export async function startOver(
  { ssh, address }: FarHost,
  { daemon, farRunner }: Pick<TwoMacArtifacts, "daemon" | "farRunner">,
): Promise<FarSide> {
  assert(/^[A-Za-z0-9][\w.-]*$/.test(ssh), "unsafe ssh host");
  const options = ["-o", "BatchMode=yes", "-o", "ConnectTimeout=10"];
  const remote = (script: string): string => command("ssh", [...options, ssh, script]).stdout.trim();
  const directory = remote("umask 077; d=$(mktemp -d /private/tmp/two-mac-far.XXXXXXXX) && echo $d");
  assert(remoteDirectory.test(directory), "unexpected far directory");
  const cleanUp = async (runner?: LaunchedProcess): Promise<void> => {
    const processes: FarProcesses = {
      look: (pid) => remote(lookCommand(pid)),
      terminate: (pid, expected) => void remote(terminateCommand(pid, expected)),
      waitForExit: () => Bun.sleep(2_000),
    };
    const problem = runner && (await stopLaunched(runner, processes));
    const left = remote(`lsof -t +D ${directory} 2>/dev/null || true`);
    assert.equal(left, "", "a process still uses the far directory");
    remote(`rm -R -- ${directory}`);
    assert(!problem, problem);
  };
  try {
    const files = [daemon, farRunner];
    command("scp", [...options, "-q", ...files.map(({ path }) => path), `${ssh}:${directory}/`]);
    assertArrivedIntact(remote(`cd ${directory} && ${sha512Command(files)}`), files);
    return new FarSide({
      label: "far Mac",
      argv: ["/usr/bin/ssh", ...options, ssh, runnerScript(directory, `${address}:0`)],
      env: { ...minimalEnv, HOME: process.env.HOME ?? "", SSH_AUTH_SOCK: process.env.SSH_AUTH_SOCK ?? "" },
      cleanUp,
    });
  } catch (error) {
    await cleanUp();
    throw error;
  }
}
