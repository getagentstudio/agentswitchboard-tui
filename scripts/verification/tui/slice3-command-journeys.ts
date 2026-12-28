import { commands } from "./command-titles.ts";
// The Slice 3 command journeys, in the one order the daily fixture allows: script batches come
// before any "Session compacted" notice, and archiving the primary session comes last.
import assert from "node:assert/strict";
import { hasNewPromptReceipt } from "./prompt-receipt.ts";
import { buildMultipageFixture, searchNeedle, trimLabel } from "./native-tui-harness.ts";
import {
  saysTurnIsRunning,
  sourceChatVisible,
  type CommandDriver,
  type ScreenView,
} from "./slice3-command-driver.ts";

const picker = "Sessions";
const primary = "Daily fixture";
const second = "Second daily session";
const prompt = "Verify native wterm prompt roundtrip";
const typed = "concurrency now";
const heldUpdate = "Live update after the question";

/** Keep the three recorded live batches in order. */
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
    driver.send("-l", "/sessions", "Enter");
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

  await driver.step("A side question requires words", ["01-btw-empty"], async () => {
    const offset = await command("/btw");
    await driver.capture("01-btw-empty", ({all}) => all.includes("Write your question after /btw.") && all.includes("/btw"));
    assert(!driver.log().slice(offset).includes("action=forkSession"));
    driver.send("BSpace","BSpace","BSpace","BSpace");
  });

  await driver.step("A side question runs once in its own tab", ["02-btw-fork","03-btw-prompt"], async () => {
    const offset = await command("/btw " + typed);
    await driver.logged("question fork", offset, /fixture-forked child=/);
    await driver.capture("02-btw-fork", ({all}) => all.includes("fixture forkSession"));
    await driver.logged("question prompt", offset, /action=autoPrompt/);
    await driver.capture("03-btw-prompt", ({all}) => all.includes(typed));
    const log = driver.log().slice(offset);
    for (const action of ["forkSession","renameSession","autoPrompt"]) assert.equal(count(log, "action=" + action), 1);
    assert(!log.includes("action=sideChat"));
    driver.send("C-p", "-l", commands.source);
    await driver.observe("source-command", ({all}) => all.split(commands.source).length > 2);
    driver.send("Enter");
    await driver.observe("source-chat", ({raw, all}) => sourceChatVisible(raw, typed) && !all.includes(commands.source));
  });

  await driver.step("Whole fork opens the child", ["08-fork-success"], async () => {
    await command("/fork");
    await driver.visible("fork-dialog", commands.fork, "Full session");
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
    driver.send("-l", "/search", "Enter");
    await driver.visible("search", commands.search);
    driver.send("-l", searchNeedle);
    await driver.visible("search-query", searchNeedle);
    driver.send("Enter");
    await driver.visible("search-hit", commands.search, "Historical checkpoint #120");
    driver.send("Enter");
    await driver.observe(
      "search-jump",
      (view) => !view.all.includes(commands.search) && view.all.includes("checkpoint #120"),
    );
    driver.send("-l", "/search", "Enter");
    await driver.visible("reload", commands.search, trimLabel);
    driver.tap("Reload live tail");
    await driver.observe(
      "reloaded",
      (view) => view.all.includes(commands.search) && !view.all.includes(trimLabel),
    );
    driver.send("Escape");
    await driver.observe(
      "tail-restored",
      (view) => !view.all.includes(commands.search) && view.all.includes("reply #520"),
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

  await driver.step("Compact refuses while a turn runs", ["07-compact-busy"], async () => {
    assert(driver.screen().all.includes("Interrupt turn"), "no running turn before /compact");
    await command("/compact");
    const view = await driver.capture("07-compact-busy", ({ all }) => saysTurnIsRunning(all));
    assert(!view.all.includes("Session compacted"), "compacted during a running turn");
  });

  await driver.step("Close ends the turn and stays listed", ["10-close"], async () => {
    const offset = await command("/close");
    await driver.logged("close receipt", offset, /action=closeSession/);
    await driver.capture("10-close", ({ all }) => all.includes("Enter opens it again.") && !all.includes("Interrupt turn"));
    assert.match(driver.log().slice(offset), /action=closeSession/);
    const view = await openPicker("close-picker");
    assert(view.all.includes(primary) && !view.all.includes("Show archived"), "closed row hidden");
    driver.send("Escape");
    await driver.observe("close-picker-gone", ({ all }) => !all.includes(picker));
    await driver.visible("closed", "Enter opens it again.");
    driver.send("Enter");
    await driver.logged("reopened", offset, /action=reopenSession/);
    await driver.observe("open-again", ({all})=>!all.includes("Enter opens it again."));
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
    await driver.visible("fork-refusal-dialog", commands.fork, "Full session");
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
      ["Archive this chat?", "It can't go on after that.", "Cancel"].every((text) =>
        all.replace(/ go on esc after that\./, " go on after that.").includes(text),
      );
    await driver.capture("11-archive-dialog", dialog);
    driver.send("Escape");
    await driver.observe("archive-cancelled", ({ all }) => !all.includes("Archive this chat?"));
    await Bun.sleep(500);
    assert(!driver.log().slice(offset).includes("action=archiveSession"), "Cancel archived");
    await command("/archive");
    await driver.observe("archive-again", dialog);
    driver.send("Enter");
    await driver.logged("archive receipt", offset, /action=archiveSession/);
    await driver.visible("archived", "Archived.");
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
    driver.tap("Show archived");
    await driver.capture(
      "13-picker-archived-shown",
      ({ raw, all }) => all.includes("Hide archived") && /Daily fixture.*· ended/.test(raw),
    );
    driver.send("Home");
    await driver.observe("archived-selected", ({raw})=>/> Daily fixture.*· ended/.test(raw));
    driver.send("Enter");
    await driver.observe("archived-picker-gone", ({ all }) => !all.includes(picker));
  });

  await driver.step("An archived chat keeps the question", ["04-btw-error"], async () => {
    const text="/btw archived?";
    const offset=await command(text);
    await driver.capture("04-btw-error",({all})=>all.includes(text) && all.includes("This session is archived."));
    assert(!driver.log().slice(offset).includes("action=forkSession"));
  });
}
