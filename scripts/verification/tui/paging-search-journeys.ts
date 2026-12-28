// gw/DEL-07 on the signed native UI: V7 paging answered from the gateway's bounded copy, and
// V14 search with its 600-message bound. Requests and memory are read from gateway_stats, and
// rows from terminal cells.
import {
  deepSearchFixture,
  depth600Needle,
  depth601Needle,
  fixtureOf,
  groupedHistoryFixture,
  middleNeedle,
  middleNumber,
  numberAtDepth,
  numberedHistory,
  unloadedChangesFixture,
  unloadedNumbers,
  unloadedUpdate,
} from "./closure-fixtures.ts";
import {
  adopted,
  assertUnbroken,
  messageNumbers,
  OutcomeMismatch,
  type Scenario,
} from "./journey-case-recorder.ts";
import { trimLabel } from "./native-tui-harness.ts";
import type { JourneyRig, NativeScreen } from "./native-journey-rig.ts";
import { openFixture, primaryTitle, secondTitle } from "./stage1-journeys.ts";

const search = "Search sessions";
const secondReply = "Daily fixture assistant reply";

/** Pages up until the wanted message shows. Every frame on the way must be unbroken. */
async function pageUpTo(screen: NativeScreen, wanted: number): Promise<ReadonlyMap<number, string>> {
  const lines = new Map<number, string>();
  for (let page = 0; page < 40; page++) {
    const raw = await screen.settle(`up-${page}`, 120);
    const numbers = messageNumbers(raw);
    assertUnbroken(numbers, `page up ${page}`);
    for (const line of raw.split("\n")) {
      const number = /Message #(\d+)/.exec(line)?.[1];
      if (number) lines.set(Number(number), line.trim());
    }
    if (numbers.includes(wanted)) return lines;
    screen.send("PageUp");
  }
  const top = messageNumbers(screen.raw())[0];
  throw new OutcomeMismatch(`paging up stops at #${top}, and #${wanted} is never drawn`);
}

const sourceReads = (log: string): number => (log.match(/fixture-read-page id=/g) ?? []).length;

export const newestPage: Scenario = {
  name: "newest-page",
  outcomes: {
    "V7.newest-only": "Opening asks once for the newest page; no other history is read",
    "V7.page-size": "That one request is for the newest sixty messages",
    "V7.older-on-scroll": "Scrolling to the top asks for older pages one after another, in order",
    "V7.copy-dropped": "Closing a session discards its copy and the memory counter falls back",
  },
  async run(rig, cases) {
    const screen = await openFixture(rig, fixtureOf(numberedHistory(520)));
    await screen.visible("newest", "Message #520 ");
    await cases.check("V7.newest-only", async () => {
      await screen.settle("open-settled", 800);
      const { pageRequestsTotal, sourceReadsTotal, copyBytesPeak } = await rig.counters();
      adopted(pageRequestsTotal === 1, `${pageRequestsTotal} page requests`);
      adopted(sourceReadsTotal === 1, `${sourceReadsTotal} source reads`);
      const all = Buffer.byteLength(JSON.stringify(numberedHistory(520)));
      adopted(copyBytesPeak < all / 4, `the copy peaked at ${copyBytesPeak} of ${all} bytes`);
    });
    await cases.check("V7.page-size", () => {
      const asked = /selector=Newest messages=(\d+)/.exec(rig.gatewayLog())?.[1];
      adopted(asked === "60", `the screen asked for ${asked} messages`);
    });
    await cases.check("V7.older-on-scroll", async () => {
      await pageUpTo(screen, 390);
      const { pageRequestsTotal } = await rig.counters();
      adopted(pageRequestsTotal === 3, `${pageRequestsTotal} page requests to reach #390`);
      const pins = rig.gatewayLog().match(/selector=OlderThan \{ pin_id: "[^"]+", before: \w+\(\d+\) \} messages/g);
      adopted(new Set(pins).size === 2, "an older page was asked for twice");
    });
    await cases.check("V7.copy-dropped", async () => {
      const held = (await rig.counters()).copyBytesCurrent;
      adopted(held > 0, "no copy was held while the session was open");
      await screen.pickSession(secondTitle);
      await screen.visible("second", secondReply);
      const after = await rig.countersWhen(
        "copy dropped",
        ({ copyBytesCurrent }) => copyBytesCurrent < held,
      );
      adopted(after.copyBytesCurrent < 4096, `${after.copyBytesCurrent} bytes still held`);
    });
    await screen.exitCleanly();
  },
};

export const oldestJump: Scenario = {
  name: "oldest-jump",
  outcomes: {
    "V7.jump-to-oldest": "After Home, the messages on screen are in order, oldest first",
  },
  async run(rig, cases) {
    const screen = await openFixture(rig, fixtureOf(numberedHistory(200)));
    await screen.visible("newest", "Message #200 ");
    await cases.check("V7.jump-to-oldest", async () => {
      screen.send("Home");
      await rig.logged("second page", 0, /fixture-read-page id=2 /);
      const numbers = messageNumbers(await screen.settle("home", 600));
      await rig.capture(screen, "oldest-jump");
      assertUnbroken(numbers, "after Home");
      adopted(numbers[0] === 1, `Home stopped at #${numbers[0]}`);
    });
    await screen.exitCleanly();
  },
};

export const unloadedChanges: Scenario = {
  name: "unloaded-changes",
  outcomes: {
    "V7.unloaded-kept-or-reread":
      "Updates to items the screen has not loaded are kept or their range is read again",
    "V7.unloaded-drawn": "When those items are loaded, each shows its newest state, once",
  },
  async run(rig, cases) {
    const count = 100;
    const limit = ["--unloaded-changes", "2"];
    const screen = await openFixture(rig, unloadedChangesFixture(count), limit);
    await screen.visible("newest", `Message #${count} `);
    await cases.check("V7.unloaded-kept-or-reread", async () => {
      await rig.publish();
      await screen.visible("live", `Message #${count + 1} `);
      const { unloadedChangesCurrent, dirtyRangesMarkedTotal } = await rig.counters();
      adopted(
        unloadedChangesCurrent <= 2 && dirtyRangesMarkedTotal > 0,
        `${unloadedChangesCurrent} kept, ${dirtyRangesMarkedTotal} ranges marked`,
      );
    });
    await cases.check("V7.unloaded-drawn", async () => {
      const lines = await pageUpTo(screen, 1);
      const stale = unloadedNumbers.filter((number) => !lines.get(number)?.includes(unloadedUpdate));
      adopted(!stale.length, `old text shows for ${stale.map((number) => "#" + number).join(", ")}`);
    });
    await screen.exitCleanly();
  },
};

export const groupedPages: Scenario = {
  name: "grouped-short-pages",
  outcomes: {
    "V7.grouped-whole": "A message of three items on two item pages is drawn whole, once",
    "V7.short-pages": "A page cut short by the byte limit is continued from its cursor",
  },
  async run(rig, cases) {
    const count = 60;
    const small = ["--page-bytes", "4096"];
    const screen = await openFixture(rig, groupedHistoryFixture(count), small);
    await screen.visible("newest", `Message #${count} `, `check-second-${count}`);
    await cases.check("V7.grouped-whole", async () => {
      const seen = new Map<number, number>();
      for (let page = 0; page < 90 && !seen.has(1); page++) {
        const raw = await screen.settle(`grouped-${page}`, 120);
        const numbers = messageNumbers(raw);
        assertUnbroken(numbers, `page up ${page}`);
        for (const number of numbers) {
          const text = new RegExp(`Message #${number} [^#]*`).exec(screen.flat())?.[0] ?? "";
          const parts = text.match(/check-(first|second)-\d+/g) ?? [];
          // The newest message on a frame may run off its end.
          if (number !== numbers.at(-1) && number % 2 === 0)
            adopted(
              parts.join() === `check-first-${number},check-second-${number}`,
              `#${number} shows [${parts.join(", ")}]`,
            );
          seen.set(number, parts.length);
        }
        screen.send("PageUp");
      }
      adopted(seen.size === count, `${seen.size} of ${count} messages were drawn`);
    });
    await cases.check("V7.short-pages", async () => {
      const log = rig.gatewayLog();
      const cursors = Array.from(
        log.matchAll(/fixture-read-page id=\d+ selector=OlderThan \{ [^}]*before: \w+\((\d+)\)/g),
        ([, before]) => Number(before),
      );
      const falling = cursors.every((before, index) => before < (cursors[index - 1] ?? Infinity));
      adopted(cursors.length > 3 && falling, `read cursors ${cursors.join(", ")}`);
      const { sourceReadsTotal } = await rig.counters();
      adopted(sourceReadsTotal === sourceReads(log), "the counter and the source disagree");
    });
    await screen.exitCleanly();
  },
};

export const abandonedPage: Scenario = {
  name: "abandoned-page",
  outcomes: {
    "V7.cancelled-read": "Leaving during a page read cancels it at the gateway and the source",
    "V7.retried-whole": "Coming back asks again and draws the whole newest page",
  },
  async run(rig, cases) {
    const slow = groupedHistoryFixture(40, 2500);
    const screen = await openFixture(rig, slow);
    await cases.check("V7.cancelled-read", async () => {
      await rig.logged("page asked for", 0, /tool=session_read_page/);
      const offset = rig.gatewayLog().length;
      await screen.pickSession(secondTitle);
      await screen.visible("second", secondReply);
      const ended = await rig.logged(
        "first read ended",
        offset,
        /fixture-read-cancelled kind=page|fixture-read-page id=1 .*returned=(?!1 )\d+/,
      );
      adopted(ended[0].includes("cancelled"), "the abandoned read ran to its end, uncancelled");
    });
    await cases.check("V7.retried-whole", async () => {
      await screen.pickSession(primaryTitle);
      await screen.visible("returned", "Message #40 ", "check-second-40");
      assertUnbroken(messageNumbers(await screen.settle("returned-settled")), "after returning");
    });
    await screen.exitCleanly();
  },
};

async function findHit(screen: NativeScreen, words: string, hit: number): Promise<void> {
  screen.send("-l", "/search", "Enter");
  await screen.visible("search", search);
  // The page keeps its last words and results, so a repeat needs no typing.
  if (!screen.flat().includes(`> Message #${hit} `)) {
    screen.send("-l", words);
    await screen.visible("query", words, "Enter to search");
    screen.send("Enter");
  }
  await screen.visible("hit", search, `> Message #${hit} `);
  await screen.gone("search-done", "Searching...");
}

async function openDeep(rig: JourneyRig, pageReadDelayMs?: number): Promise<NativeScreen> {
  const screen = await openFixture(rig, deepSearchFixture(pageReadDelayMs));
  await screen.visible("newest", "Message #620 ");
  return screen;
}

export const editedSearch: Scenario = {
  name: "edited-search",
  outcomes: {
    "V14.newer-results": 'After "build" then "builds", the results for "builds" fill the page',
    "V14.first-cancelled": 'Searching for "builds" cancels the search for "build"',
  },
  async run(rig, cases) {
    const screen = await openDeep(rig);
    screen.send("-l", "/search", "Enter");
    await screen.visible("search", search);
    screen.send("-l", "build");
    await screen.visible("query", "Enter to search");
    screen.send("Enter");
    await screen.visible("searching", "Searching...");
    const answered = /fixture-read-search id=\d+ word_bytes=5 /;
    await cases.check("V14.newer-results", async () => {
      screen.send("-l", "s");
      await screen.visible("edited", "builds", "Enter to search");
      screen.send("Enter");
      await screen.visible("newer-results", "> Message #610 says the builds are green.");
      adopted(!answered.test(rig.gatewayLog()), "the first search had already answered");
    });
    await cases.check("V14.first-cancelled", async () => {
      const ended = await rig.logged(
        "first search ended",
        0,
        /fixture-read-cancelled kind=search|fixture-read-search id=\d+ word_bytes=5 /,
      );
      const raw = await screen.settle("late-answer");
      adopted(raw.includes("> Message #610 says") && !raw.includes("> Message #612"), "late results show");
      adopted(ended[0].includes("cancelled"), "the first search ran to its end, uncancelled");
    });
    screen.send("Escape");
    await screen.gone("search-closed", search);
    await screen.exitCleanly();
  },
};

/** The opened hit is in the upper half, with the messages after it below. */
function assertAnchored(raw: string, hit: number): void {
  const numbers = messageNumbers(raw);
  assertUnbroken(numbers, `around #${hit}`);
  const row = raw.split("\n").findIndex((line) => line.includes(`Message #${hit} `));
  adopted(row >= 0 && row < 18, `the hit is on row ${row}`);
  adopted(raw.includes(trimLabel), `"${trimLabel}" is not offered`);
}

export const hitInContext: Scenario = {
  name: "hit-in-context",
  outcomes: {
    "V14.around": "A picked hit is shown with the messages around it",
    "V14.reload-tail": "Reload live tail returns to the newest messages",
  },
  async run(rig, cases) {
    const screen = await openDeep(rig);
    await findHit(screen, middleNeedle, middleNumber);
    await cases.check("V14.around", async () => {
      screen.send("Enter");
      await screen.visible("around", `carries ${middleNeedle}.`, trimLabel);
      const raw = await screen.settle("around-settled");
      assertAnchored(raw, middleNumber);
      adopted((messageNumbers(raw)[0] ?? middleNumber) < middleNumber, "nothing before the hit");
      await rig.capture(screen, "hit-in-context");
    });
    await cases.check("V14.reload-tail", async () => {
      screen.send("-l", "/search", "Enter");
      await screen.visible("search-again", search, trimLabel);
      screen.tap("Reload live tail");
      await screen.gone("reloading", trimLabel);
      screen.send("Escape");
      await screen.visible("tail", "Message #620 ");
      assertUnbroken(messageNumbers(await screen.settle("tail-settled")), "after reload");
    });
    await screen.exitCleanly();
  },
};

export const depthBound: Scenario = {
  name: "depth-600",
  outcomes: {
    "V14.depth-600": "A hit 600 messages from the newest opens in the transcript, on the hit",
    "V14.open-races-reload":
      "Live text and a tail reload during a deep open leave one ordered view, then the live tail",
  },
  async run(rig, cases) {
    const screen = await openDeep(rig, 120);
    const hit = numberAtDepth(600);
    await cases.check("V14.depth-600", async () => {
      await findHit(screen, depth600Needle, hit);
      screen.tap("Open through latest");
      await screen.visible("opened", `carries ${depth600Needle}.`, trimLabel);
      assertAnchored(await screen.settle("opened-settled"), hit);
      await rig.capture(screen, "depth-600");
    });
    await cases.check("V14.open-races-reload", async () => {
      await findHit(screen, depth600Needle, hit);
      const offset = rig.gatewayLog().length;
      screen.tap("Open through latest");
      await rig.logged("deep open under way", offset, /selector=NewestThroughHit/);
      await screen.gone("open-chosen", search);
      await rig.publish();
      screen.send("-l", "/search", "Enter");
      await screen.visible("search-during-open", search);
      screen.tap("Reload live tail");
      screen.send("Escape");
      await screen.gone("search-closed", search);
      await rig.countersWhen("reads done", ({ activeSlots }) => activeSlots === 0);
      const raw = await screen.settle("race-settled", 900);
      assertUnbroken(messageNumbers(raw), "after the race");
      if (raw.includes(trimLabel)) {
        screen.send("-l", "/search", "Enter");
        await screen.visible("search-after-race", search);
        screen.tap("Reload live tail");
        await screen.gone("race-reloading", trimLabel);
        screen.send("Escape");
      }
      await screen.visible("race-tail", "Message #621 arrives live.");
      assertUnbroken(messageNumbers(await screen.settle("race-tail-settled")), "at the tail");
    });
    await screen.exitCleanly();
  },
};

export const beyondBound: Scenario = {
  name: "depth-601",
  outcomes: {
    "V14.depth-601": "A hit 601 messages from the newest is not opened: the UI says it is too deep",
    "V14.after-refusal": "After the refusal the transcript is still there, or Reload live tail brings it back",
  },
  async run(rig, cases) {
    const screen = await openDeep(rig);
    await findHit(screen, depth601Needle, numberAtDepth(601));
    await cases.check("V14.depth-601", async () => {
      adopted(!screen.raw().includes("Open through latest"), "too-deep action is still offered");
      const raw = await screen.settle("depth-601", 1500);
      await rig.capture(screen, "depth-601");
      const reads = sourceReads(rig.gatewayLog()) - 1;
      const numbers = messageNumbers(raw);
      adopted(
        /too deep|too far|600/i.test(raw),
        `no reason on screen, ${numbers.length} messages drawn, ${reads} source pages read`,
      );
    });
    await cases.check("V14.after-refusal", async () => {
      // The dialog keeps its hit and the reason until the reader closes it.
      if (screen.raw().includes(search)) {
        screen.send("Escape");
        await screen.gone("refusal-closed", search);
      }
      if (messageNumbers(screen.raw()).at(-1) === 620) return;
      screen.send("-l", "/search", "Enter");
      await screen.visible("search-again", search);
      const offset = rig.gatewayLog().length;
      screen.tap("Reload live tail");
      const reread = /fixture-read-page id=\d+ selector=Newest /;
      const asked = await rig.logged("tail reload", offset, reread).then(
        () => true,
        () => false,
      );
      screen.send("Escape");
      await screen.gone("search-closed", search);
      const numbers = messageNumbers(await screen.settle("after-tail-reload"));
      const request = asked ? "read the newest page" : "asked the gateway for nothing";
      adopted(
        numbers.at(-1) === 620,
        `Reload live tail ${request}, and the screen shows ${numbers.length} messages`,
      );
    });
    await screen.exitCleanly();
  },
};

export const pagingSearchScenarios: readonly Scenario[] = [
  newestPage,
  oldestJump,
  unloadedChanges,
  groupedPages,
  abandonedPage,
  editedSearch,
  hitInContext,
  depthBound,
  beyondBound,
];
