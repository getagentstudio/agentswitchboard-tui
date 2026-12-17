import { mkdirSync, rmSync } from "node:fs";
import { join } from "node:path";
import { completeLines, must, stopProcess, TerminalHarness, until, type Executable } from "./fixture-terminal.ts";
import { allocateRuntimeDir } from "./v12-compiled-schedules.ts";
import {
  launchGateway,
  pageDispatches,
  userItem,
  writeFixture,
  type CompiledGateway,
  type FixtureItem,
} from "./v7-v14-compiled-journeys.ts";

/** One whole message of the fixture: its first (group-start) place and its items. */
interface FixtureMessage {
  readonly start: number;
  readonly items: readonly FixtureItem[];
}

const firstSeen = (place: number): number => 1_700_000_000_000 + place * 1_000;

function assistantItem(place: number, group: number, start: number, body: Record<string, unknown>): FixtureItem {
  return {
    id: `a${place}`,
    turn: `t_g${group}`,
    order: String(place),
    firstSeenAtMs: firstSeen(place),
    body: { kind: "assistant", group: { id: `g${group}`, order: String(start) }, body },
  };
}

function usageItem(place: number, group: number): FixtureItem {
  return {
    id: `s${place}`,
    turn: `t_g${group}`,
    order: String(place),
    firstSeenAtMs: firstSeen(place),
    body: {
      kind: "session",
      body: {
        kind: "usage",
        reading: { scope: "turn", metric: { kind: "inputTokens" }, amount: { kind: "count", value: "420" } },
      },
    },
  };
}

/**
 * 30 messages: odd ones a user question, even ones an assistant group of a shell tool call,
 * its answer and a usage reading that joins the group (three items, one whole message).
 */
function groupedHistory(): FixtureMessage[] {
  const messages: FixtureMessage[] = [];
  let place = 0;
  for (let message = 1; message <= 30; message++) {
    const start = place + 1;
    if (message % 2 === 1) {
      place += 1;
      messages.push({ start, items: [userItem(place, `Question ${message} ${"q".repeat(120)}`)] });
      continue;
    }
    const call = {
      kind: "toolCall",
      call: {
        sourceName: { cut: false, text: "Bash" },
        kind: "execute",
        action: { kind: "shell", command: { cut: false, text: `echo step-${message}` } },
        state: { kind: "completed", exitCode: 0, output: { cut: false, text: `out-${message}` } },
        locations: [],
      },
    };
    const answer = { kind: "message", text: { cut: false, text: `Answer ${message} ${"a".repeat(160)}` } };
    messages.push({
      start,
      items: [
        assistantItem(start, message, start, call),
        assistantItem(start + 1, message, start, answer),
        usageItem(start + 2, message),
      ],
    });
    place += 3;
  }
  return messages;
}

/** The fixture stores each item as its compact JSON; the Gateway counts those bytes. */
const messageBytes = (message: FixtureMessage): number =>
  message.items.reduce((sum, item) => sum + Buffer.byteLength(JSON.stringify(item), "utf8"), 0);

/**
 * V7 grouped and short, on the compiled app: with the page byte budget set to fit exactly the
 * newest six whole messages, the 20-message first page comes back short at a message start, every
 * later cursor resumes at a message start (never inside a tool + answer + usage group), and the
 * grouped tool call is drawn with its answer.
 */
export async function runCompiledV7GroupedShortPage(
  app: Executable,
  gateway: Executable,
  outputDir: string,
): Promise<{ readonly outcomes: readonly string[] }> {
  const temporary = allocateRuntimeDir(outputDir, "v7g-");
  const evidence = join(outputDir, "compiled-v7-grouped");
  mkdirSync(evidence, { recursive: true, mode: 0o700 });
  const messages = groupedHistory();
  const newestFirst = [...messages].reverse();
  const fitting = 6;
  const fitBytes = newestFirst.slice(0, fitting).reduce((sum, message) => sum + messageBytes(message), 0);
  const nextBytes = messageBytes(newestFirst[fitting] ?? { start: 0, items: [] });
  // Room for six whole messages and part of the seventh: the page must stop at six.
  const pageBytes = fitBytes + Math.floor(nextBytes / 2);
  const expectedCut = newestFirst[fitting - 1]?.start;
  const starts = new Set(messages.map((message) => message.start));
  const fixture = join(temporary, "v7-grouped.json");
  writeFixture(fixture, messages.flatMap((message) => message.items));
  let terminal: TerminalHarness | undefined;
  let running: CompiledGateway | undefined;
  const outcomes: string[] = [];
  try {
    running = await launchGateway(gateway, temporary, evidence, "v7g", fixture, ["--page-bytes", String(pageBytes)]);
    must(
      completeLines(running.log).some((line) => line.includes(`page_bytes=${pageBytes}`)),
      "V7 grouped: the Gateway did not take the page byte budget",
    );
    terminal = new TerminalHarness(app, temporary, join(evidence, "terminal"));
    const pane = terminal.launch("v7g", running.socket);
    await terminal.visible(pane, "v7g-open", "Answer 30");
    terminal.sendKeys(pane, "C-p");
    await Bun.sleep(250);
    terminal.sendKeys(pane, "-l", "Verbosity");
    await terminal.visible(pane, "v7g-palette-verbosity", "Verbosity: Low");
    terminal.sendKeys(pane, "Enter");
    await terminal.visible(pane, "v7g-grouped", "echo step-30", "Answer 30");
    outcomes.push("V7 compiled grouped: the newest assistant group drew its shell tool call with its answer");

    const gwLog = running.log;
    const opened = pageDispatches(gwLog);
    must(opened.length === 1 && (opened[0]?.includes("selector=Newest messages=20") ?? false), `V7 grouped open: ${opened.join(" | ")}`);
    // The long question wraps after its title, so the oldest message is the line ending in it.
    const oldestShown = (screen: string): boolean => /Question 1\s*$/m.test(screen);
    for (let press = 0; press < 40 && !oldestShown(terminal.screen(pane)); press++) {
      terminal.sendKeys(pane, "PageUp");
      await Bun.sleep(250);
    }
    try {
      await until("v7g-first", (): true | undefined => (oldestShown(terminal?.screen(pane) ?? "") ? true : undefined));
    } finally {
      terminal.save(`${pane.name}-v7g-first.txt`, terminal.screen(pane));
    }
    const cursors = pageDispatches(gwLog)
      .map((line) => /before: DecimalPosition\((\d+)\)/.exec(line)?.[1])
      .filter((place): place is string => place !== undefined)
      .map(Number);
    must(cursors.length >= 2, `V7 grouped: expected several older pages, got ${cursors.length}`);
    must(
      cursors[0] === expectedCut,
      `V7 grouped: the first page held ${fitting} whole messages and resumes at ${expectedCut}, got ${cursors[0]}`,
    );
    const inside = cursors.filter((place) => !starts.has(place));
    must(inside.length === 0, `V7 grouped: cursors inside a message: ${inside.join(", ")}`);
    outcomes.push(
      `V7 compiled short page: a ${pageBytes}-byte page budget returned ${fitting} of 20 whole messages (cursor ${expectedCut}); all ${cursors.length} older cursors resumed at message starts`,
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

/**
 * V14 stale response, on the compiled app: a hit offered at 600 deep is pushed past 600 by a
 * live batch before it is opened; the Gateway's fresh cut refuses the bounded first response,
 * the shim falls back to an ordinary page, and the plugin reports the hit was not opened.
 */
export async function runCompiledV14StaleOpen(
  app: Executable,
  gateway: Executable,
  outputDir: string,
): Promise<{ readonly outcomes: readonly string[] }> {
  const temporary = allocateRuntimeDir(outputDir, "v14s-");
  const evidence = join(outputDir, "compiled-v14-stale");
  mkdirSync(evidence, { recursive: true, mode: 0o700 });
  const fixture = join(temporary, "v14-stale.json");
  const text = (place: number): string => (place === 101 ? "target alpha shallow enough" : `Message ${place}`);
  writeFixture(
    fixture,
    Array.from({ length: 700 }, (_, index) => userItem(index + 1, text(index + 1))),
    { liveScript: [Array.from({ length: 5 }, (_, index) => userItem(701 + index, `Message ${701 + index}`))] },
  );
  let terminal: TerminalHarness | undefined;
  let running: CompiledGateway | undefined;
  const outcomes: string[] = [];
  try {
    running = await launchGateway(gateway, temporary, evidence, "v14s", fixture);
    terminal = new TerminalHarness(app, temporary, join(evidence, "terminal"));
    const pane = terminal.launch("v14s", running.socket);
    await terminal.visible(pane, "v14s-open", "Message 700");
    const openSearch = async (label: string): Promise<void> => {
      terminal?.sendKeys(pane, "C-p");
      await Bun.sleep(250);
      terminal?.sendKeys(pane, "-l", "Search sessions");
      await terminal?.visible(pane, `${label}-palette`, "Switchboard: Search sessions");
      terminal?.sendKeys(pane, "Enter");
      await terminal?.visible(pane, `${label}-page`, "Switchboard Session Search");
    };
    await openSearch("v14s-search");
    terminal.sendKeys(pane, "-l", "target alpha");
    await terminal.visible(pane, "v14s-hit", "> 1. [600 deep] target alpha shallow enough — ctrl+o open");

    const gwLog = running.log;
    running.process.kill("SIGUSR1");
    await until("live batch moved the hit", (): true | undefined =>
      completeLines(gwLog).some((line) => line.includes("fixture-live-batch items=5")) ? true : undefined,
    );
    terminal.sendKeys(pane, "C-o");
    const refusedAt = await until("bounded first response asked", (): number | undefined => {
      const lines = pageDispatches(gwLog);
      const at = lines.findIndex((line) => line.includes("selector=NewestThroughHit") && line.includes("messages=600"));
      return at >= 0 ? at : undefined;
    });
    await until("ordinary page after the refusal", (): true | undefined =>
      pageDispatches(gwLog)
        .slice(refusedAt + 1)
        .some((line) => line.includes("selector=Newest messages="))
        ? true
        : undefined,
    );
    await terminal.visible(pane, "v14s-transcript", "Message 705");
    await openSearch("v14s-back");
    await terminal.visible(pane, "v14s-declined", "The hit moved deeper than 600 messages; it was not opened.");
    outcomes.push(
      "V14 compiled stale response: a hit offered at 600 deep and pushed past 600 before opening was refused by the Gateway's fresh cut (NewestThroughHit), served as an ordinary page, and reported not opened",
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
