import { expect, test } from "bun:test";
import { mkdtempSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { inspect } from "node:util";
import { digest } from "../../tooling/build-opentui-novideo.ts";
import { launchedProcess } from "./far-runner-process.ts";
import { command } from "./launcher-artifacts.ts";
import {
  assertArrivedIntact,
  parseReady,
  runnerScript,
  safeTail,
  sha512Command,
  takeControlLines,
  WorkspaceTicket,
} from "./two-mac-far-side.ts";
import { observedArrival, parseRelayTimingLog } from "./relay-timing-log.ts";
import { testBinaryIn } from "./two-mac-artifacts.ts";
import { gatewayConfiguration } from "./two-mac-near-side.ts";
import {
  drawnNumbers,
  pageMoved,
  remoteGoesFirst,
  type BlockResult,
  type PathSamples,
} from "./two-mac-switch-timing.ts";
import { measurementProblems, parseTwoMacArgs, unmeasured } from "./verify-two-mac-screen-switching.ts";

const secret = "v1.workspace-ticket-text-that-must-never-be-printed";
const readyLine = {
  event: "ready",
  daemon_addr: "127.0.0.1:4433",
  machine_id: "machine",
  peer_record: { key: "public" },
  daemon_quic_config: "daemon-quic-config profile=Narrow",
  ticket: secret,
  ticket_expires_at_ms: 1_000,
};

test("a ticket can't be printed, joined, serialised or inspected", (): void => {
  const ready = parseReady(readyLine);
  const { ticket } = ready;
  for (const shown of [`${ticket}`, String(ticket), JSON.stringify(ready), inspect(ready), Bun.inspect(ready)]) {
    expect(shown).toContain("[ticket]");
    expect(shown).not.toContain(secret);
  }
  expect(ticket.reveal()).toBe(secret);
});

test("the ticket reaches the gateway's configuration and nothing else does it", (): void => {
  const ready = parseReady(readyLine);
  const fresh = new WorkspaceTicket("fresh", 2_000);
  const plan = { socket: "/tmp/s", ready, ticket: fresh, relayHash: "ab", sessionList: "127.0.0.1:1" };
  const configuration = gatewayConfiguration(plan);
  expect(configuration.workspace_ticket).toBe("fresh");
  expect(configuration.machine_id).toBe("machine");
  expect(configuration.peer).toEqual({ key: "public" });
  expect(JSON.stringify(configuration)).not.toContain(secret);
});

test("a copied binary must have its own SHA-512 on the far Mac", (): void => {
  const files = ["two-mac-artifacts.ts", "two-mac-far-side.ts"].map((name) => {
    const path = join(import.meta.dir, name);
    return { path, sha512: digest(path, "sha512") };
  });
  const [first, second] = files;
  if (!first || !second) throw new Error("two files expected");
  const sums = command("/bin/sh", ["-c", `cd "$1" && ${sha512Command(files)}`, "sh", import.meta.dir]).stdout;
  expect(() => assertArrivedIntact(sums.trim(), files)).not.toThrow();
  // Another file's digest, a missing line and a shorter digest are each refused.
  const swapped = { path: first.path, sha512: second.sha512 };
  expect(() => assertArrivedIntact(sums, [swapped, second])).toThrow("two-mac-artifacts.ts changed");
  expect(() => assertArrivedIntact(sums.split("\n")[0] ?? "", files)).toThrow("two-mac-far-side.ts changed");
  const weak = first.sha512.slice(0, 64);
  expect(() =>
    assertArrivedIntact(`${weak}  two-mac-artifacts.ts`, [{ path: first.path, sha512: weak }]),
  ).toThrow("no SHA-512");
});

test("a ready line without its ticket or its expiry is refused", (): void => {
  expect(() => parseReady({ ...readyLine, ticket: "" })).toThrow("no ticket");
  expect(() => parseReady({ ...readyLine, ticket_expires_at_ms: "1000" })).toThrow("no expiry");
  expect(() => parseReady({ ...readyLine, event: "error" })).toThrow("not ready");
});

test("control lines survive split chunks and libtest's own words", (): void => {
  const whole = 'running 1 test\ntest far ... {"event":"ready","n":1}\n{"event":"tic';
  const first = takeControlLines(whole);
  expect(first.lines).toEqual([{ event: "ready", n: 1 }]);
  expect(takeControlLines(first.rest + 'ket"}\n')).toEqual({ lines: [{ event: "ticket" }], rest: "" });
});

test("a broken control line is reported without quoting it", (): void => {
  let message = "";
  try {
    takeControlLines(`{"event":"ticket","ticket":"${secret}\n`);
  } catch (error) {
    message = String(error);
  }
  expect(message).toContain("broken control line");
  expect(message).not.toContain(secret);
});

test("an stderr tail drops issued tickets and keeps long paths and symbols", (): void => {
  const place = "crates/agentstudio-daemon/tests/e2e/two_mac_far_runner.rs:199:5";
  const symbol = "two_mac_far_runner::signed_two_mac_far_side::a_very_long_symbol_name";
  const tail = safeTail(`panicked at ${place}: ${secret} in ${symbol}, ${secret}`, ["other", secret]);
  expect(tail).toBe(`panicked at ${place}: [ticket] in ${symbol}, [ticket]`);
});

test("a ticket that the tail would cut in two leaves no part behind", (): void => {
  const tail = safeTail(secret + "x".repeat(1200 - secret.length / 2), [secret]);
  expect(tail).not.toContain(secret.slice(-10));
});

test("the runner script accepts only a plain directory and an IPv4 address", (): void => {
  expect(runnerScript("/private/tmp/two-mac-far.abcdEF12", "10.0.0.1:0")).toContain("TWO_MAC_BIND_ADDR=10.0.0.1:0");
  for (const directory of ["relative", "/tmp/a b", "/tmp/$(id)", "/tmp/a;b"])
    expect(() => runnerScript(directory, "10.0.0.1:0")).toThrow("unsafe directory");
  for (const address of ["host:0", "10.0.0.1:80", "10.0.0.1:0; id"])
    expect(() => runnerScript("/tmp/a", address)).toThrow("bind address");
});

test("the runner reports its own pid and start time before it becomes the far runner", (): void => {
  const directory = mkdtempSync(join(realpathSync(tmpdir()), "far-runner-"));
  try {
    writeFileSync(join(directory, "far-runner"), "#!/bin/sh\nprintf '{\"pid\":%s}\\n' \"$$\"\n", { mode: 0o700 });
    const { stdout } = command("/bin/sh", ["-c", runnerScript(directory, "127.0.0.1:0")]);
    const [reported, itself] = takeControlLines(stdout).lines;
    expect(reported?.event).toBe("runner");
    expect(reported?.pid).toBe(itself?.pid);
    expect(launchedProcess(reported?.pid, reported?.started_at, "./far-runner").pid).toBe(Number(itself?.pid));
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});

test("a page move counts only when the whole frame moved the right way", (): void => {
  const before = drawnNumbers("┃  message 614\n┃  message 615\n┃  message 616");
  expect(before).toEqual([614, 615, 616]);
  expect(pageMoved("PageUp", before, [610, 611, 612])).toBe(true);
  // Rows of the old frame still below the new ones.
  expect(pageMoved("PageUp", before, [610, 611, 616])).toBe(false);
  expect(pageMoved("PageUp", before, before)).toBe(false);
  expect(pageMoved("PageDown", before, [610, 611, 612])).toBe(false);
  expect(pageMoved("PageDown", before, [617, 618, 619])).toBe(true);
  expect(pageMoved("PageUp", before, [])).toBe(false);
});

test("each path goes first equally often for each switched session", (): void => {
  const turns = Array.from({ length: 100 }, (_, pair) => `${pair % 2}${remoteGoesFirst(pair)}`);
  const count = (turn: string): number => turns.filter((one) => one === turn).length;
  expect([count("0true"), count("0false"), count("1true"), count("1false")]).toEqual([25, 25, 25, 25]);
});

test("pushed text arrives with the first large enough chunk of the UI's observation stream", (): void => {
  const line = (stream: number, event: string, atMs: number, extra: object = {}): string =>
    JSON.stringify({ stream, event, mono_ns: atMs * 1_000_000, ...extra }) + "\n";
  const events = parseRelayTimingLog(
    '{"event":"start","mono_ns":0,"epoch_us":0}\n' +
      line(1, "open", 1) +
      line(1, "mcp_tool", 1, { tool: "events_observe" }) +
      line(2, "open", 2) +
      line(2, "mcp_tool", 2, { tool: "session_read_page" }) +
      line(1, "resp_chunk", 5, { bytes: 900 }) +
      line(2, "resp_chunk", 11, { bytes: 900 }) +
      line(1, "resp_chunk", 12, { bytes: 40 }) +
      line(1, "resp_chunk", 14, { bytes: 700 }),
    0,
  );
  expect(observedArrival(events, 10, Infinity, 600)).toBe(14);
  // The chunk belongs to the next push, so this one never arrived.
  expect(observedArrival(events, 10, 13, 600)).toBeUndefined();
});

test("cargo's messages name exactly one e2e test binary", (): void => {
  const message = (name: string, kind: string, executable: string | null): string =>
    JSON.stringify({ reason: "compiler-artifact", target: { name, kind: [kind] }, executable });
  const log = [
    "   Compiling",
    message("agentstudio-daemon", "bin", "/t/daemon"),
    message("e2e", "test", "/t/e2e"),
    message("integration", "test", "/t/integration"),
  ];
  expect(testBinaryIn(log.join("\n"), "e2e")).toBe("/t/e2e");
  expect(() => testBinaryIn(log.slice(0, 2).join("\n"), "e2e")).toThrow("expected one e2e");
});

test("a measurement in which no pair completed fails the run", (): void => {
  const good = [{ block: 0, localMs: 5, remoteMs: 9 }];
  const failed = [{ block: 0, localMs: 5, remoteMs: Infinity }];
  const samples: PathSamples = { switches: [], savedTextMs: [], unsavedTextToFd3Ms: [], olderPageMs: [] };
  const block: BlockResult = {
    block: 0,
    milliseconds: 1,
    opens: good,
    switches: [...failed, ...good],
    pageUp: good,
    pageDown: good,
    savedText: failed,
    unsavedTextToFd3: good,
    olderPages: [],
    local: samples,
    remote: samples,
    captures: [],
  };
  expect(unmeasured([block])).toEqual([
    "olderPages: no pair completed on both paths",
    "savedText: no pair completed on both paths",
  ]);
  // Those two, two paths without a breakdown, and one block that never finished.
  expect(measurementProblems([block], 2)).toEqual([
    "1 of 2 blocks finished",
    ...unmeasured([block]),
    "local switches: 0 of 0 have no FD 3 breakdown",
    "remote switches: 0 of 0 have no FD 3 breakdown",
  ]);
});

test("the default run is three blocks of 100 pairs, and a timing run needs a far Mac", (): void => {
  const far = ["--far-ssh", "far-host", "--far-address", "10.0.0.1"];
  expect(parseTwoMacArgs(["--out", "/tmp/new", ...far])).toEqual({
    out: "/tmp/new",
    far: { ssh: "far-host", address: "10.0.0.1" },
    smoke: false,
    allowBusy: false,
    blocks: 3,
    pairsPerBlock: 100,
  });
  expect(parseTwoMacArgs(["--out", "/tmp/new", "--smoke"])).toMatchObject({ smoke: true, blocks: 1 });
  for (const args of [
    ["--out", "relative", ...far],
    ["--out", "/tmp/new"],
    ["--out", "/tmp/new", "--far-ssh", "far-host"],
    ["--out", "/tmp/new", "--smoke", "--blocks", "2"],
    ["--out", "/tmp/new", ...far, "--blocks", "0"],
    ["--out", "/tmp/new", ...far, "--pairs-per-block", "201"],
  ])
    expect(() => parseTwoMacArgs(args)).toThrow();
});
