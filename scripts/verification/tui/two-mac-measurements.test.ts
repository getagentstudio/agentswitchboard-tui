import { expect, test } from "bun:test";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { readSystemToDriverMs } from "./driver-clock.ts";
import {
  checkedDaemonStats,
  checkedGatewayStats,
  checkedQuicConfig,
  lastLineStarting,
} from "./link-telemetry-lines.ts";
import {
  addedTime,
  compareClocks,
  quantile,
  summarizeBlocks,
  summarizePairs,
} from "./paired-sample-stats.ts";
import { pageBreakdown, parseRelayTimingLog, relayCalls } from "./relay-timing-log.ts";
import { timeAction, type BlockResult, type PathSamples } from "./two-mac-switch-timing.ts";
import { ManagedPty } from "./wterm-pty-session.ts";
import { gridText, snapshotGrid } from "./wterm-terminal-core.ts";
import { measurementProblems, missingBreakdowns } from "./verify-two-mac-screen-switching.ts";

const start = '{"event":"start","mono_ns":0,"epoch_us":1000000}\n';
const line = (stream: number, event: string, atMs: number, extra: object = {}): string =>
  JSON.stringify({ stream, event, mono_ns: atMs * 1_000_000, ...extra }) + "\n";
const switchLog =
  start +
  line(1, "open", 5) +
  line(1, "req_head", 5, { method: "POST", path: "/mcp" }) +
  line(1, "mcp_tool", 5, { tool: "session_focus" }) +
  line(1, "resp_first", 8, { bytes: 10 }) +
  line(1, "resp_chunk", 8, { bytes: 10 }) +
  line(1, "eof", 9) +
  line(2, "open", 10) +
  line(2, "mcp_tool", 10, { tool: "session_read_page" }) +
  line(2, "resp_first", 30, { bytes: 100 }) +
  line(2, "resp_chunk", 30, { bytes: 100 }) +
  line(2, "resp_chunk", 32, { bytes: 50 }) +
  line(2, "eof", 34) +
  line(2, "reset", 40);

test("a timing log becomes calls on the wall clock, with each response's bytes", (): void => {
  const calls = relayCalls(parseRelayTimingLog(switchLog, 0));
  expect(calls).toHaveLength(2);
  expect(calls[1]).toEqual({
    stream: 2,
    tool: "session_read_page",
    openedMs: 1010,
    firstByteMs: 1030,
    endedMs: 1034,
    // The relay's reset after a finished response is only its cleanup.
    reset: false,
    responseBytes: 150,
  });
  const cancelled = relayCalls(parseRelayTimingLog(start + line(1, "open", 1) + line(1, "reset", 2), 0));
  expect(cancelled[0]?.reset).toBe(true);
});

test("a half-written last line is left alone, and a foreign or anchorless log is refused", (): void => {
  expect(parseRelayTimingLog(switchLog + '{"stream":3,"ev', 0)).toHaveLength(13);
  expect(() => parseRelayTimingLog(line(1, "open", 1), 0)).toThrow("start anchor");
  expect(() => parseRelayTimingLog(start + line(1, "body", 1), 0)).toThrow("unknown timing event");
});

test("a switch splits into key, request, page and draw times that add up", (): void => {
  const calls = relayCalls(parseRelayTimingLog(switchLog, 0));
  const parts = pageBreakdown(calls, 1000, 1050);
  expect(parts).toEqual({
    keyToRequestMs: 5,
    requestToFirstByteMs: 25,
    firstByteToLastByteMs: 4,
    lastByteToDrawnMs: 16,
  });
  // No page inside the window means no breakdown, rather than one borrowed from another switch.
  expect(pageBreakdown(calls, 1040, 1050)).toBeUndefined();
  expect(pageBreakdown(calls, 1000, 1033)).toBeUndefined();
});

test("the live anchor lines the relay's log up with frames after the system clock moved", (): void => {
  // The system clock runs 40 ms ahead of the driver's, which was fixed at start. Each reading takes
  // 0.1 ms, and one driver reading comes 3 ms late.
  let trueMs = 5000.37;
  let driverReadings = 0;
  const systemToDriverMs = readSystemToDriverMs({
    system: () => Math.floor((trueMs += 0.1) + 40),
    driver: () => (trueMs += driverReadings++ === 1 ? 3 : 0.1),
  });
  expect(Math.abs(systemToDriverMs + 40)).toBeLessThan(0.25);

  // A switch at 960 to 1010 on the driver's clock is 1000 to 1050 on the relay's.
  const aligned = pageBreakdown(relayCalls(parseRelayTimingLog(switchLog, systemToDriverMs)), 960, 1010);
  expect(aligned?.keyToRequestMs).toBeCloseTo(5, 0);
  expect(aligned?.lastByteToDrawnMs).toBeCloseTo(16, 0);
  // Without the anchor the page falls outside the switch, as it did for all 600 in the first run.
  expect(pageBreakdown(relayCalls(parseRelayTimingLog(switchLog, 0)), 960, 1010)).toBeUndefined();
});

test("a key, the frame it draws and the relay's calls are timed by one injected clock", async (): Promise<void> => {
  const directory = mkdtempSync(join(tmpdir(), "one-clock-"));
  // Far from any real clock, so a time read elsewhere can't pass for one of these.
  let nowMs = 960;
  const now = (): number => nowMs;
  const pty = new ManagedPty({
    argv: ["/bin/cat"],
    env: {},
    initial: { columns: 40, rows: 5 },
    exitFile: join(directory, "cat.exit"),
    now,
  });
  try {
    await pty.corePromise;
    const raw = (): string => (pty.core ? gridText(snapshotGrid(pty.core)) : "");
    const press = (): void => {
      nowMs = 1010;
      pty.pty.write("drawn");
    };
    const action = await timeAction({ pty, raw }, press, (frame) => frame.includes("drawn"), now);
    expect(action).toEqual({ sentMs: 960, drawnMs: 1010 });
    const calls = relayCalls(parseRelayTimingLog(switchLog, -40));
    expect(pageBreakdown(calls, action.sentMs, action.drawnMs ?? 0)).toEqual({
      keyToRequestMs: 5,
      requestToFirstByteMs: 25,
      firstByteToLastByteMs: 4,
      lastByteToDrawnMs: 16,
    });
  } finally {
    pty.stop();
    await pty.exitReceipt;
    rmSync(directory, { recursive: true, force: true });
  }
});

test("one switch without its FD 3 breakdown on either path fails the run", (): void => {
  const parts = { keyToRequestMs: 1, requestToFirstByteMs: 2, firstByteToLastByteMs: 3, lastByteToDrawnMs: 4 };
  const action = { sentMs: 0, drawnMs: 10 };
  const side = (...switches: PathSamples["switches"]): PathSamples => ({
    switches,
    savedTextMs: [],
    unsavedTextToFd3Ms: [],
    olderPageMs: [],
  });
  const block = (local: PathSamples, remote: PathSamples): BlockResult => ({
    block: 0,
    milliseconds: 1,
    opens: [],
    switches: [],
    pageUp: [],
    pageDown: [],
    savedText: [],
    unsavedTextToFd3: [],
    olderPages: [],
    local,
    remote,
    captures: [],
  });
  const whole = { action, parts };
  expect(missingBreakdowns([block(side(whole), side(whole))])).toEqual([]);
  expect(missingBreakdowns([block(side(whole), side(whole)), block(side(whole), side(whole, { action }))])).toEqual([
    "remote switches: 1 of 3 have no FD 3 breakdown",
  ]);
  expect(missingBreakdowns([block(side({ action }), side(whole))])).toEqual([
    "local switches: 1 of 1 have no FD 3 breakdown",
  ]);
  // The run's own list of problems carries the count, and any problem makes it FAIL.
  expect(measurementProblems([block(side(whole), side({ action }, { action }))], 1)).toContain(
    "remote switches: 2 of 2 have no FD 3 breakdown",
  );
  // No switches at all is not a complete breakdown either.
  expect(missingBreakdowns([block(side(), side(whole))])).toHaveLength(1);
});

const daemon =
  "daemon-stats tracked_bytes=843 peak_tracked_bytes=900 limit_bytes=4718592 within_budget=true " +
  "control_reserve_bytes=262144 streams_held=2 page_sessions_held=0 reads_admitted=5 " +
  "history_bytes_accepted=27921 live_bytes_accepted=729";
const gateway =
  "gateway-stats tracked_bytes=869 peak_tracked_bytes=14444 limit_bytes=3145728 " +
  "within_budget=true page_endings_read=4 stale_frames_dropped=0 outputs_refused_at_ceiling=0 " +
  "outputs_dropped_at_ceiling=0";

test("link telemetry is accepted only inside its limits and with real traffic behind it", (): void => {
  expect(checkedDaemonStats(daemon).reads_admitted).toBe("5");
  expect(checkedGatewayStats(gateway).page_endings_read).toBe("4");
  for (const [from, to, reason] of [
    ["peak_tracked_bytes=900", "peak_tracked_bytes=4718593", "over 4718592"],
    ["peak_tracked_bytes=900", "peak_tracked_bytes=0", "nothing crossed"],
    ["within_budget=true", "within_budget=false", "within_budget"],
    ["limit_bytes=4718592", "limit_bytes=9999999", "limit_bytes"],
    ["control_reserve_bytes=262144", "control_reserve_bytes=0", "control_reserve_bytes"],
    ["reads_admitted=5", "reads_admitted=0", "no read"],
  ] as const) {
    expect(() => checkedDaemonStats(daemon.replace(from, to))).toThrow(reason);
  }
  expect(() =>
    checkedGatewayStats(gateway.replace("peak_tracked_bytes=14444", "peak_tracked_bytes=3145729")),
  ).toThrow("over 3145728");
  expect(() => checkedGatewayStats(daemon)).toThrow("expected gateway-stats");
});

test("the QUIC settings line must carry the narrow profile", (): void => {
  const config =
    "daemon-quic-config tokio-quiche 0.23.0 profile=Narrow cc=bbr2_gcongestion " +
    "conn_window=1048576 stream_window=65536 bidi_streams=32 idle_timeout=Some(10s) " +
    "control_reserve=262144";
  expect(checkedQuicConfig(config).cc).toBe("bbr2_gcongestion");
  expect(() => checkedQuicConfig(config.replace("262144", "0"))).toThrow("control_reserve");
  expect(() => checkedQuicConfig(config.replace("Narrow", "Wide"))).toThrow("profile");
  expect(() => checkedQuicConfig(config.replace("bbr2_gcongestion", "cubic"))).toThrow("congestion");
});

test("the newest complete telemetry line is read after an offset", (): void => {
  const log = "gateway-stats a=1\nother\ngateway-stats a=2\ngateway-stats a=";
  expect(lastLineStarting(log, "gateway-stats ")).toBe("gateway-stats a=2");
  expect(lastLineStarting(log, "gateway-stats ", 40)).toBeUndefined();
});

test("the reported quantile is of what each pair adds, not a difference of quantiles", (): void => {
  // Both paths have the same set of times, so any difference of quantiles is zero.
  const pairs = [10, 20, 30, 40].map((localMs, index, all) => ({
    block: 0,
    localMs,
    remoteMs: all[all.length - 1 - index] ?? 0,
  }));
  const { local, remote, added } = summarizePairs(pairs);
  expect(remote.p90.value).toBe(local.p90.value);
  expect(added.p90.value).toBe(30);
});

test("a failed action stays in the sample as slower than any threshold", (): void => {
  expect(addedTime({ block: 0, localMs: 5, remoteMs: Infinity })).toBe(Infinity);
  // A failure on this Mac must not read as the far path being infinitely faster.
  expect(addedTime({ block: 0, localMs: Infinity, remoteMs: 5 })).toBe(Infinity);
  const summary = summarizeBlocks([[1, 2, 3, 4, 5, 6, 7, 8, 9, Infinity]]);
  expect(summary.failed).toBe(1);
  expect(summary.p90.value).toBe(9);
  expect(summary.p99.value).toBe("failed");
  expect(JSON.stringify(summary)).not.toContain("null");
});

test("quantiles use nearest rank and refuse an empty sample", (): void => {
  const hundred = Array.from({ length: 100 }, (_, index) => index + 1);
  expect([0.5, 0.9, 0.99, 1].map((q) => quantile(hundred, q))).toEqual([50, 90, 99, 100]);
  expect(() => quantile([], 0.5)).toThrow();
});

test("intervals contain the estimate, repeat for a seed and widen with spread", (): void => {
  const block = (scale: number): number[] =>
    Array.from({ length: 100 }, (_, index) => 20 + scale * Math.sin(index * 1.7));
  const steady = summarizeBlocks([block(1), block(1), block(1)]);
  const noisy = summarizeBlocks([block(15), block(15), block(15)]);
  expect(summarizeBlocks([block(15), block(15), block(15)])).toEqual(noisy);
  const width = ({ p50 }: typeof noisy): number => Number(p50.high) - Number(p50.low);
  expect(width(noisy)).toBeGreaterThan(width(steady));
  for (const { value, low, high } of [noisy.p50, noisy.p90, noisy.p99]) {
    expect(Number(low)).toBeLessThanOrEqual(Number(value));
    expect(Number(high)).toBeGreaterThanOrEqual(Number(value));
  }
  expect(noisy.byBlock).toHaveLength(3);
});

test("the shortest round trip sets the clock offset and its error", (): void => {
  const far = 5000;
  const clocks = compareClocks([
    { sentMs: 100, farMs: 100 + 50 + far, receivedMs: 200 },
    { sentMs: 300, farMs: 300 + 2 + far, receivedMs: 304 },
  ]);
  expect(clocks).toEqual({ farToLocalMs: -far, errorMs: 3, samples: 2 });
});
