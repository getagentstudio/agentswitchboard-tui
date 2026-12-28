// The Slice 3 command journeys, in the one order the daily fixture allows: script batches come
// before any "Session compacted" notice, and archiving the primary session comes last.
import assert from "node:assert/strict";
import { hasNewPromptReceipt } from "./prompt-receipt.ts";
import { buildMultipageFixture, searchNeedle, trimLabel } from "./native-tui-harness.ts";
import {
  clipboardWrites,
  flatten,
  saysTurnIsRunning,
  type CommandDriver,
  type ScreenView,
} from "./slice3-command-driver.ts";

const picker = "Sessions F6";
const primary = "Daily fixture";
const second = "Second daily session";
const prompt = "Verify native wterm prompt roundtrip";
const emptyHint = "Ask about this session without interrupting its turn.";
const placeholder = "Ask a follow-up...";
const typed = "concurrency now";
const longQuestion =
  "Explain which **worker** owns the retry budget, where `backoff` begins, why timeouts nest " +
  "outward, and how an interrupted caller learns the final outcome";
const heldQuestion = "[hold] Is the main turn still moving?";
const heldUpdate = "Live update beside side chat";
const draft = "draft stays";
const archivedQuestion = "Can an archived session answer?";

/** The default script plus one batch that arrives while a side answer is held. */
export function buildCommandFixture(): ReturnType<typeof buildMultipageFixture> {
  const base = buildMultipageFixture();
  const last = base.liveScript.at(-1)?.[0];
  assert(last?.body.kind === "assistant", "expected an assistant batch");
  const order = String(Number(last.order) + 1);
  const update = {
    ...last,
    id: `item_wterm_${order}`,
    order,
    firstSeenAtMs: last.firstSeenAtMs + 1,
    body: {
      ...last.body,
      group: { id: `grp_wterm_${order}`, order },
      body: { ...last.body.body, text: { cut: false as const, text: heldUpdate } },
    },
  };
  return { ...base, liveScript: [...base.liveScript, [update]] };
}

function count(text: string, part: string): number {
  return text.split(part).length - 1;
}

export async function driveCommandJourneys(driver: CommandDriver): Promise<void> {
  const badge = driver.split ? "[split]" : "[full]";
  const command = async (text: string): Promise<number> => {
    await driver.type(text);
    await driver.visible("composed-" + text.replace(/\W+/g, "-"), text);
    const offset = driver.log().length;
    driver.send("Enter");
    return offset;
  };
  const publish = async (): Promise<void> => {
    const offset = driver.log().length;
    driver.signalFixture();
    await driver.logged("live batch", offset, /fixture-live-batch items=/);
  };
  const openPicker = async (label: string): Promise<ScreenView> => {
    driver.send("F6");
    return driver.visible(label, picker);
  };
  const switchTo = async (title: string, ready: (view: ScreenView) => boolean): Promise<void> => {
    await openPicker("switch-picker");
    const selected = (view: ScreenView): string => /> (.*)/.exec(view.raw)?.[1] ?? "";
    for (let moves = 0; !selected(driver.screen()).startsWith(title); moves++) {
      assert(moves < 6, `${title} not reachable in the picker`);
      driver.send(title === second ? "Down" : "Up");
      await Bun.sleep(200);
    }
    driver.send("Enter");
    await driver.observe(
      "switched-" + title.replace(/\W+/g, "-"),
      (view) => !view.all.includes(picker) && ready(view),
    );
  };
  const ask = async (question: string, answer: number): Promise<ScreenView> => {
    await driver.type(question);
    driver.send("Enter");
    return driver.observe(
      `answer-${answer}`,
      (view) =>
        view.panel.includes(`Fixture answer ${answer}`) && !view.panel.includes("Thinking..."),
    );
  };

  await driver.step("Start in the picker", [], async () => {
    await driver.visible("startup", picker, primary, second);
    assert(driver.context.pty.core?.usingAltScreen(), "expected alternate screen");
    driver.send("Down");
    await driver.observe("second-selected", (view) => /> Second daily session/.test(view.raw));
    driver.send("Enter");
    await driver.observe(
      "second-session",
      (view) =>
        !view.all.includes(picker) && view.all.includes("Daily fixture assistant reply"),
    );
  });

  await driver.step("Whole fork opens the child", ["08-fork-success"], async () => {
    await command("/fork");
    await driver.visible("fork-dialog", "Fork session", "Full session");
    const offset = driver.log().length;
    driver.send("Enter");
    await driver.logged("child session", offset, /fixture-forked child=/);
    await driver.capture(
      "08-fork-success",
      (view) =>
        !view.all.includes("Full session") &&
        view.all.includes("fixture forkSession") &&
        // Tab titles don't fit 48 columns, so the end may be cut.
        /fork of second dail/i.test(view.all),
    );
  });

  await driver.step("Core transcript after search and prompt", ["14-core-transcript"], async () => {
    await switchTo(primary, (view) => view.all.includes("Wterm assistant reply #520"));
    driver.send("C-f");
    await driver.visible("search", "Search sessions");
    driver.send("Tab", "-l", searchNeedle);
    await driver.visible("search-query", searchNeedle);
    driver.send("Enter");
    await driver.visible("search-hit", "Search sessions", "Historical checkpoint #120");
    driver.send("Enter");
    await driver.observe(
      "search-jump",
      (view) => !view.all.includes("Search sessions") && view.all.includes("checkpoint #120"),
    );
    driver.send("C-f");
    await driver.visible("reload", "Search sessions", trimLabel);
    driver.send("C-l");
    await driver.observe(
      "reloaded",
      (view) => view.all.includes("Search sessions") && !view.all.includes(trimLabel),
    );
    driver.send("Escape");
    await driver.observe(
      "tail-restored",
      (view) => !view.all.includes("Search sessions") && view.all.includes("reply #520"),
    );
    const offset = await command(prompt);
    await driver.logged("prompt receipt", offset, /action=autoPrompt receipt=\d+\s*\n/);
    assert(hasNewPromptReceipt(driver.log(), offset), "the prompt receipt did not advance");
    await publish();
    const view = await driver.capture(
      "14-core-transcript",
      ({ all }) => all.includes(prompt) && all.includes("live SSE update #521"),
    );
    assert(!view.all.includes(trimLabel), "transcript is still trimmed");
    assert(
      view.all.indexOf(prompt) < view.all.indexOf("live SSE update #521"),
      "prompt not in place above its reply",
    );
  });

  await driver.step("Side chat opens empty", ["01-btw-empty"], async () => {
    await command("/btw");
    await driver.capture(
      "01-btw-empty",
      ({ panel }) =>
        panel.includes(emptyHint) && panel.includes(badge) && panel.includes(placeholder),
    );
  });

  await driver.step("Typing survives a live main update (T1, T2)", [], async () => {
    const offset = driver.log().length;
    const bytes = driver.context.pty.rawBytes().length;
    await driver.type("concurrency");
    await publish();
    await driver.type(" now");
    const view = await driver.observe("typed-over-update", ({ panel }) => panel.includes(typed));
    assert.doesNotMatch(driver.log().slice(offset), /action=\w*sideChat/i, "typing sent a command");
    assert.equal(
      clipboardWrites(driver.context.pty.rawBytes().subarray(bytes)).length,
      0,
      "typing copied text",
    );
    assert(!view.all.includes("Copied"), "typing showed the copy notice");
    driver.send("Enter");
    await driver.observe("answer-1", ({ panel }) => panel.includes("Fixture answer 1"));
    assert(driver.screen().panel.includes("You: " + typed), "submitted text lost a character");
  });

  await driver.step("Second turn wraps Markdown whole", ["03-btw-answered"], async () => {
    await ask(longQuestion, 2);
    const view = await driver.capture(
      "03-btw-answered",
      ({ panel }) => panel.includes("Fixture answer 2") && panel.includes(placeholder),
    );
    const answer = view.panel.slice(view.panel.indexOf("Fixture answer 2"));
    assert(!view.panel.includes("**Fixture answer"), "Markdown shown as source");
    assert(
      answer.includes(longQuestion.replace(/[*`]/g, "")),
      "answer clipped or wrapped inside a word",
    );
    assert(view.panel.includes("You: Explain which"), "second question missing");
  });

  await driver.step("Copy keeps the input usable", ["05-btw-copy"], async () => {
    await driver.type(draft);
    await driver.observe("copy-draft", ({ panel }) => panel.includes(draft));
    const offset = driver.context.pty.rawBytes().length;
    driver.send("C-y");
    await driver.capture(
      "05-btw-copy",
      ({ all, panel }) => all.includes("Copied") && panel.includes(draft),
    );
    // The harness denies the UI the macOS pasteboard, so the terminal receives the text instead.
    assert.deepEqual(clipboardWrites(driver.context.pty.rawBytes().subarray(offset)), [
      `**Fixture answer 2**\n\n${longQuestion}`,
    ]);
    driver.send(...Array.from(draft, () => "BSpace"));
    await driver.observe("copy-draft-cleared", ({ panel }) => panel.includes(placeholder));
  });

  await driver.step("Held answer leaves the session live", ["02-btw-pending"], async () => {
    const offset = driver.log().length;
    await driver.type(heldQuestion);
    driver.send("Enter");
    await driver.logged("held answer", offset, /fixture-side-chat-held/);
    await driver.observe("thinking", ({ panel }) => panel.includes("Thinking..."));
    await publish();
    await driver.capture(
      "02-btw-pending",
      ({ main, panel }) =>
        panel.includes("Thinking...") && (!driver.split || main.includes(heldUpdate)),
    );
    assert(!driver.log().slice(offset).includes("fixture-side-chat-released"), "answer came early");
    driver.signalFixture();
    await driver.logged("released answer", offset, /fixture-side-chat-released/);
    await driver.observe(
      "answer-3",
      ({ panel }) => panel.includes("Fixture answer 3") && !panel.includes("Thinking..."),
    );
  });

  await driver.step("New thread, then Escape leaves the main turn alone", [], async () => {
    const offset = driver.log().length;
    driver.send("C-n");
    await driver.logged("closed thread", offset, /action=closeSideChat/);
    await driver.observe("new-thread", ({ panel }) => panel.includes(emptyHint));
    driver.send("Escape");
    const view = await driver.observe(
      "side-chat-closed",
      ({ panel, main }) => panel === "" && main.includes(heldUpdate),
    );
    for (const text of ["Fixture answer", "Explain which", "[hold]", "You: ", "to interrupt"])
      assert(!view.main.includes(text), `main transcript shows "${text}"`);
    assert(view.main.includes("Interrupt turn"), "main turn no longer running");
    assert(!driver.log().includes("action=interruptTurn"), "Escape interrupted the main turn");
  });

  await driver.step("Compact refuses while a turn runs", ["07-compact-busy"], async () => {
    assert(driver.screen().all.includes("Interrupt turn"), "no running turn before /compact");
    await command("/compact");
    const view = await driver.capture("07-compact-busy", ({ all }) => saysTurnIsRunning(all));
    assert(!view.all.includes("Session compacted"), "compacted during a running turn");
  });

  await driver.step("Close ends the turn and stays listed", ["10-close"], async () => {
    const offset = await command("/close");
    await driver.capture("10-close", ({ all }) => all.includes("Session closed (reloadable)"));
    assert.match(driver.log().slice(offset), /action=closeSession/);
    const view = await openPicker("close-picker");
    assert(view.all.includes(primary) && !view.all.includes("Show archived"), "closed row hidden");
    driver.send("Escape");
    await driver.observe("close-picker-gone", ({ all }) => !all.includes(picker));
  });

  await driver.step("Compact reports its result", ["06-compact-success"], async () => {
    const before = count(driver.screen().all, "Session compacted");
    const offset = await command("/compact");
    await driver.logged("compact receipt", offset, /action=compactSession/);
    await driver.capture(
      "06-compact-success",
      ({ all }) =>
        count(all, "Session compacted") > before && !all.includes("Compaction queued"),
    );
  });

  let refusedFork = "";
  await driver.step("Unsupported fork keeps the parent open", ["09-fork-refusal"], async () => {
    await command("/fork");
    await driver.visible("fork-refusal-dialog", "Fork session", "Full session");
    const offset = driver.log().length;
    driver.send("Enter");
    // Keep the notice even at a grid where the refusal reason never appears.
    refusedFork = (await driver.observe("fork-notice", ({ raw }) => / x +\u2503/.test(raw))).all;
    const view = await driver.capture(
      "09-fork-refusal",
      ({ all }) => !all.includes("Full session") && all.includes("This agent can't copy a session."),
    );
    assert(view.all.includes("Session compacted"), "parent transcript replaced");
    assert(!driver.log().slice(offset).includes("fixture-forked"), "refused fork made a child");
  });

  await driver.step("Fork refusal notice is not a raw status", [], async () => {
    assert(refusedFork, "no fork notice seen");
    assert.doesNotMatch(refusedFork, /UnexpectedStatus|\b409\b/, "notice shows a raw HTTP status");
  });

  await driver.step("Archive asks first", ["11-archive-dialog"], async () => {
    const offset = await command("/archive");
    const dialog = ({ all }: ScreenView): boolean =>
      ["Archive this session permanently?", "Cancel", "Archive permanently"].every((text) =>
        all.includes(text),
      );
    await driver.capture("11-archive-dialog", dialog);
    driver.send("Enter");
    await driver.observe("archive-cancelled", ({ all }) => !all.includes("Archive permanently"));
    await Bun.sleep(500);
    assert(!driver.log().slice(offset).includes("action=archiveSession"), "Cancel archived");
    await command("/archive");
    await driver.observe("archive-again", dialog);
    driver.send("Down", "Enter");
    await driver.logged("archive receipt", offset, /action=archiveSession/);
    await driver.visible("archived", "Session archived");
  });

  await driver.step("Picker hides the archived row", ["12-picker-archived-hidden"], async () => {
    await openPicker("archived-picker");
    const view = await driver.capture("12-picker-archived-hidden", ({ all }) =>
      all.includes("Show archived (1)"),
    );
    assert(view.all.includes(second), "live rows missing");
    assert(!/· ended/.test(view.raw), "archived row still listed");
  });

  await driver.step("Picker shows it on request", ["13-picker-archived-shown"], async () => {
    if (!driver.screen().all.includes(picker)) await openPicker("archived-picker-again");
    driver.send("a");
    await driver.capture(
      "13-picker-archived-shown",
      ({ raw, all }) => all.includes("Hide archived") && /Daily fixture.*· ended/.test(raw),
    );
    driver.send("Escape");
    await driver.observe("archived-picker-gone", ({ all }) => !all.includes(picker));
  });

  await driver.step("Refused question keeps its draft", ["04-btw-error"], async () => {
    await command("/btw");
    await driver.observe("archived-side-chat", ({ panel }) => panel.includes(emptyHint));
    await driver.type(archivedQuestion);
    driver.send("Enter");
    await driver.capture("04-btw-error", ({ panel }) => {
      const failure = panel.indexOf("Error: This session is archived.");
      return failure >= 0 && panel.indexOf(flatten(archivedQuestion), failure) > failure;
    });
    driver.send("Escape");
    await driver.observe("error-side-chat-closed", ({ panel }) => panel === "");
  });
}
