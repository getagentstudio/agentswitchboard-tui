/* oxlint-disable no-restricted-globals, no-restricted-properties -- T-0368 */
// Times what a person does on the same signed UI over two paths: a far side on this Mac and one
// on the other Mac. Every time ends at the arrival of the terminal chunk that completes the
// wanted frame. That is later than the UI's own store, so it is an upper bound on store time.
import assert from "node:assert/strict";
import { join } from "node:path";
import { driverNow } from "./driver-clock.ts";
import {
  pickerTitle,
  takeCapture,
  type NativeScreen,
  type PendingCapture,
} from "./native-journey-rig.ts";
import type { ClockComparison, TimedPair } from "./paired-sample-stats.ts";
import { observedArrival, pageBreakdown, relayCalls, type ActionBreakdown } from "./relay-timing-log.ts";
import type { TwoMacArtifacts } from "./two-mac-artifacts.ts";
import type { FarSession, FarSide } from "./two-mac-far-side.ts";
import { NearSide, sessionTitles } from "./two-mac-near-side.ts";

/** Slower than any threshold, and short enough that a broken path ends the run soon. */
const actionLimitMs = 8_000;
/** Lets the UI finish follow-up reads, so one action's work is not timed in the next. */
const restMs = 60;
/** Far more than a heartbeat, so the relay's byte counts tell the two apart. */
const unsavedTextBytes = 600;

interface TimedAction {
  readonly sentMs: number;
  /** Absent when the frame never came. */
  readonly drawnMs?: number;
}

export async function timeAction(
  screen: Pick<NativeScreen, "raw" | "pty">,
  act: () => Promise<void> | void,
  drawn: (frame: string) => boolean,
  now: () => number = driverNow,
): Promise<TimedAction> {
  assert(!drawn(screen.raw()), "the awaited frame was already on screen");
  const { promise, resolve } = Promise.withResolvers<number | undefined>();
  const limit = setTimeout(() => resolve(undefined), actionLimitMs);
  screen.pty.onOutput = (arrivedMs) => {
    if (drawn(screen.raw())) resolve(arrivedMs);
  };
  const sentMs = now();
  try {
    await act();
    return { sentMs, drawnMs: await promise };
  } finally {
    clearTimeout(limit);
    screen.pty.onOutput = undefined;
  }
}

export type PageKey = "PageUp" | "PageDown";

export function drawnNumbers(frame: string): readonly number[] {
  return [...frame.matchAll(/message (\d+)/g)].map((match) => Number(match[1]));
}

/** A whole frame shows unbroken numbers. While it is being drawn, old and new rows mix. */
export function pageMoved(key: PageKey, before: readonly number[], after: readonly number[]): boolean {
  const [from] = before;
  const [to] = after;
  if (from === undefined || to === undefined) return false;
  const whole = after.every((number, index) => number === to + index);
  return whole && (key === "PageUp" ? to < from : to > from);
}

/**
 * The UI draws one page move in several chunks, and a frame that lacks only its last row also has
 * unbroken numbers. So the time is that of the last chunk that changed the rows, known once
 * nothing changed for `restMs`.
 */
async function timePage(screen: NativeScreen, key: PageKey): Promise<TimedAction> {
  const before = drawnNumbers(screen.raw());
  let latest = before;
  let changedMs: number | undefined;
  screen.pty.onOutput = (arrivedMs) => {
    const now = drawnNumbers(screen.raw());
    if (now.join() === latest.join()) return;
    latest = now;
    changedMs = arrivedMs;
  };
  const sentMs = driverNow();
  try {
    screen.send(key);
    while (driverNow() - sentMs < actionLimitMs) {
      await Bun.sleep(5);
      if (changedMs === undefined || driverNow() - changedMs < restMs) continue;
      if (pageMoved(key, before, latest)) return { sentMs, drawnMs: changedMs };
    }
    return { sentMs };
  } finally {
    screen.pty.onOutput = undefined;
  }
}

const taken = ({ sentMs, drawnMs }: TimedAction): number =>
  drawnMs === undefined ? Infinity : drawnMs - sentMs;

/** Selects a row without timing it. Only the Enter that opens it is timed. */
async function selectSession(screen: NativeScreen, session: FarSession): Promise<void> {
  if (!screen.raw().includes(pickerTitle)) {
    screen.send("-l", "/sessions", "Enter");
    await screen.observe("picker", (_flat, raw) => raw.includes(pickerTitle));
  }
  const order: readonly FarSession[] = ["s-forty", "s-quiet", "s-deep"];
  const wanted = order.indexOf(session);
  const selected = (): number => {
    const row = screen.selectedRow()?.title ?? "";
    return order.findIndex((name) => row.startsWith(sessionTitles[name]));
  };
  await screen.observe("picker-rows", () => selected() >= 0);
  for (let at = selected(); at !== wanted; at = selected()) {
    screen.send(at < wanted ? "Down" : "Up");
    await screen.observe("picker-moved", () => selected() !== at);
  }
}

export interface PathSamples {
  readonly switches: { readonly action: TimedAction; readonly parts?: ActionBreakdown }[];
  readonly savedTextMs: number[];
  readonly unsavedTextToFd3Ms: number[];
  readonly olderPageMs: number[];
  clock?: ClockComparison;
  liveGatewayStats?: string;
  finalGatewayStats?: string;
  liveDaemonStats?: string;
}

/** One far side and the gateway and UI in front of it, for one block. */
class TimedPath {
  readonly samples: PathSamples = {
    switches: [],
    savedTextMs: [],
    unsavedTextToFd3Ms: [],
    olderPageMs: [],
  };
  private readonly unsavedPublishedMs: number[] = [];

  constructor(
    readonly far: FarSide,
    readonly near: NearSide,
  ) {}

  async start(): Promise<void> {
    assert(this.far.ready, "far side not started");
    await this.near.start(this.far.ready, await this.far.issueTicket());
    await this.near.screen.observe("startup", (_flat, raw) => raw.includes(sessionTitles["s-deep"]));
  }

  async switchTo(session: FarSession, marker: string): Promise<TimedAction> {
    const { screen } = this.near;
    await this.far.append(session, marker);
    await selectSession(screen, session);
    const action = await timeAction(
      screen,
      () => screen.send("Enter"),
      (frame) => frame.includes(marker) && !frame.includes(pickerTitle),
    );
    await Bun.sleep(restMs);
    return action;
  }

  async page(key: PageKey): Promise<number> {
    return taken(await timePage(this.near.screen, key));
  }

  private farToLocalMs(): number {
    const { clock } = this.samples;
    assert(clock, "clocks were not compared");
    return clock.farToLocalMs;
  }

  /** A message the agent finished while its session is on screen, from publish to drawn. */
  async savedText(text: string): Promise<number> {
    const skewMs = this.farToLocalMs();
    let publishedMs = Infinity;
    const { drawnMs } = await timeAction(
      this.near.screen,
      async () => {
        publishedMs = (await this.far.append("s-forty", text)) + skewMs;
      },
      (frame) => frame.includes(text),
    );
    await Bun.sleep(restMs);
    return drawnMs === undefined ? Infinity : drawnMs - publishedMs;
  }

  /**
   * The far runner streams text for an item it never opened, and the UI draws streamed text only
   * into an opened item's row. So this can be followed to FD 3, not to the screen.
   */
  async unsavedText(): Promise<void> {
    const published = await this.far.pushLive("s-forty", "u".repeat(unsavedTextBytes));
    this.unsavedPublishedMs.push(published + this.farToLocalMs());
    await Bun.sleep(restMs);
  }

  /** Relay times are read once the block is over, so reading the log is not timed. */
  readRelayLog(pagingFromMs: number, pagingToMs: number): void {
    const events = this.near.relayEvents();
    const calls = relayCalls(events);
    const slackMs = this.samples.clock?.errorMs ?? 0;
    this.unsavedPublishedMs.forEach((publishedMs, index) => {
      const nextMs = this.unsavedPublishedMs[index + 1] ?? Infinity;
      const from = publishedMs - slackMs;
      const arrivedMs = observedArrival(events, from, nextMs - slackMs, unsavedTextBytes);
      this.samples.unsavedTextToFd3Ms.push(arrivedMs === undefined ? Infinity : arrivedMs - publishedMs);
    });
    this.samples.switches.forEach((entry, index) => {
      const { sentMs, drawnMs } = entry.action;
      const parts = drawnMs === undefined ? undefined : pageBreakdown(calls, sentMs, drawnMs);
      this.samples.switches[index] = { ...entry, parts };
    });
    for (const { tool, openedMs, endedMs, reset } of calls)
      if (tool === "session_read_page" && !reset && openedMs > pagingFromMs && openedMs < pagingToMs)
        this.samples.olderPageMs.push(endedMs === undefined ? Infinity : endedMs - openedMs);
  }
}

export interface BlockPlan {
  readonly block: number;
  readonly pairs: number;
  readonly pagePairs: number;
  readonly textPairs: number;
  readonly artifacts: TwoMacArtifacts;
  readonly root: string;
  readonly here: FarSide;
  readonly there: FarSide;
}

export interface BlockResult {
  readonly block: number;
  readonly milliseconds: number;
  readonly opens: readonly TimedPair[];
  readonly switches: readonly TimedPair[];
  readonly pageUp: readonly TimedPair[];
  readonly pageDown: readonly TimedPair[];
  readonly savedText: readonly TimedPair[];
  readonly unsavedTextToFd3: readonly TimedPair[];
  readonly olderPages: readonly TimedPair[];
  readonly local: PathSamples;
  readonly remote: PathSamples;
  readonly captures: readonly PendingCapture[];
}

/**
 * Which path goes first changes every second pair. The target session changes every pair, so
 * neither path is always first for one session.
 */
export function remoteGoesFirst(pair: number): boolean {
  return Math.floor(pair / 2) % 2 === 1;
}

/** Runs the same action on both paths, one after the other. */
async function inTurn<Result>(
  pair: number,
  local: TimedPath,
  remote: TimedPath,
  act: (path: TimedPath) => Promise<Result>,
): Promise<{ readonly local: Result; readonly remote: Result }> {
  if (remoteGoesFirst(pair)) {
    const second = await act(remote);
    return { local: await act(local), remote: second };
  }
  const first = await act(local);
  return { local: first, remote: await act(remote) };
}

/** One block on fresh gateways, UIs and tickets. It must end before its tickets do. */
export async function runBlock(plan: BlockPlan): Promise<BlockResult> {
  const { block, pairs, pagePairs, textPairs, artifacts, root, here, there } = plan;
  const started = performance.now();
  const evidence = (side: string): string => join(root, `block-${block}`, side);
  const local = new TimedPath(here, new NearSide(artifacts, evidence("local")));
  const remote = new TimedPath(there, new NearSide(artifacts, evidence("remote")));
  const captures: PendingCapture[] = [];
  const capture = async (checkpoint: string): Promise<void> => {
    if (block === 0) captures.push(await takeCapture(remote.near.screen, `two-mac-${checkpoint}`));
  };
  const timed = async (
    count: number,
    act: (path: TimedPath, pair: number) => Promise<number>,
  ): Promise<TimedPair[]> => {
    const result: TimedPair[] = [];
    for (let pair = 0; pair < count; pair++) {
      const both = await inTurn(pair, local, remote, (path) => act(path, pair));
      result.push({ block, localMs: both.local, remoteMs: both.remote });
    }
    return result;
  };
  let finished = false;
  try {
    await Promise.all([local.start(), remote.start()]);
    await capture("picker");
    const sessions = ["s-quiet", "s-forty", "s-deep"] as const;
    const opens = await timed(sessions.length, async (path, pair) => {
      const session = sessions[pair];
      assert(session);
      const action = await path.switchTo(session, `opened-${block}-${pair}-end`);
      if (path === remote && session !== "s-deep")
        await capture(session === "s-quiet" ? "session-a" : "session-b");
      return taken(action);
    });
    // Paging runs on the deep session, which the last open left on screen.
    const pagingFromMs = driverNow();
    const pageUp = await timed(pagePairs, (path) => path.page("PageUp"));
    const pagingToMs = driverNow();
    const pageDown = await timed(pagePairs, (path) => path.page("PageDown"));
    const switches = await timed(pairs, async (path, pair) => {
      const action = await path.switchTo(pair % 2 ? "s-quiet" : "s-forty", `switch-${block}-${pair}-end`);
      path.samples.switches.push({ action });
      return taken(action);
    });
    for (const path of [local, remote]) {
      await path.switchTo("s-forty", `text-${block}-start-end`);
      path.samples.clock = await path.far.compareClocks();
    }
    const savedText = await timed(textPairs, async (path, pair) => {
      const milliseconds = await path.savedText(`text-${block}-${pair}-end`);
      path.samples.savedTextMs.push(milliseconds);
      return milliseconds;
    });
    await capture("live-text");
    for (let pair = 0; pair < textPairs; pair++)
      await inTurn(pair, local, remote, (path) => path.unsavedText());
    for (const { near, far, samples } of [local, remote]) {
      samples.liveGatewayStats = await near.liveStats();
      samples.liveDaemonStats = await far.statsLine();
    }
    local.readRelayLog(pagingFromMs, pagingToMs);
    remote.readRelayLog(pagingFromMs, pagingToMs);
    for (const { near, samples } of [local, remote]) samples.finalGatewayStats = await near.finish();
    finished = true;
    // The nth sample on one path matches the nth on the other: the same keys ask for the same pages.
    const matched = (read: (samples: PathSamples) => readonly number[]): TimedPair[] => {
      const there = read(remote.samples);
      return read(local.samples).flatMap((localMs, index) => {
        const remoteMs = there[index];
        return remoteMs === undefined ? [] : [{ block, localMs, remoteMs }];
      });
    };
    return {
      block,
      milliseconds: Math.round(performance.now() - started),
      opens,
      switches,
      pageUp,
      pageDown,
      savedText,
      unsavedTextToFd3: matched(({ unsavedTextToFd3Ms }) => unsavedTextToFd3Ms),
      olderPages: matched(({ olderPageMs }) => olderPageMs),
      local: local.samples,
      remote: remote.samples,
      captures,
    };
  } finally {
    const errors = [...(await local.near.close()), ...(await remote.near.close())];
    // After a failure the first error is the one to report.
    if (finished) assert.deepEqual(errors, [], "near side cleanup");
  }
}
