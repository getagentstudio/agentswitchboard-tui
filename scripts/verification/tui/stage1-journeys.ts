import { commands } from "./command-titles.ts";
// Stage 1 on the signed native UI: recorded turns (V1, V3), whole items and refusals (V4),
// live text racing pages (V10, V12), and what a person sees when history or the gateway goes
// away (V10, V11). Outcomes are the design rows' own, narrowed by Lead rulings L4 and L5.
import { addPage } from "./approval-dialog-rows.ts";
import {
  assistantItem,
  fixtureOf,
  largeItemEnd,
  largeItemFixture,
  largeItemStart,
  messageBody,
  numberedHistory,
} from "./closure-fixtures.ts";
import {
  adopted,
  assertUnbroken,
  messageNumbers,
  type Scenario,
} from "./journey-case-recorder.ts";
import { pickerTitle, type JourneyRig, type NativeScreen } from "./native-journey-rig.ts";
import { flatten } from "./slice3-command-driver.ts";
import { gridLines, snapshotGrid } from "./wterm-terminal-core.ts";

export const primaryTitle = "Daily fixture";
export const secondTitle = "Second daily session";
/** The endpoint scope lets the UI reach both sessions. The daily fixture supplies the list. */
export const twoSessions = ["--endpoint-scope", "--daily-use-fixture"] as const;
export const linkBanner = "Connection lost. Coming back by itself.";

export function checkLostFrame(raw: string): void {
  const text = flatten(raw);
  adopted(text.includes(linkBanner), "missing connection notice");
  adopted(!/Session failed|The live link to this session was lost|Interrupt turn|\bReady\b|\bRunning\b/.test(text), "connection loss invented an outcome");
}
const secondReply = "Daily fixture assistant reply";
const replacement = "Fixture history from replacement snapshot";

export async function openFixture(
  rig: JourneyRig,
  fixture: unknown,
  extra: readonly string[] = [],
): Promise<NativeScreen> {
  const file = rig.writeFixture("fixture.json", fixture);
  await rig.startGateway(["--fixture-file", file, ...extra, ...twoSessions]);
  const screen = await rig.openScreen();
  await screen.visible("startup", pickerTitle.replace(/\s+/g, " "), primaryTitle, secondTitle);
  await screen.pickSession(primaryTitle);
  return screen;
}

/** The three plan entries drawn alike say nothing about which one is in progress. */
function planEntryLooks(screen: NativeScreen, entries: readonly string[]): readonly string[] {
  const { core } = screen.pty;
  if (!core) return [];
  const grid = snapshotGrid(core);
  const lines = gridLines(grid);
  return entries.map((entry) => {
    const row = lines.findIndex((line) => line.includes(entry));
    const cell = grid.cells[row]?.[lines[row]?.indexOf(entry) ?? 0];
    const around = (lines[row] ?? "").replace(entry, "").trim();
    // The drawn colour is in fgRgb. fg only says that a direct colour is used.
    return JSON.stringify([around, cell?.fg, cell?.fgRgb, cell?.bg, cell?.bgRgb, cell?.flags]);
  });
}

/** The transcript's rows in one frame: below the tabs and above the prompt and its jump line. */
function transcriptRows(frame: string): readonly string[] {
  const rows = frame.split("\n").map((row) => row.trimEnd());
  const promptEnd = rows.findIndex((row) => row.startsWith("  ╹▀"));
  adopted(promptEnd > 6, "no prompt under the transcript");
  return rows.slice(1, promptEnd - 5);
}

/** Every row from the first turn to the last, and each frame on the way. */
async function readWholeTranscript(
  screen: NativeScreen,
  last: string,
  onFrame: (page: number) => Promise<void>,
): Promise<string> {
  screen.send("Home");
  let rows: readonly string[] = [];
  for (let page = 0; page < 12; page++) {
    const frame = await screen.settle(`transcript-${page}`);
    rows = addPage(rows, transcriptRows(frame));
    await onFrame(page);
    if (page > 0 && frame.includes(last)) return flatten(rows.join("\n"));
    screen.send("PageDown");
  }
  throw new Error("the last turn was not reached");
}

export const recordedTurns: Scenario = {
  name: "recorded-turns",
  outcomes: {
    "V1.place-order": "The recorded Claude, Cursor and Antigravity turns are drawn in place order",
    "V1.tool-rows": "Every tool row shows command, output, exit code and changes",
    "V1.large-number": "A large number in a tool input is on screen, equal to the recorded one",
    "V1.fallback-row": "An item of a newer kind is a plain row at its place; the turn is kept",
    "V3.plan-progress": "A plan entry in progress is shown as in progress",
    "V3.two-file-change": "A two-file change draws both diffs",
    "V3.subagent": "A sub-agent item shows its description",
  },
  async run(rig, cases) {
    await rig.startGateway(["--recorded-turns", ...twoSessions]);
    const screen = await rig.openScreen();
    await screen.pickSession(primaryTitle);
    const last = "Antigravity verified subagent and raw numeric payloads.";
    await screen.visible("recorded", last);
    await screen.expandTools("high");
    await screen.visible("expanded", "Verify patch diff rendering");
    const plan = ["Verify patch diff rendering", "Confirm publication gate", "Run compiled PTY proof"];
    let planLooks: readonly string[] = [];
    const flat = await readWholeTranscript(screen, last, async (page) => {
      await rig.capture(screen, `recorded-turns-${page + 1}`);
      const frame = screen.flat();
      if (plan.every((entry) => frame.includes(entry))) planLooks = planEntryLooks(screen, plan);
    });
    const shows = (...texts: string[]): void => {
      const missing = texts.filter((text) => !flat.includes(text));
      adopted(!missing.length, `not on screen: ${missing.join(" | ")}`);
    };
    await cases.check("V1.place-order", () => {
      const inOrder = [
        "Run the gateway tests and inspect README.md",
        "Checking cargo test output first.",
        "Run gateway unit tests",
        "Claude finished running gateway tests.",
        "Update two files",
        "Cursor applied both file changes and updated the plan.",
        "Subagent",
        "custom_probe",
        last,
      ].map((text) => flat.indexOf(text));
      const ordered = inOrder.every((at, index) => at > (inOrder[index - 1] ?? -1));
      adopted(ordered, `positions ${inOrder.join(", ")}`);
    });
    await cases.check("V1.tool-rows", () => {
      shows("cargo test -p agentstudio-gateway", "test result: ok. 14 passed; 0 failed");
      shows("src/alpha.ts", "src/beta.ts", "Frame boundaries match 512 KiB limit");
    });
    await cases.check("V1.large-number", () => shows("9007199254740991"));
    await cases.check("V1.fallback-row", () => {
      const row = flat.indexOf("future_provider_card");
      adopted(row > flat.indexOf("custom_probe") && row < flat.indexOf(last), "no row at its place");
    });
    await cases.check("V3.plan-progress", () => {
      shows(...plan);
      adopted(planLooks.length === plan.length, "no frame shows the whole plan");
      const [completed, inProgress, pending] = planLooks;
      adopted(
        inProgress !== completed && inProgress !== pending,
        "completed, in-progress and pending entries are drawn alike",
      );
    });
    await cases.check("V3.two-file-change", () => {
      shows("src/alpha.ts", "const v = 2;", "src/beta.ts", "export const beta = true;");
    });
    await cases.check("V3.subagent", () => shows("Audit frame boundaries"));
    await screen.exitCleanly();
  },
};

export const wholeItem: Scenario = {
  name: "item-at-limit",
  outcomes: {
    "V4.item-at-limit": "An item of exactly 384 KiB is drawn whole, from one page",
  },
  async run(rig, cases) {
    const screen = await openFixture(rig, largeItemFixture());
    await cases.check("V4.item-at-limit", async () => {
      const lineNumbers = (raw: string): readonly number[] =>
        Array.from(raw.matchAll(/large line (\d{5}) z{47}(?!z)/g), ([, number]) => Number(number));
      const consecutive = (numbers: readonly number[]): boolean =>
        numbers.length > 5 && numbers.every((value, index) => value === (numbers[0] ?? 0) + index);
      const end = await screen.visible("item-end", largeItemEnd);
      adopted(consecutive(lineNumbers(end)), "the last lines are cut or out of order");
      await rig.capture(screen, "item-at-limit");
      screen.send("Home");
      const start = await screen.visible("item-start", largeItemStart, "Message #1 ");
      const first = lineNumbers(start);
      adopted(first[0] === 1 && consecutive(first), "the first lines are cut or out of order");
      const { pageRequestsTotal, copyBytesPeak } = await rig.counters();
      adopted(pageRequestsTotal === 1, `${pageRequestsTotal} page requests`);
      adopted(copyBytesPeak >= 384 * 1024, `the copy peaked at ${copyBytesPeak} bytes`);
    });
    await screen.exitCleanly();
  },
};

export const newestTooLarge = "The newest message is too large to show here.";

export function checkRefusedNewest(log: string, raw: string): void {
  adopted(/fixture-observe-open[\s\S]*gateway-dispatch tool=session_approvals_list/.test(log), "no post-snapshot approval read");
  adopted(!/fixture-observe-close|gateway-observation-close/.test(log), "oversize closed the follow");
  adopted((log.match(/fixture-read-page /g) ?? []).length === 1, "oversize retried a page without a change");
  adopted(!/Connection lost|Trying again|\bReady\b|\bRunning\b/.test(raw), "oversize triggered a reconnect or retired status");
  adopted(raw.includes(newestTooLarge), "missing persistent refusal");
  adopted(!/x{20}/.test(raw), "part of the refused item is on screen");
}

export const refusedItem: Scenario = {
  name: "item-over-limit",
  outcomes: {
    "V4.item-over-limit": "An item over the limit is refused, with nothing of it drawn in part",
  },
  async run(rig, cases) {
    await rig.startGateway(["--oversized-fixture", ...twoSessions]);
    const screen = await rig.openScreen();
    await screen.pickSession(primaryTitle);
    await cases.check("V4.item-over-limit", async () => {
      await rig.logged("source refusal", 0, /fixture-read-page .*ended=ItemTooLarge/);
      await screen.observe("refusal", (flat) => flat.includes("too large to show here."));
      // A list read follows snapshotEnd. The previous client instead closed the stream.
      await rig.logged("observation settled", 0, /fixture-observe-open[\s\S]*?(?:gateway-dispatch tool=session_approvals_list|fixture-observe-close|gateway-observation-close)/);
      adopted(!/fixture-observe-close|gateway-observation-close/.test(rig.gatewayLog()), "oversize closed the follow");
      await screen.visible("refusal-ready", newestTooLarge);
      const settled = await screen.settle("refusal-settled");
      checkRefusedNewest(rig.gatewayLog(), settled);
      await rig.capture(screen, "item-over-limit");
      checkRefusedNewest(rig.gatewayLog(), screen.raw());
      const { copyBytesCurrent } = await rig.counters();
      adopted(copyBytesCurrent === 0, `the copy holds ${copyBytesCurrent} bytes`);
    });
    await screen.exitCleanly();
  },
};

export const closedMidRead: Scenario = {
  name: "closed-mid-read",
  outcomes: {
    "V4.closed-mid-read": "Closing the UI mid-history cancels the source read; nothing keeps reading",
  },
  async run(rig, cases) {
    const slow = fixtureOf(numberedHistory(60), [], { pageReadDelayMs: 20_000 });
    const screen = await openFixture(rig, slow);
    await cases.check("V4.closed-mid-read", async () => {
      await rig.logged("page asked for", 0, /tool=session_read_page/);
      const offset = rig.gatewayLog().length;
      await screen.exitCleanly();
      await rig.logged("source read cancelled", offset, /fixture-read-cancelled kind=page/);
      const after = await rig.countersWhen("slots free", ({ activeSlots }) => activeSlots === 0);
      adopted(after.sourceCancelsTotal >= 1, `${after.sourceCancelsTotal} cancels counted`);
    });
  },
};

// A PTY chunk may end after drawing the first replacement row, before
// clearing the palette and the old rows below it. Check the completed redraw.
export async function verifyReconnectedHistory(
  screen: Pick<NativeScreen, "visible" | "settle">,
): Promise<void> {
  await screen.visible("reconnected", replacement);
  const raw = await screen.settle("reconnected-settled");
  adopted(raw.includes(replacement), "replacement history disappeared");
  adopted(
    !raw.includes("Message #") && !raw.includes(linkBanner) && !raw.includes("Connection lost at "),
    "old rows or banner remain",
  );
}

export const resetHistory: Scenario = {
  name: "history-reset",
  outcomes: {
    "V11.rows-stay": "When the watched history is replaced, rows stay and the screen says so",
    "V10.reconnect": "Reconnect loads the replacement history, with no old row left",
  },
  async run(rig, cases) {
    const screen = await openFixture(rig, fixtureOf(numberedHistory(60)));
    await screen.visible("newest", "Message #60 ");
    await cases.check("V11.rows-stay", async () => {
      rig.resetRootHistory();
      await screen.visible("reset-banner", linkBanner, "Message #60 ");
    });
    await cases.check("V10.reconnect", async () => {
      await screen.command(commands.reconnect);
      await verifyReconnectedHistory(screen);
    });
    await screen.exitCleanly();
  },
};

export const changedWhileAway: Scenario = {
  name: "changed-while-away",
  outcomes: {
    "V10.changed-while-away":
      "A session left, changed and returned to reloads: old rows gone, new rows drawn (R39, L4)",
  },
  async run(rig, cases) {
    const screen = await openFixture(rig, fixtureOf(numberedHistory(60)));
    await screen.visible("newest", "Message #60 ");
    await cases.check("V10.changed-while-away", async () => {
      await screen.pickSession(secondTitle);
      await screen.visible("second", secondReply);
      rig.resetRootHistory();
      await screen.pickSession(primaryTitle);
      await screen.visible("returned", replacement);
      const raw = await screen.settle("returned-settled");
      adopted(!raw.includes("Message #"), `old rows: ${messageNumbers(raw).join(", ")}`);
      adopted(!raw.includes(linkBanner) && !raw.includes(secondReply), "a stale banner or row shows");
      await rig.capture(screen, "changed-while-away");
    });
    await screen.exitCleanly();
  },
};

export const lostGateway: Scenario = {
  name: "lost-gateway",
  outcomes: {
    "V11.lost-gateway": "When the gateway goes, the screen says so and the rows on it stay",
  },
  async run(rig, cases) {
    const screen = await openFixture(rig, fixtureOf(numberedHistory(20)));
    await screen.visible("newest", "Message #20 ");
    await screen.settle("before-loss");
    const before = messageNumbers(screen.raw());
    await cases.check("V11.lost-gateway", async () => {
      await rig.loseGateway();
      await screen.visible("lost", linkBanner);
      const raw = await screen.settle("lost-settled");
      checkLostFrame(raw);
      const after = messageNumbers(raw);
      assertUnbroken(after, "after the loss");
      adopted(after.at(-1) === before.at(-1), `rows changed to ${after.join(", ")}`);
      await rig.capture(screen, "lost-gateway");
    });
    await screen.exitCleanly();
  },
};

export const refusedActions: Scenario = {
  name: "refused-actions",
  outcomes: {
    "V11.fork-refused": "/fork is refused as unsupported and says so (L5)",
    "V11.rewind-refused": "/rewind is refused as unsupported and says so (L5)",
    "V11.archived-read-only": "An archived session opens to be read; a prompt in it is refused, keeping the text (L5)",
    "V11.search-page": "The search command in the palette opens the search page",
  },
  async run(rig, cases) {
    const screen = await openFixture(rig, fixtureOf(numberedHistory(20)));
    await screen.visible("newest", "Message #20 ");
    const refused = async (action: string, ask: () => Promise<void> | void): Promise<void> => {
      const offset = rig.gatewayLog().length;
      await ask();
      await rig.logged(action, offset, new RegExp(`fixture-refused reason=${action}Unsupported`));
      await screen.visible(action, "This agent can't copy a session.", "Message #20 ");
    };
    await cases.check("V11.fork-refused", () =>
      refused("fork", async () => {
        await screen.command(commands.fork);
        const dialog = await screen.visible("fork-dialog", commands.fork, "Create a new session", "Cancel");
        const flatDialog = flatten(dialog);
        adopted(/\bCancel\b.*\bFork\b/.test(flatDialog), "fork confirm dialog missing Cancel/Fork buttons");
        adopted(!flatDialog.includes("Search"), "fork confirm dialog showed a Search input");
        adopted(!flatDialog.includes("Full session"), "legacy fork select option still shown");
        screen.send("Enter");
      }).then(() => rig.capture(screen, "fork-refused")),
    );
    await cases.check("V11.rewind-refused", async () => {
      const offset = rig.gatewayLog().length;
      screen.send("C-x", "u");
      await screen.visible("rewind", "Rewind is unavailable. Your files and history are unchanged.", "Message #20 ");
      await screen.settle("rewind-settled");
      adopted(!/tool=session_command/.test(rig.gatewayLog().slice(offset)), "an unserved undo was sent");
    });
    await rig.capture(screen, "refused-actions");
    await cases.check("V11.search-page", async () => {
      await screen.command(commands.search);
      await screen.visible("search-page", "Enter to search");
      screen.send("Escape");
      await screen.gone("search-closed", "Enter to search");
    });
    await cases.check("V11.archived-read-only", async () => {
      await screen.type("/archive");
      await screen.visible("archive-command", "/archive");
      const offset = rig.gatewayLog().length;
      screen.send("Enter");
      await screen.visible("archive-dialog", "Archive this chat?", "It can't go on after that.");
      screen.send("Enter");
      await rig.logged("archived", offset, /action=archiveSession/);
      await screen.visible("archived", "Archived.");
      screen.send("-l", "/sessions", "Enter");
      await screen.visible("row-hidden", "Search sessions", "Archived (1)");
      screen.send("Tab");
      await screen.observe("waiting-tab", (flat) => flat.includes("No sessions") || !flat.includes(secondTitle));
      screen.send("Tab");
      await screen.observe("show-archived", () => {
        const sel = screen.selectedRow();
        return Boolean(sel?.title.startsWith(primaryTitle) && sel.details.includes("Archived"));
      });
      screen.send("Enter");
      await screen.gone("read-archived", "Search sessions");
      await screen.visible("archived-history", "Message #20 ");
      const question = "Is this archived?";
      await screen.type(question);
      const asked = rig.gatewayLog().length;
      screen.send("Enter");
      await screen.visible("read-only", "Chat archived. Read-only.", question);
      await screen.settle("archived-draft-settled");
      adopted(screen.flat().includes(question), "archive refusal lost the draft");
      const sent = rig.gatewayLog().slice(asked);
      adopted(!/tool=session_command|action=sideChat/.test(sent), "the question was sent");
      await rig.capture(screen, "archived-read-only");
    });
    await screen.exitCleanly();
  },
};

const live = (number: number): readonly ReturnType<typeof assistantItem>[] => [
  assistantItem(number, messageBody(`Message #${number} arrives live.`)),
];

export const liveRacesPages: Scenario = {
  name: "live-races-pages",
  outcomes: {
    "V10.live-during-open": "Live text that beats the first page is drawn once, after the history",
    "V12.live-during-older-page": "Live text during an older page's read is drawn once, in order",
  },
  async run(rig, cases) {
    const fixture = fixtureOf(numberedHistory(200), [live(201), live(202), live(203)], {
      pageReadDelayMs: 900,
    });
    const screen = await openFixture(rig, fixture);
    await cases.check("V10.live-during-open", async () => {
      await rig.logged("page asked for", 0, /tool=session_read_page/);
      await rig.publish();
      adopted(!rig.gatewayLog().includes("fixture-read-page"), "the page answered before the event");
      await screen.visible("open-with-live", "Message #201 ");
      const numbers = messageNumbers(await screen.settle("open-settled"));
      assertUnbroken(numbers, "after opening");
      adopted(numbers.at(-1) === 201, `newest is #${numbers.at(-1)}`);
    });
    await cases.check("V12.live-during-older-page", async () => {
      const offset = rig.gatewayLog().length;
      const seen = new Set<number>();
      const read = (raw: string, label: string): void => {
        const numbers = messageNumbers(raw);
        assertUnbroken(numbers, label);
        for (const number of numbers) seen.add(number);
      };
      for (let page = 0; page < 9; page++) {
        screen.send("PageUp");
        await Bun.sleep(60);
      }
      await rig.logged("older page asked for", offset, /selector=OlderThan/);
      await rig.publish();
      await rig.publish();
      await rig.logged("older page read", offset, /fixture-read-page .*OlderThan/);
      for (let page = 0; page < 20 && !seen.has(203); page++) {
        read(await screen.settle(`down-${page}`, 150), `page down ${page}`);
        screen.send("PageDown");
      }
      const missing = Array.from({ length: 50 }, (_, index) => 154 + index).filter((n) => !seen.has(n));
      adopted(!missing.length, `never drawn: ${missing.join(", ")}`);
    });
    await screen.exitCleanly();
  },
};

export const stage1Scenarios: readonly Scenario[] = [
  recordedTurns,
  wholeItem,
  refusedItem,
  closedMidRead,
  resetHistory,
  changedWhileAway,
  lostGateway,
  refusedActions,
  liveRacesPages,
];
