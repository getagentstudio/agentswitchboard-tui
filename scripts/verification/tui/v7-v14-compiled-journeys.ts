import { mkdirSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { Effect } from "#gateway/effect-runtime";
import { createGatewayClient, type GatewayCounterSnapshot } from "#gateway/transport/gateway-client";
import {
  appTrace,
  completeLines,
  must,
  startProcess,
  stopProcess,
  TerminalHarness,
  until,
  type AppTrace,
  type Executable,
} from "./fixture-terminal.ts";
import { allocateRuntimeDir } from "./v12-compiled-schedules.ts";

export type FixtureItem = Record<string, unknown>;

/** Wait for an asynchronous check (the Gateway's live counters) to hold. */
export async function untilCounted<Value>(
  label: string,
  inspect: () => Promise<Value | undefined>,
  milliseconds = 10_000,
): Promise<Value> {
  const end = performance.now() + milliseconds;
  while (performance.now() < end) {
    const value = await inspect();
    if (value !== undefined) return value;
    await Bun.sleep(40);
  }
  throw new Error(`Timed out waiting for ${label}`);
}

export function userItem(place: number, text: string): FixtureItem {
  return {
    id: `u${place}`,
    turn: `t_u${place}`,
    order: String(place),
    firstSeenAtMs: 1_700_000_000_000 + place * 1_000,
    body: { kind: "user", body: { kind: "message", sender: "", text: { cut: false, text } } },
  };
}

export function writeFixture(
  path: string,
  items: readonly FixtureItem[],
  extra: Record<string, unknown> = {},
): void {
  writeFileSync(
    path,
    JSON.stringify({ turns: items.map((item, index) => ({ sequence: index + 1, item })), ...extra }),
    { mode: 0o600 },
  );
}

export interface CompiledGateway {
  readonly process: Bun.Subprocess;
  readonly socket: string;
  readonly log: string;
  stats(): Promise<GatewayCounterSnapshot>;
}

export async function launchGateway(
  gateway: Executable,
  temporary: string,
  evidence: string,
  name: string,
  fixture: string,
  extraArgs: readonly string[] = [],
): Promise<CompiledGateway> {
  const socket = join(temporary, `${name}.sock`);
  const log = join(evidence, `${name}-gateway.log`);
  const child = startProcess(gateway, ["--fixture-socket", socket, "--fixture-file", fixture, ...extraArgs], log);
  await until(`${name} gateway ready`, (): true | undefined =>
    completeLines(log).includes(`gateway-ready socket=${socket}`) ? true : undefined,
  );
  const client = createGatewayClient({ socketPath: socket, platformFetch: fetch });
  return {
    process: child,
    socket,
    log,
    stats: () => Effect.runPromise(client.stats(AbortSignal.timeout(5_000))),
  };
}

export const pageDispatches = (log: string): string[] =>
  completeLines(log).filter((line) => line.includes("gateway-dispatch tool=session_read_page"));

/** The deepest hit search may open in the transcript (`R37`, `A16`). */
export const SEARCH_OPEN_DEPTH_LIMIT = 600;

/**
 * V7 open oracle (`V7.1`, `V7.12`): opening reads one newest page of 20 messages and nothing
 * more until the reader scrolls. Returns why an open broke that, or nothing when it held.
 */
export function openOnDemandVerdict(dispatches: readonly string[]): string | undefined {
  const [first, ...rest] = dispatches;
  if (first === undefined) return "no page was read at open";
  if (!first.includes("selector=Newest messages=20")) return `the open asked for more than one 20-message page: ${first}`;
  if (rest.length > 0) return `${rest.length} more page read(s) without a scroll, first: ${rest[0]}`;
  return undefined;
}

/**
 * V14 deep-hit oracle (`V14.4`, `V14.6`): no hit deeper than the search-open limit is ever
 * offered for opening, so the shim never sees an open request for one. Returns the offence.
 */
export function deepHitOfferVerdict(trace: readonly AppTrace[]): string | undefined {
  const offered = trace.find(
    (event) =>
      event.kind === "search-open-armed" &&
      typeof event.depthAtCut === "number" &&
      event.depthAtCut > SEARCH_OPEN_DEPTH_LIMIT,
  );
  return offered
    ? `a ${String(offered.depthAtCut)}-deep hit was offered for opening (the shim answered ${String(offered.outcome)})`
    : undefined;
}

/**
 * V7 on the compiled app: open a 60-message session with one newest-20 page and no prefetch,
 * change an unloaded item live, jump to the first message, and see every row with the live body.
 */
export async function runCompiledV7Journey(
  app: Executable,
  gateway: Executable,
  outputDir: string,
): Promise<{ readonly outcomes: readonly string[]; readonly counters: Record<string, string> }> {
  const temporary = allocateRuntimeDir(outputDir, "v7-");
  const evidence = join(outputDir, "compiled-v7");
  mkdirSync(evidence, { recursive: true, mode: 0o700 });
  const fixture = join(temporary, "v7.json");
  writeFixture(
    fixture,
    Array.from({ length: 60 }, (_, index) => userItem(index + 1, `Message ${index + 1}`)),
    { liveScript: [[userItem(1, "Message 1 edited live")]] },
  );
  let terminal: TerminalHarness | undefined;
  let running: CompiledGateway | undefined;
  const outcomes: string[] = [];
  try {
    running = await launchGateway(gateway, temporary, evidence, "v7", fixture);
    terminal = new TerminalHarness(app, temporary, join(evidence, "terminal"));
    const pane = terminal.launch("v7", running.socket);
    await terminal.visible(pane, "v7-open", "Message 60");
    const gwLog = running.log;
    const opened = await until("one open page", (): string[] | undefined => {
      const lines = pageDispatches(gwLog);
      return lines.length === 1 ? lines : undefined;
    });
    must(opened[0]?.includes("selector=Newest messages=20") ?? false, `V7 open asked for more than one 20-message page: ${opened[0]}`);
    await Bun.sleep(1_500);
    const afterOpen = await running.stats();
    const openVerdict = openOnDemandVerdict(pageDispatches(gwLog));
    must(
      openVerdict === undefined && afterOpen.pageRequestsTotal === 1n && afterOpen.sourceReadsTotal === 1n,
      `V7 prefetched after open: ${openVerdict ?? "counters"} ${JSON.stringify(afterOpen, (_k, v) => (typeof v === "bigint" ? v.toString() : v))}`,
    );
    outcomes.push("V7 compiled: 60-message open = 1 newest-20 page request + 1 source read, zero prefetch after 1.5 s");

    // u1 sits in the copy's overread (the first 64-item source read), not on screen: its live
    // change must update the copy so the older page that later carries it draws the new body.
    running.process.kill("SIGUSR1");
    await until("live change published", (): true | undefined =>
      completeLines(gwLog).some((line) => line.includes("fixture-live-batch items=1")) ? true : undefined,
    );
    // Scroll up the way a reader does: OpenCode asks 20 older messages per scroll.
    for (let press = 0; press < 40 && !terminal.screen(pane).includes("Message 1 edited live"); press++) {
      terminal.sendKeys(pane, "PageUp");
      await Bun.sleep(250);
    }
    await terminal.visible(pane, "v7-first-message", "Message 1 edited live");
    const afterScroll = await running.stats();
    const scrolls = pageDispatches(gwLog).filter((line) => line.includes("selector=OlderThan") && line.includes("messages=20"));
    must(
      afterScroll.pageRequestsTotal === 3n && scrolls.length === 2,
      `V7 expected 1 open + 2 scroll pages of 20, got pages=${afterScroll.pageRequestsTotal} scrolls=${scrolls.length}`,
    );
    must(afterScroll.unloadedChangesCurrent === 0n, "V7 retained change was not consumed by the page that carried it");
    outcomes.push(
      `V7 compiled: live change to an unloaded item (held in the copy) drawn when its older page loaded via ${afterScroll.pageRequestsTotal} on-demand page requests`,
    );
    await terminal.detach(pane);
    const gatewayAfterDetach = running;
    const closed: GatewayCounterSnapshot = await untilCounted("copy dropped on detach", async () => {
      const stats = await gatewayAfterDetach.stats();
      return stats.copyBytesCurrent === 0n ? stats : undefined;
    });
    outcomes.push(`V7 compiled: detaching the TUI dropped the session copy (copyBytesCurrent=0, peak=${closed.copyBytesPeak})`);
    return {
      outcomes,
      counters: Object.fromEntries(Object.entries(closed).map(([key, value]) => [key, String(value)])),
    };
  } finally {
    try {
      terminal?.stop();
    } finally {
      if (running) await stopProcess(running.process);
      rmSync(temporary, { recursive: true, force: true });
    }
  }
}

/**
 * V14 on the compiled app: search from the plugin page, see "builds" replace "build", refuse the
 * 601-deep hit, open the 600-deep hit with one bounded first response, and land on it with
 * OpenCode's own timeline jump.
 */
export async function runCompiledV14Journey(
  app: Executable,
  gateway: Executable,
  outputDir: string,
): Promise<{ readonly outcomes: readonly string[] }> {
  const temporary = allocateRuntimeDir(outputDir, "v14-");
  const evidence = join(outputDir, "compiled-v14");
  mkdirSync(evidence, { recursive: true, mode: 0o700 });
  const fixture = join(temporary, "v14.json");
  const textFor = (place: number): string =>
    place === 101
      ? "target alpha shallow enough"
      : place === 100
        ? "target alpha one too deep"
        : place === 690
          ? "the build step failed"
          : place === 695
            ? "the builds pipeline passed"
            : `Message ${place}`;
  writeFixture(
    fixture,
    Array.from({ length: 700 }, (_, index) => userItem(index + 1, textFor(index + 1))),
    { timing: { searchDelayMs: { build: 1_500 } } },
  );
  let terminal: TerminalHarness | undefined;
  let running: CompiledGateway | undefined;
  const outcomes: string[] = [];
  try {
    running = await launchGateway(gateway, temporary, evidence, "v14", fixture);
    terminal = new TerminalHarness(app, temporary, join(evidence, "terminal"));
    const pane = terminal.launch("v14", running.socket);
    await terminal.visible(pane, "v14-open", "Message 700");

    terminal.sendKeys(pane, "C-p");
    await Bun.sleep(250);
    terminal.sendKeys(pane, "-l", "Search sessions");
    await terminal.visible(pane, "v14-palette", "Switchboard: Search sessions");
    terminal.sendKeys(pane, "Enter");
    await terminal.visible(pane, "v14-search-page", "Switchboard Session Search");

    terminal.sendKeys(pane, "-l", "build");
    await untilCounted("build held at the source", async () => ((await running?.stats())?.activeSlots === 1n ? true : undefined));
    terminal.sendKeys(pane, "-l", "s");
    await terminal.visible(pane, "v14-builds", 'hit(s) for "builds"', "the builds pipeline passed");
    await Bun.sleep(1_700);
    const searchScreen = terminal.screen(pane);
    const log = completeLines(running.log);
    must(!searchScreen.includes('for "build"'), "V14 late build results replaced builds on screen");
    must(log.some((line) => line.includes("fixture-read-cancelled kind=search")), "V14 build's source search was not cancelled");
    must(!log.some((line) => line.includes("word_bytes=5 hits=")), "V14 build's source search completed late");
    must(!log.some((line) => line.includes("words=")), "V14 gateway log leaked raw search query words");
    outcomes.push("V14 compiled: typing builds cancelled build's source search; no late build result reached the page");

    for (let index = 0; index < "builds".length; index++) terminal.sendKeys(pane, "BSpace");
    terminal.sendKeys(pane, "-l", "target alpha");
    // The refusal text wraps on an 80-column pane, so match fragments that stay on one line.
    const hitsScreen = await terminal.visible(pane, "v14-hits", "[600 deep]", "[601 deep]", "601 messages deep; opening in the transcript");
    const refusalCount = (screen: string): number => screen.split("601 messages deep;").length - 1;
    must(refusalCount(hitsScreen) === 1, "V14 the 601-deep refusal was drawn before it was asked for");
    terminal.sendKeys(pane, "Down");
    await terminal.visible(pane, "v14-selected-601", "> 2. [601 deep]");
    terminal.sendKeys(pane, "C-e");
    await terminal.visible(pane, "v14-context", "» user: target alpha one too deep");
    outcomes.push("V14 compiled: ctrl+e drew the selected hit's surrounding messages from an around page");
    terminal.sendKeys(pane, "C-o");
    // The hit row already carries the refusal; ctrl+o adds it again as the open line.
    try {
      await until("v14-601-refused", (): true | undefined => (refusalCount(terminal?.screen(pane) ?? "") === 2 ? true : undefined));
    } finally {
      terminal.save(`${pane.name}-v14-601-refused.txt`, terminal.screen(pane));
    }
    must(
      !completeLines(running.log).some((line) => line.includes("selector=NewestThroughHit")),
      "V14 the 601-deep hit reached the Gateway",
    );
    const offerVerdict = deepHitOfferVerdict(appTrace(pane));
    must(offerVerdict === undefined, `V14 ${offerVerdict ?? ""}`);
    outcomes.push("V14 compiled: the 601-deep hit is shown too deep, never offered, and asks the Gateway nothing");

    terminal.sendKeys(pane, "Up");
    await terminal.visible(pane, "v14-selected-600", "> 1. [600 deep]");
    terminal.sendKeys(pane, "C-o");
    await until("bounded first response", (): true | undefined =>
      completeLines(running?.log ?? "").some((line) => line.includes("selector=NewestThroughHit") && line.includes("messages=600"))
        ? true
        : undefined,
    );
    await terminal.visible(pane, "v14-transcript", "Message 700");
    terminal.sendKeys(pane, "-l", "/timeline");
    await Bun.sleep(200);
    terminal.sendKeys(pane, "Enter");
    await terminal.visible(pane, "v14-timeline", "Search timeline");
    terminal.sendKeys(pane, "-l", "target alpha shallow");
    await Bun.sleep(400);
    terminal.sendKeys(pane, "Enter");
    // OpenCode's timeline selection opens Message Actions; its first action is Jump.
    await terminal.visible(pane, "v14-message-actions", "Message Actions", "Jump to view message in session");
    terminal.sendKeys(pane, "Enter");
    // Landed = the hit drawn as a transcript row (the ┃ gutter) with both dialogs closed;
    // the dialog's own filtered list also shows the text, so plain visibility proves nothing.
    try {
      await until("v14-landed", (): true | undefined => {
        const screen = terminal?.screen(pane) ?? "";
        return screen.includes("┃  target alpha shallow enough") &&
          !screen.includes("Search timeline") &&
          !screen.includes("Message Actions")
          ? true
          : undefined;
      });
    } finally {
      terminal.save(`${pane.name}-v14-landed.txt`, terminal.screen(pane));
    }
    outcomes.push(
      "V14 compiled: the 600-deep hit armed one bounded first response (NewestThroughHit, 600 messages) and OpenCode's own timeline jump landed on it",
    );
    await terminal.detach(pane);
    return { outcomes };
  } finally {
    try {
      terminal?.stop();
    } finally {
      if (running) await stopProcess(running.process);
      rmSync(temporary, { recursive: true, force: true });
    }
  }
}
