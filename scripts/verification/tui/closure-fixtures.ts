// Scripted histories for the Stage 1, paging and search journeys. Every message is numbered,
// so a dropped, doubled or reordered row shows on the screen.
import assert from "node:assert/strict";

/** One Router item, serialised exactly as the gateway will retain it. */
export interface RouterItem {
  readonly id: string;
  readonly turn: string;
  readonly order: string;
  readonly firstSeenAtMs: number;
  readonly body: Readonly<Record<string, unknown>>;
}

export interface HistoryFixture {
  readonly turns: readonly { readonly sequence: number; readonly item: RouterItem }[];
  readonly liveScript: readonly (readonly RouterItem[])[];
  readonly timing: {
    readonly pageReadDelayMs: number;
    readonly searchDelayMs: Readonly<Record<string, number>>;
  };
}

const whole = (text: string): { readonly cut: false; readonly text: string } => ({ cut: false, text });
const firstSeenAtMs = 1_700_000_000_000;

export function userItem(order: number, text: string): RouterItem {
  return {
    id: `item_user_${order}`,
    turn: `turn_${order}`,
    order: String(order),
    firstSeenAtMs: firstSeenAtMs + order,
    body: { kind: "user", body: { kind: "message", sender: "", text: whole(text) } },
  };
}

/** One item of an assistant message. Items that share `groupOrder` are one message. */
export function assistantItem(
  order: number,
  body: Readonly<Record<string, unknown>>,
  groupOrder: number = order,
): RouterItem {
  return {
    id: `item_assistant_${order}`,
    turn: `turn_${groupOrder}`,
    order: String(order),
    firstSeenAtMs: firstSeenAtMs + order,
    body: { kind: "assistant", group: { id: `group_${groupOrder}`, order: String(groupOrder) }, body },
  };
}

export const messageBody = (text: string): Readonly<Record<string, unknown>> => ({
  kind: "message",
  text: whole(text),
});

export function shellBody(
  command: string,
  output: string,
  exitCode: number = 0,
): Readonly<Record<string, unknown>> {
  return {
    kind: "toolCall",
    call: {
      sourceName: whole("Bash"),
      kind: "execute",
      title: whole(command),
      action: { kind: "shell", command: whole(command), folder: whole("/work") },
      state: { kind: "completed", exitCode, output: whole(output) },
      locations: [],
    },
  };
}

export function fixtureOf(
  items: readonly RouterItem[],
  liveScript: HistoryFixture["liveScript"] = [],
  timing: Partial<HistoryFixture["timing"]> = {},
): HistoryFixture {
  return {
    turns: items.map((item, index) => ({ sequence: index + 1, item })),
    liveScript,
    timing: { pageReadDelayMs: 0, searchDelayMs: {}, ...timing },
  };
}

/** Alternating user and assistant messages `#1` to `#count`, each one item. */
export function numberedHistory(
  count: number,
  marks: Readonly<Record<number, string>> = {},
): readonly RouterItem[] {
  return Array.from({ length: count }, (_, index) => {
    const number = index + 1;
    const text = `Message #${number} ${marks[number] ?? "of the numbered history."}`;
    return number % 2 ? userItem(number, text) : assistantItem(number, messageBody(text));
  });
}

/** Two items were unloaded when these arrive, because the screen holds only the newest page. */
export const unloadedUpdate = "UPDATED-WHILE-UNLOADED";
const updatedNumbers = [2, 4, 6, 8, 10, 12] as const;

/**
 * Six changes to old items no screen has loaded, then one live message. With
 * `--unloaded-changes 2` the first two are kept and the rest mark a range to read again.
 */
export function unloadedChangesFixture(count: number = 60): HistoryFixture {
  const changed = updatedNumbers.map((number) =>
    assistantItem(number, messageBody(`Message #${number} ${unloadedUpdate}`)),
  );
  const after = assistantItem(count + 1, messageBody(`Message #${count + 1} after the changes.`));
  return fixtureOf(numberedHistory(count), [[...changed, after]]);
}
export const unloadedNumbers: readonly number[] = updatedNumbers;

export const groupedTail = "Group complete";

/**
 * `count` messages in which every even one is text and two tool calls, so it is three items
 * and spans item pages when `--page-bytes` is small.
 */
export function groupedHistoryFixture(count: number, pageReadDelayMs: number = 0): HistoryFixture {
  const items = Array.from({ length: count }, (_, index): readonly RouterItem[] => {
    const number = index + 1;
    const order = index * 3 + 1;
    if (number % 2) return [userItem(order, `Message #${number} asks for two checks.`)];
    return [
      assistantItem(order, messageBody(`Message #${number} runs both checks.`), order),
      assistantItem(order + 1, shellBody(`check-first-${number}`, `first-${number}-ok`), order),
      assistantItem(order + 2, shellBody(`check-second-${number}`, `second-${number}-ok`), order),
    ];
  }).flat();
  return fixtureOf(items, [], { pageReadDelayMs });
}

export const itemLimitBytes = 384 * 1024;
export const largeItemStart = "LARGE-ITEM-STARTS";
export const largeItemEnd = "LARGE-ITEM-ENDS";

export const largeLine = (number: number): string =>
  `large line ${String(number).padStart(5, "0")} ` + "z".repeat(47);

/** One assistant message whose serialised item is exactly `bytes`, with numbered lines. */
export function largeItemFixture(bytes: number = itemLimitBytes): HistoryFixture {
  const build = (body: string): RouterItem =>
    assistantItem(2, messageBody(`${largeItemStart}\n${body}${largeItemEnd}`));
  const size = (item: RouterItem): number => Buffer.byteLength(JSON.stringify(item));
  // A newline takes two bytes in JSON.
  const lineBytes = largeLine(1).length + 2;
  const room = bytes - size(build(""));
  const count = Math.floor(room / lineBytes);
  const lines = Array.from({ length: count }, (_, index) => largeLine(index + 1) + "\n").join("");
  const item = build("p".repeat(room - count * lineBytes) + lines);
  assert.equal(size(item), bytes, "large item size");
  return fixtureOf([userItem(1, "Message #1 before the large item."), item]);
}

export const deepCount = 620;
export const depth600Needle = "needle-six-hundred";
export const depth601Needle = "needle-beyond-bound";
export const middleNeedle = "needle-around-middle";
export const middleNumber = 300;
/** Depth counts messages from the newest, starting at one. */
export const numberAtDepth = (depth: number): number => deepCount - depth + 1;

/** 620 messages with one hit at depth 600, one at 601, one in the middle, and slow "build". */
export function deepSearchFixture(pageReadDelayMs: number = 0): HistoryFixture {
  const marks = {
    [numberAtDepth(601)]: `carries ${depth601Needle}.`,
    [numberAtDepth(600)]: `carries ${depth600Needle}.`,
    [middleNumber]: `carries ${middleNeedle}.`,
    610: "says the builds are green.",
    612: "says one build is red.",
  };
  const live = assistantItem(deepCount + 1, messageBody(`Message #${deepCount + 1} arrives live.`));
  return fixtureOf(numberedHistory(deepCount, marks), [[live]], {
    pageReadDelayMs,
    searchDelayMs: { build: 5000 },
  });
}
