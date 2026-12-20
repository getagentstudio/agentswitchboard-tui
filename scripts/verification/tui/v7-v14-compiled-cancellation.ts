import { mkdirSync, rmSync } from "node:fs";
import { join } from "node:path";
import {
  appTrace,
  completeLines,
  must,
  stopProcess,
  TerminalHarness,
  until,
  type AppTrace,
  type Executable,
  type Terminal,
} from "./fixture-terminal.ts";
import { writeFaultPlugin } from "./scripted-unix-gateway.ts";
import { allocateRuntimeDir } from "./v12-compiled-schedules.ts";
import {
  launchGateway,
  pageDispatches,
  untilCounted,
  userItem,
  writeFixture,
  type CompiledGateway,
} from "./v7-v14-compiled-journeys.ts";

/** A reader that loads one older page with OpenCode's own `loadMore` (F5) and cancels it (F6). */
const READER_CANCEL_PLUGIN = `export default {
  id: "verify.v7.readerCancel",
  setup(ctx) {
    const msg = ctx.data.session.message;
    let reading;
    return ctx.keymap.layer(() => ({
      mode: "global",
      commands: [
        {
          bind: "f5",
          title: "Verify: read one older page",
          run: () => {
            reading = new AbortController();
            void msg.loadMore("ses_fixture", { signal: reading.signal }).catch(() => {});
          },
        },
        { bind: "f6", title: "Verify: cancel the older page read", run: () => reading?.abort() },
      ],
    }));
  },
};
`;

/** A same-session refresh (F5): OpenCode's own invalidate and sync, as a stale event does. */
const SESSION_REFRESH_PLUGIN = `export default {
  id: "verify.v14.sessionRefresh",
  setup(ctx) {
    const msg = ctx.data.session.message;
    return ctx.keymap.layer(() => ({
      mode: "global",
      commands: [
        {
          bind: "f5",
          title: "Verify: refresh the session",
          run: () => {
            msg.invalidate("ses_fixture");
            void msg.sync("ses_fixture").catch(() => {});
          },
        },
      ],
    }));
  },
};
`;

const itemBytes = (item: Record<string, unknown>): number => Buffer.byteLength(JSON.stringify(item), "utf8");
const servedRows = (trace: readonly AppTrace[]): AppTrace[] =>
  trace.filter((event) => event.kind === "page-served" && event.status === 200 && Number(event.rows) > 0);
const answeredPageReads = (log: string): number =>
  completeLines(log).filter((line) => line.startsWith("fixture-read-page ")).length;

/**
 * V7 cancellation and reload, on the compiled app: one source read fits only the newest 25
 * messages, so the first older page of 20 must read the source, which holds each read 1.5 s. The reader cancels that held read (no page is answered or drawn, the copy does not
 * grow), then closes while a second one is held (the copy drops and stays empty past the
 * hold), and a reopened session starts a fresh copy equal to the first open's.
 */
export async function runCompiledV7CancelAndReload(
  app: Executable,
  gateway: Executable,
  outputDir: string,
): Promise<{ readonly outcomes: readonly string[]; readonly counters: Record<string, string> }> {
  const temporary = allocateRuntimeDir(outputDir, "v7c-");
  const evidence = join(outputDir, "compiled-v7-cancel");
  mkdirSync(evidence, { recursive: true, mode: 0o700 });
  const items = Array.from({ length: 60 }, (_, index) => userItem(index + 1, `Message ${index + 1}`));
  // One source read fits the newest 25 items: the open sends 20 and keeps 5 in the copy, and
  // the first older page needs those 5 plus a new source read.
  const newest = items.slice(-25);
  const pageBytes = newest.reduce((sum, item) => sum + itemBytes(item), 0) + Math.floor(itemBytes(items[34] ?? {}) / 2);
  const fixture = join(temporary, "v7-cancel.json");
  writeFixture(fixture, items, { timing: { pageReadDelayMs: 1_500 } });
  const reader = writeFaultPlugin(join(temporary, "v7-reader-cancel"), READER_CANCEL_PLUGIN);
  let terminal: TerminalHarness | undefined;
  let running: CompiledGateway | undefined;
  const outcomes: string[] = [];
  try {
    running = await launchGateway(gateway, temporary, evidence, "v7c", fixture, ["--page-bytes", String(pageBytes)]);
    const live = running;
    const held = (slots: bigint) => async (): Promise<true | undefined> =>
      (await live.stats()).activeSlots === slots ? true : undefined;
    terminal = new TerminalHarness(app, temporary, join(evidence, "terminal"));
    const pane = terminal.launch("v7c", live.socket, ["--extra-plugin", reader]);
    await terminal.visible(pane, "v7c-open", "Message 60");
    await until("open page read", (): true | undefined => (pageDispatches(live.log).length === 1 ? true : undefined));
    await untilCounted("open settled", held(0n));
    const opened = await live.stats();
    const answeredAtOpen = answeredPageReads(live.log);
    const rowsAtOpen = servedRows(appTrace(pane)).length;
    must(opened.copyBytesCurrent > 0n && opened.sessionsCached === 1n, "V7 cancel: the open left no session copy");

    terminal.sendKeys(pane, "F5");
    await untilCounted("older read held at the source", held(1n));
    must(
      pageDispatches(live.log).at(-1)?.includes("selector=OlderThan") === true,
      `V7 cancel: the held read is not an older page: ${pageDispatches(live.log).at(-1)}`,
    );
    terminal.sendKeys(pane, "F6");
    const cancelled = await untilCounted("older read cancelled", async () => {
      const stats = await live.stats();
      return stats.sourceCancelsTotal === 1n && stats.activeSlots === 0n ? stats : undefined;
    });
    // Past the source's hold: a read that was only abandoned, not cancelled, would answer now.
    await Bun.sleep(2_000);
    const afterCancel = await live.stats();
    must(
      completeLines(live.log).filter((line) => line.includes("fixture-read-cancelled kind=page")).length === 1,
      "V7 cancel: expected exactly one cancelled source page read",
    );
    must(answeredPageReads(live.log) === answeredAtOpen, "V7 cancel: the cancelled read still answered a page");
    must(servedRows(appTrace(pane)).length === rowsAtOpen, "V7 cancel: a page was served to the screen after the cancel");
    must(
      afterCancel.copyBytesCurrent === opened.copyBytesCurrent && afterCancel.activeSlots === 0n,
      `V7 cancel: the copy changed (${opened.copyBytesCurrent} -> ${afterCancel.copyBytesCurrent}) or a slot stayed held`,
    );
    must(terminal.screen(pane).includes("Message 60"), "V7 cancel: the transcript lost its newest message");
    outcomes.push(
      `V7 compiled cancel: cancelling the held older page read cancelled its source read (sourceCancelsTotal=${cancelled.sourceCancelsTotal}, activeSlots=0); no page answered or served, copy unchanged at ${afterCancel.copyBytesCurrent} bytes`,
    );

    // The reader's cursor survives the cancel: the same older page loads on retry.
    const cancelledAt = pageDispatches(live.log).at(-1) ?? "";
    terminal.sendKeys(pane, "F5");
    const retried = await until("retried older page served", (): AppTrace | undefined =>
      servedRows(appTrace(pane)).at(rowsAtOpen),
    );
    const retryRead = pageDispatches(live.log).at(-1) ?? "";
    must(
      Number(retried.rows) === 20 && retryRead !== cancelledAt && retryRead.replace(/request=\S+ /, "") === cancelledAt.replace(/request=\S+ /, ""),
      `V7 retry: expected the cancelled older page again (${cancelledAt}), got ${retryRead} serving ${String(retried.rows)} rows`,
    );
    outcomes.push(`V7 compiled retry: after the cancel the same cursor read the same older page again and served it (${String(retried.rows)} messages)`);

    await untilCounted("retry settled", held(0n));
    const answeredBeforeClose = answeredPageReads(live.log);
    terminal.sendKeys(pane, "F5");
    await untilCounted("next older read held", held(1n));
    await terminal.detach(pane);
    await untilCounted("copy dropped on close", async () => ((await live.stats()).copyBytesCurrent === 0n ? true : undefined));
    await Bun.sleep(2_000);
    const closed = await live.stats();
    must(
      closed.copyBytesCurrent === 0n && closed.sessionsCached === 0n && closed.activeSlots === 0n,
      `V7 close: a read completing after the close refilled the copy (${closed.copyBytesCurrent} bytes, ${closed.sessionsCached} sessions)`,
    );
    must(answeredPageReads(live.log) === answeredBeforeClose, "V7 close: the read held at the close still answered a page");
    outcomes.push(
      `V7 compiled close: closing with an older read held dropped the copy (copyBytesCurrent=0, sessionsCached=0) and it stayed empty past the hold (sourceCancelsTotal=${closed.sourceCancelsTotal})`,
    );

    const dispatchesBeforeReload = pageDispatches(live.log).length;
    const pane2: Terminal = terminal.launch("v7c-reload", live.socket);
    await terminal.visible(pane2, "v7c-reloaded", "Message 60");
    await untilCounted("reload settled", async () => {
      const stats = await live.stats();
      return stats.activeSlots === 0n && stats.copyBytesCurrent > 0n ? true : undefined;
    });
    const reloaded = await live.stats();
    const reloadReads = pageDispatches(live.log).slice(dispatchesBeforeReload);
    must(
      reloadReads.length === 1 && reloadReads[0]?.includes("selector=Newest messages=20") === true,
      `V7 reload: expected one fresh newest-20 page, got ${reloadReads.join(" | ")}`,
    );
    must(
      reloaded.pageRequestsTotal === closed.pageRequestsTotal + 1n &&
        reloaded.copyBytesCurrent === opened.copyBytesCurrent &&
        reloaded.sessionsCached === 1n,
      `V7 reload: copy accounting is not fresh (pages ${closed.pageRequestsTotal}->${reloaded.pageRequestsTotal}, copy ${reloaded.copyBytesCurrent} vs first open ${opened.copyBytesCurrent})`,
    );
    await terminal.detach(pane2);
    const end = await untilCounted("copy dropped after reload", async () => {
      const stats = await live.stats();
      return stats.copyBytesCurrent === 0n ? stats : undefined;
    });
    outcomes.push(
      `V7 compiled reload: reopening the closed session read one fresh newest-20 page and rebuilt the copy at ${reloaded.copyBytesCurrent} bytes (equal to the first open), dropped again on close`,
    );
    return { outcomes, counters: Object.fromEntries(Object.entries(end).map(([key, value]) => [key, String(value)])) };
  } finally {
    try {
      terminal?.stop();
    } finally {
      if (running) await stopProcess(running.process);
      rmSync(temporary, { recursive: true, force: true });
    }
  }
}

/** OpenCode's own timeline jump onto `text`; landed = a transcript row with both dialogs closed. */
async function jumpWithTimeline(terminal: TerminalHarness, pane: Terminal, label: string, filter: string, row: string): Promise<void> {
  terminal.sendKeys(pane, "-l", "/timeline");
  await Bun.sleep(200);
  terminal.sendKeys(pane, "Enter");
  await terminal.visible(pane, `${label}-timeline`, "Search timeline");
  terminal.sendKeys(pane, "-l", filter);
  await Bun.sleep(400);
  terminal.sendKeys(pane, "Enter");
  await terminal.visible(pane, `${label}-actions`, "Message Actions", "Jump to view message in session");
  terminal.sendKeys(pane, "Enter");
  try {
    await until(`${label}-landed`, (): true | undefined => {
      const screen = terminal.screen(pane);
      return screen.includes(row) && !screen.includes("Search timeline") && !screen.includes("Message Actions") ? true : undefined;
    });
  } finally {
    terminal.save(`${pane.name}-${label}-landed.txt`, terminal.screen(pane));
  }
}

/**
 * V14 refresh racing a search-open, on the compiled app, with every source read held 500 ms:
 * a same-session refresh in flight while ctrl+e reads the hit's context (the context never
 * reaches the transcript), in flight when ctrl+o arms the open (the refresh gets an ordinary
 * page; the plugin's own load gets the one bounded response and the timeline jump lands), and
 * started while the plugin's claimed load is still reading (the refresh never takes the
 * bounded response and the timeline settles on one clean newest page).
 */
export async function runCompiledV14RefreshRace(
  app: Executable,
  gateway: Executable,
  outputDir: string,
): Promise<{ readonly outcomes: readonly string[] }> {
  const temporary = allocateRuntimeDir(outputDir, "v14r-");
  const evidence = join(outputDir, "compiled-v14-race");
  mkdirSync(evidence, { recursive: true, mode: 0o700 });
  const fixture = join(temporary, "v14-race.json");
  const text = (place: number): string => (place === 101 ? "target alpha shallow enough" : `Message ${place}`);
  writeFixture(fixture, Array.from({ length: 700 }, (_, index) => userItem(index + 1, text(index + 1))), {
    timing: { pageReadDelayMs: 500 },
  });
  const refresher = writeFaultPlugin(join(temporary, "v14-session-refresh"), SESSION_REFRESH_PLUGIN);
  let terminal: TerminalHarness | undefined;
  let running: CompiledGateway | undefined;
  const outcomes: string[] = [];
  try {
    running = await launchGateway(gateway, temporary, evidence, "v14r", fixture);
    const live = running;
    const harness = new TerminalHarness(app, temporary, join(evidence, "terminal"));
    terminal = harness;
    const pane = harness.launch("v14r", live.socket, ["--extra-plugin", refresher]);
    await harness.visible(pane, "v14r-open", "Message 700");
    await untilCounted("open settled", async () => ((await live.stats()).activeSlots === 0n ? true : undefined));
    const openSearch = async (label: string): Promise<void> => {
      harness.sendKeys(pane, "C-p");
      await Bun.sleep(250);
      harness.sendKeys(pane, "-l", "Search sessions");
      await harness.visible(pane, `${label}-palette`, "Switchboard: Search sessions");
      harness.sendKeys(pane, "Enter");
      await harness.visible(pane, `${label}-page`, "Switchboard Session Search");
    };
    const refreshHeld = async (label: string): Promise<number> => {
      const before = pageDispatches(live.log).length;
      harness.sendKeys(pane, "F5");
      await untilCounted(label, async () => ((await live.stats()).activeSlots >= 1n ? true : undefined));
      must(
        pageDispatches(live.log).slice(before).some((line) => line.includes("selector=Newest messages=")),
        `${label}: the refresh did not read an ordinary newest page`,
      );
      return before;
    };
    const servedCount = (): number => servedRows(appTrace(pane)).length;
    await openSearch("v14r-search");
    harness.sendKeys(pane, "-l", "target alpha");
    await harness.visible(pane, "v14r-hit", "> 1. [600 deep] target alpha shallow enough — ctrl+o open");

    // 1. ctrl+e while a refresh is held: the context comes from an around page, never the transcript.
    const servedBeforeContext = servedCount();
    const contextFrom = await refreshHeld("refresh held before ctrl+e");
    harness.sendKeys(pane, "C-e");
    await harness.visible(pane, "v14r-context", "» user: target alpha shallow enough");
    await untilCounted("context race settled", async () => ((await live.stats()).activeSlots === 0n ? true : undefined));
    const contextReads = pageDispatches(live.log).slice(contextFrom);
    must(
      contextReads.filter((line) => line.includes("selector=Around")).length === 1 &&
        contextReads.filter((line) => line.includes("selector=Newest messages=")).length === 1 &&
        !contextReads.some((line) => line.includes("selector=NewestThroughHit")),
      `V14 race ctrl+e: expected one around read beside one refresh, got ${contextReads.join(" | ")}`,
    );
    must(servedCount() === servedBeforeContext + 1, "V14 race ctrl+e: the context read reached the transcript");
    outcomes.push(
      "V14 compiled race (ctrl+e): a same-session refresh held at the source while ctrl+e read the hit's context; the around page drew in the search page only and the transcript took just the refresh's ordinary page",
    );

    // 2. ctrl+o while a refresh is held: the refresh began first and cannot claim the arm.
    const openFrom = await refreshHeld("refresh held before ctrl+o");
    harness.sendKeys(pane, "C-o");
    await until("bounded first response", (): true | undefined =>
      pageDispatches(live.log).some((line) => line.includes("selector=NewestThroughHit") && line.includes("messages=600"))
        ? true
        : undefined,
    );
    // Ten source reads of 64 items, each held 500 ms, before the bounded page is served.
    await until(
      "bounded page served",
      (): true | undefined => (servedRows(appTrace(pane)).some((event) => Number(event.rows) === 600) ? true : undefined),
      15_000,
    );
    await harness.visible(pane, "v14r-transcript", "Message 700");
    const openReads = pageDispatches(live.log).slice(openFrom);
    const through = openReads.findIndex((line) => line.includes("selector=NewestThroughHit"));
    must(
      openReads[0]?.includes("selector=Newest messages=") === true &&
        through > 0 &&
        openReads.filter((line) => line.includes("selector=NewestThroughHit")).length === 1,
      `V14 race ctrl+o: expected the refresh's ordinary page, then one bounded response, got ${openReads.join(" | ")}`,
    );
    const armed = appTrace(pane).filter((event) => event.kind === "search-open-armed" && event.outcome === "armed");
    must(armed.length === 1 && armed[0]?.depthAtCut === 600, `V14 race ctrl+o: arms ${JSON.stringify(armed)}`);
    const lastServed = servedRows(appTrace(pane)).at(-1);
    must(Number(lastServed?.rows) === 600, `V14 race ctrl+o: the transcript's last page is not the bounded one: ${JSON.stringify(lastServed)}`);
    await jumpWithTimeline(harness, pane, "v14r-open", "target alpha shallow", "┃  target alpha shallow enough");
    outcomes.push(
      "V14 compiled race (ctrl+o): a refresh held when ctrl+o armed the open got an ordinary page; the plugin's own load got the one bounded response (600 messages, committed last) and OpenCode's timeline jump landed on the hit",
    );

    // 3. A refresh started while the plugin's claimed load is still reading the bounded response.
    await openSearch("v14r-again");
    await harness.visible(pane, "v14r-again-hit", "> 1. [600 deep] target alpha shallow enough");
    const againFrom = pageDispatches(live.log).length;
    harness.sendKeys(pane, "C-o");
    await until("second bounded response under way", (): true | undefined =>
      pageDispatches(live.log).slice(againFrom).some((line) => line.includes("selector=NewestThroughHit")) ? true : undefined,
    );
    harness.sendKeys(pane, "F5");
    await until("refresh after the claimed load", (): true | undefined => {
      const reads = pageDispatches(live.log).slice(againFrom);
      const at = reads.findIndex((line) => line.includes("selector=NewestThroughHit"));
      return reads.slice(at + 1).some((line) => line.includes("selector=Newest messages=")) ? true : undefined;
    });
    try {
      await until(
        "the refresh served after the second bounded page",
        (): true | undefined => {
          const served = servedRows(appTrace(pane));
          const bounded = served.map((event) => Number(event.rows) === 600).lastIndexOf(true);
          const boundedCount = served.filter((event) => Number(event.rows) === 600).length;
          return boundedCount === 2 && bounded < served.length - 1 ? true : undefined;
        },
        20_000,
      );
    } finally {
      harness.save("v14r-race-served.json", JSON.stringify(servedRows(appTrace(pane)), null, 2));
    }
    await untilCounted("race settled", async () => ((await live.stats()).activeSlots === 0n ? true : undefined));
    await Bun.sleep(500);
    const againReads = pageDispatches(live.log).slice(againFrom);
    must(
      againReads.filter((line) => line.includes("selector=NewestThroughHit")).length === 1 &&
        againReads.at(-1)?.includes("selector=Newest messages=") === true,
      `V14 race during load: the refresh took the bounded response or read twice: ${againReads.join(" | ")}`,
    );
    const finalServed = servedRows(appTrace(pane)).at(-1);
    must(
      finalServed !== undefined && Number(finalServed.rows) < 600,
      `V14 race during load: the refresh's ordinary page did not commit last: ${JSON.stringify(finalServed)}`,
    );
    // The earlier jump left the view scrolled up; OpenCode's own End returns to the latest row.
    harness.sendKeys(pane, "End");
    const screen = await harness.visible(pane, "v14r-settled", "Message 700");
    const shown = [...screen.matchAll(/Message (\d+)/g)].map((match) => Number(match[1]));
    must(
      shown.length >= 3 && shown.at(-1) === 700 && shown.every((place, index) => index === 0 || place === (shown[index - 1] ?? 0) + 1),
      `V14 race during load: the settled timeline is not one contiguous newest run: ${shown.join(", ")}`,
    );
    outcomes.push(
      `V14 compiled race (refresh during the open's load): the claimed load alone read the bounded response; the later refresh read an ordinary page, committed last (${String(finalServed.rows)} rows) and left one clean newest timeline`,
    );
    await harness.detach(pane);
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
