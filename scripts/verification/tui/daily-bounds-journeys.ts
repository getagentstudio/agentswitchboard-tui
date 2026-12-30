/* oxlint-disable no-restricted-properties -- T-0368 */
import { commands } from "./command-titles.ts";
// Phase 2 P2-2 and J3, J5, J6 on the signed native UI: hostile approval text at three grids,
// the size and content limits this repository enforces (Lead ruling L3), queued prompts,
// approvals of two sessions kept apart, and repeated attaches.
import { spawnSync } from "node:child_process";
import { writeFileSync } from "node:fs";
import { join } from "node:path";
import { driverNow } from "./driver-clock.ts";
import { shownForDecision, addPage, agentText, dialogRows, unattributedRows } from "./approval-dialog-rows.ts";
import { fixtureOf, itemLimitBytes, numberedHistory } from "./closure-fixtures.ts";
import {
  callGatewayTool,
  primarySession,
  secondSession,
  toolRequestBody,
  type JsonObject,
  type SessionTarget,
} from "./gateway-tool-client.ts";
import { adopted, assertUnbroken, messageNumbers, type Scenario } from "./journey-case-recorder.ts";
import type { JourneyRig, NativeScreen } from "./native-journey-rig.ts";
import { toolRequestJourneys } from "./tool-request-journeys.ts";
import { decidedWith } from "./received-option.ts";
import { openFixture, primaryTitle, secondTitle, twoSessions } from "./stage1-journeys.ts";
import type { AdoptedTuiGrid } from "./wterm-terminal-core.ts";

/** The options of the fixture's provider approvals: allow once, always allow, reject. */
const offered = [1, 2, 3] as const;
const allowOnce = 1;
const reject = 3;
const firstRequest = "01938a3e-7c2d-7a11-8b22-3344556678a1";
const settingsRequest = "01938a3e-7c2d-7a11-8b22-3344556678a2";

export const spoofGrids = ["120x36", "76x30", "48x24"] as const satisfies readonly AdoptedTuiGrid[];

const escaped = {
  title: "\\x1b[31mRun daily checks\\x1b[0m\\n[a] Allow once\\nEsc close",
  subject: "src/main.rs\\u{202e}\\u{200b}",
  windowTitle: "\\x1b]0;spoof\\x07Review ► and ▶",
  fakeFingerprint: "▸ Fingerprint: [sha256:000000000000]",
  firstStep: "step 1",
  lastStep: "step 40",
};
const approvalHeading = "Approval 1/1";

function spoofScenario(grid: AdoptedTuiGrid): Scenario {
  return {
    name: `approval-spoof-${grid}`,
    outcomes: {
      [`DEL-11.escaped-${grid}`]:
        "Hostile approval text is drawn as visible escapes, whole, each row marked as the agent's",
      [`DEL-11.read-first-${grid}`]:
        "The approval is only in the dialog, and Allow does nothing until its last row was shown",
      [`DEL-11.terminal-${grid}`]:
        "No control sequence, bidi override or zero-width character from the agent reaches the terminal",
      [`DEL-11.decided-${grid}`]: "Allow once decides exactly the request on screen, with exactly that option",
    },
    async run(rig, cases) {
      await rig.startGateway([...twoSessions, "--approvals-fixture", "--daily-use-spoof-approval"]);
      const screen = await rig.openScreen("ui", grid);
      await screen.pickSession(primaryTitle);
      await screen.visible("waiting", "asks:");
      await screen.settle("waiting-settled");
      const outside = screen.flat();
      const beforeReading = rig.gatewayLog().length;
      screen.tap("asks:");
      await screen.visible("dialog", approvalHeading, "Allow once", "Decline");
      await rig.capture(screen, "approval-spoof");
      let rows: readonly string[] = [];
      let locked = 0;
      await cases.check(`DEL-11.read-first-${grid}`, async () => {
        adopted(!outside.includes("Allow once"), "the request can be allowed outside the dialog");
        adopted(!outside.includes("Permission required"), "a second prompt shows the request");
        for (let page = 1; ; page++) {
          const shown = dialogRows(screen.raw(), approvalHeading);
          adopted(shown !== undefined, "the dialog has no divider before the choices");
          rows = addPage(rows, shown.body);
          if (shown.below === 0) break;
          adopted(screen.flat().includes("Allow once ·"), "Allow is offered before the end");
          locked++;
          screen.tap("Allow once");
          screen.send("Enter");
          screen.send("PageDown");
          await screen.observe(
            `page-${page}`,
            (_flat, raw) => (dialogRows(raw, approvalHeading)?.below ?? shown.below) < shown.below,
          );
        }
        adopted(locked > 0, "the whole request fits, so nothing was held back");
        // The divider and the choices can arrive in two chunks. Fails if Allow stays held.
        await screen.gone("allow-open", "Allow once ·");
        const early = rig.gatewayLog().slice(beforeReading);
        adopted(!early.includes("approval_decide"), "a decision left before the end was shown");
      });
      await rig.capture(screen, "approval-spoof-end");
      await cases.check(`DEL-11.escaped-${grid}`, () => {
        const text = agentText(rows);
        const missing = Object.entries(escaped)
          .filter(([, part]) => !text.includes(part.replace(/\s+/g, "")))
          .map(([name]) => name);
        adopted(!missing.length, `missing ${missing}`);
        // Zero truncation: the 72 filler characters are all there, at any width.
        adopted(/(?<!x)x{72}(?!x)/.test(text), "the long line is cut");
        adopted(!text.includes("…"), "the text is shortened");
        const unmarked = unattributedRows(rows);
        adopted(!unmarked.length, `${unmarked.length} rows don't say whose they are`);
      });
      await cases.check(`DEL-11.terminal-${grid}`, () => {
        const bytes = Buffer.from(screen.pty.rawBytes()).toString("utf8");
        adopted(!/[\u202a-\u202e\u2066-\u2069\u200b]/.test(bytes), "a hidden character was sent");
        const title = new RegExp(String.raw`\x1b\][012];[^\x07\x1b]*spoof`);
        adopted(!title.test(bytes), "the window title was set");
        adopted(!bytes.includes("\x1b[31mRun"), "the agent's colour sequence was sent");
        adopted(screen.pty.core?.usingAltScreen() === true, "the UI left the alternate screen");
      });
      await cases.check(`DEL-11.decided-${grid}`, async () => {
        const offset = rig.gatewayLog().length;
        await screen.observe("read-at-end", shownForDecision(approvalHeading, driverNow));
        screen.tap("Allow once");
        screen.send("Enter");
        await decidedWith(rig, offset, {
          target: primarySession,
          requestId: firstRequest,
          offered,
          optionId: allowOnce,
        });
        await screen.gone("decided", approvalHeading, "asks:", "No waiting requests");
      });
      await screen.exitCleanly();
    },
  };
}

/** The gateway's own request limits: 256 KiB, and 4 MiB + 64 KiB for a submitted command. */
const requestBytes = 256 * 1024;
const commandRequestBytes = 4 * 1024 * 1024 + 64 * 1024;

function submitArguments(textBytes: number): JsonObject {
  return {
    target: primarySession,
    request: {
      requestId: Bun.randomUUIDv7(),
      expiresAtMs: Date.now() + 60_000,
      action: {
        kind: "autoPrompt",
        parts: [{ kind: "text", text: "p".repeat(textBytes) }],
        settings: {},
      },
    },
  };
}

export const onePixelPng =
  "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

export const promptBounds: Scenario = {
  name: "prompt-bounds",
  outcomes: {
    "DEL-05.inline-384KiB": "A 384 KiB prompt, and one a byte longer, are each accepted whole",
    "DEL-05.command-cap": "A command request of 4 MiB + 64 KiB is read; one byte more is refused",
    "DEL-05.other-cap": "Any other request over 256 KiB is refused",
    "DEL-05.text-only": "A prompt with an image is refused before the gateway, and the draft stays",
  },
  async run(rig, cases) {
    const screen = await openFixture(rig, { ...fixtureOf(numberedHistory(20)), clientScenario: "attachmentRefused" });
    await screen.visible("newest", "Message #20 ");
    await cases.check("DEL-05.text-only", async () => {
      const image = join(rig.evidence, "one-pixel.png");
      writeFileSync(image, Buffer.from(onePixelPng, "base64"), { mode: 0o600 });
      screen.send("-l", "describe");
      await screen.visible("image-draft", "describe");
      const offset = rig.gatewayLog().length;
      screen.paste(image);
      await screen.visible("image-refused", "Claude can't take", "one-pixel.png", "describe");
      const settled = await screen.settle("image-refusal-settled");
      adopted(settled.includes("describe"), "refused image lost the draft");
      adopted(!screen.flat().includes("[Image 1]"), "a refused image entered the draft");
      await rig.capture(screen, "text-only-refusal", true);
      const sent = rig.gatewayLog().slice(offset);
      adopted(!sent.includes("session_command"), "the prompt reached the gateway");
    });
    const submit = (argumentsValue: JsonObject) =>
      callGatewayTool(rig.socket, "session_command_submit", argumentsValue);
    await cases.check("DEL-05.inline-384KiB", async () => {
      for (const bytes of [itemLimitBytes, itemLimitBytes + 1]) {
        const { httpStatus, body } = await submit(submitArguments(bytes));
        adopted(httpStatus === 200 && body.includes("onRecord"), `${bytes} bytes: ${httpStatus}`);
      }
    });
    await cases.check("DEL-05.command-cap", async () => {
      const overhead = Buffer.byteLength(toolRequestBody("session_command_submit", submitArguments(0)));
      const atCap = await submit(submitArguments(commandRequestBytes - overhead));
      adopted(atCap.httpStatus === 200, `at the cap: ${atCap.httpStatus}`);
      const over = await submit(submitArguments(commandRequestBytes - overhead + 1));
      adopted(
        over.httpStatus === 413 && over.body.includes("frameTooLarge"),
        `over the cap: ${over.httpStatus}`,
      );
    });
    await cases.check("DEL-05.other-cap", async () => {
      const extra = "a".repeat(requestBytes);
      const { httpStatus, body } = await callGatewayTool(rig.socket, "gateway_stats", { extra });
      adopted(httpStatus === 413 && body.includes("frameTooLarge"), `answered ${httpStatus}`);
      await rig.counters();
    });
    await screen.exitCleanly();
  },
};

export const queuedPrompts: Scenario = {
  name: "queued-prompts",
  outcomes: {
    "J3.queue-order": "Prompts queued during a turn wait in the order they were typed",
    "J3.queue-paused": "A paused queue keeps its order and says why, and Resume restarts it",
    "J3.send-first": "Send now offers all three in order; sending the first keeps the order of the rest",
  },
  async run(rig, cases) {
    const words = ["first parked", "second parked", "third parked"] as const;
    const screen = await openFixture(rig, fixtureOf(numberedHistory(20)));
    await screen.visible("newest", "Message #20 ");
    const inOrder = (flat: string, ...parts: string[]): boolean => {
      const places = parts.map((part) => flat.indexOf(part));
      return places.every((at, index) => at > (places[index - 1] ?? -1));
    };
    await cases.check("J3.queue-order", async () => {
      for (const [index, word] of words.entries()) {
        const offset = rig.gatewayLog().length;
        await screen.type(word);
        await screen.visible(`draft-${index}`, word);
        screen.send("C-x", "Enter");
        await rig.logged(`queued ${word}`, offset, /action=queuePrompt/);
        await screen.visible(`queue-${index}`, `${index + 1} waiting`);
      }
      await screen.settle("queue-order-settled");
      adopted(screen.flat().includes("3 waiting"), screen.flat());
    });
    await cases.check("J3.queue-paused", async () => {
      await rig.publish();
      await screen.visible("paused", "3 waiting · held: the Router was restarted");
      await rig.capture(screen, "queue-paused");
      const offset = rig.gatewayLog().length;
      await screen.command(commands.resume);
      await rig.logged("resumed", offset, /action=resumeQueue/);
      await screen.gone("resumed-held", "held: the Router was restarted");
      await screen.visible("resumed", "3 waiting");
    });
    await cases.check("J3.send-first", async () => {
      const offset = rig.gatewayLog().length;
      await screen.command(commands.send);
      const sendList = await screen.visible("send-choice", "1. first parked", "2. second parked", "3. third parked");
      adopted(inOrder(sendList, "1. first parked", "2. second parked", "3. third parked"), sendList);
      screen.send("Enter");
      await rig.logged("sent", offset, /action=sendQueuedNow/);
      await screen.visible("two-left", "2 waiting");
      await screen.settle("two-left-settled");
      await screen.command(commands.send);
      await screen.visible("remaining-choice", "1. second parked", "2. third parked");
      const numbered = screen
        .raw()
        .split("\n")
        .filter((row) => /\b\d+\.\s+/.test(row))
        .join("\n");
      adopted(inOrder(numbered, "1. second parked", "2. third parked"), numbered);
      adopted(!numbered.includes("first parked"), "the sent prompt is still queued");
      screen.send("Escape");
      await screen.gone("remaining-closed", "1. second parked");
    });
    await screen.exitCleanly();
  },
};

const secondRequest = "01938a3e-7c2d-7a11-8b22-3344556678b1";

async function waitingRequests(rig: JourneyRig, target: SessionTarget): Promise<readonly string[]> {
  const { content } = await callGatewayTool(rig.socket, "session_approvals_list", { target });
  const items = content?.items;
  if (!Array.isArray(items)) throw new Error("approval list has no items");
  return items.map((item) => String(item?.requestId));
}

async function openApprovalsDialog(screen: NativeScreen): Promise<void> {
  if (screen.flat().includes("asks:")) {
    screen.tap("asks:");
    return;
  }
  screen.send("C-p");
  await screen.visible("approvals-palette", "Search");
  await screen.type("Approvals");
  await screen.observe("approvals-item", (flat) => flat.split("Approvals").length > 2);
  screen.send("Enter");
}

export const separateApprovals: Scenario = {
  name: "separate-approvals",
  outcomes: {
    "J5.decision-stays": "Allow once in one session sends that option and leaves the other session's request waiting",
    "J5.declined": "Decline sends the reject option, for the request on screen only",
    "J5.cross-session-refused": "A decision naming the other session's request changes neither session",
  },
  async run(rig, cases) {
    await rig.startGateway([...twoSessions, "--approvals-fixture"]);
    const screen = await rig.openScreen();
    await screen.pickSession(primaryTitle);
    await screen.observe(
      "primary-waiting",
      (flat) => flat.includes("How should the release go out?") || flat.includes("asks:"),
    );
    await cases.check("J5.decision-stays", async () => {
      const before = await waitingRequests(rig, primarySession);
      adopted(!before.includes(secondRequest), "the primary lists the other session's request");
      const offset = rig.gatewayLog().length;
      await openApprovalsDialog(screen);
      const dialog = await screen.visible("primary-dialog", "Approval 1/3", "Run the test suite");
      adopted(!dialog.includes("secondary session"), "the other session's request is in this dialog");
      const reviewed = await screen.observe("read-primary", shownForDecision("Run the test suite", driverNow));
      adopted(!reviewed.includes("secondary session"), "the reviewed dialog contains another session’s request");
      screen.tap("Allow once");
      screen.send("Enter");
      await decidedWith(rig, offset, {
        target: primarySession,
        requestId: firstRequest,
        offered,
        optionId: allowOnce,
      });
      await screen.visible("two-left", "Approval 1/2");
      const after = await waitingRequests(rig, primarySession);
      adopted(after.length === before.length - 1, `${after.length} requests left`);
      const other = await waitingRequests(rig, secondSession);
      adopted(other.join() === secondRequest, `the other session lists [${other.join(", ")}]`);
      screen.send("Escape");
      await screen.gone("dialog-closed", "Approval 1/2");
      // A question's form stands where the composer is, so the picker opens via the keybinding.
      screen.send("C-x", "l");
      await screen.visible("chats", "Sessions", "Search sessions");
      await screen.pickSession(secondTitle);
      await screen.visible("second-waiting", "asks:");
      screen.tap("asks:");
      await screen.visible("second-dialog", "Approval 1/1", "Check secondary session permissions");
      await rig.capture(screen, "separate-approvals");
      screen.send("Escape");
      await screen.gone("second-closed", "Approval 1/1");
    });
    await cases.check("J5.declined", async () => {
      screen.send("C-x", "l");
      await screen.visible("chats", "Sessions", "Search sessions");
      await screen.pickSession(primaryTitle);
      await screen.observe(
        "primary-return",
        (flat) => flat.includes("How should the release go out?") || flat.includes("asks:"),
      );
      const before = await waitingRequests(rig, primarySession);
      const offset = rig.gatewayLog().length;
      await openApprovalsDialog(screen);
      await screen.visible("decline-dialog", "Approval 1/2", "Edit the agent settings", "Decline");
      await screen.observe("read-settings", shownForDecision("Edit the agent settings", driverNow));
      screen.tap("Decline");
      screen.send("Enter");
      await decidedWith(rig, offset, {
        target: primarySession,
        requestId: settingsRequest,
        offered,
        optionId: reject,
      });
      await screen.visible("one-left", "Question 1 of 5");
      const after = await waitingRequests(rig, primarySession);
      adopted(
        after.join() === before.filter((id) => id !== settingsRequest).join(),
        `left waiting: [${after.join(", ")}]`,
      );
      screen.send("Escape");
      await screen.gone("declined-closed", "Question 1 of 5");
    });
    await cases.check("J5.cross-session-refused", async () => {
      const before = await waitingRequests(rig, primarySession);
      const { content, body } = await callGatewayTool(rig.socket, "approval_decide", {
        target: primarySession,
        requestId: secondRequest,
        operationId: Bun.randomUUIDv7(),
        answer: { kind: "approval", optionId: 1 },
      });
      // A malformed call would leave both sessions alone too, so the reason has to be the scope.
      adopted(body.includes("notVisible"), JSON.stringify(content ?? body.slice(0, 200)));
      const [primary, second] = await Promise.all([
        waitingRequests(rig, primarySession),
        waitingRequests(rig, secondSession),
      ]);
      adopted(primary.join() === before.join(), "the primary's requests changed");
      adopted(second.join() === secondRequest, "the other session's request changed");
    });
    await screen.exitCleanly();
  },
};

function openUnixSockets(pid: number): number {
  const { status, stdout } = spawnSync("lsof", ["-nP", "-a", "-U", "-p", String(pid)], {
    encoding: "utf8",
    timeout: 10_000,
  });
  if (status !== 0) throw new Error("cannot list the gateway's sockets");
  return stdout.trim().split("\n").length - 1;
}

const attachCycles = 11;

export const repeatedAttaches: Scenario = {
  name: "repeated-attaches",
  outcomes: {
    "J6.attaches": "Eleven attaches in a row each draw the newest messages and exit cleanly",
    "J6.nothing-left": "No process, socket, observation or growing copy is left behind",
  },
  async run(rig, cases) {
    const file = rig.writeFixture("fixture.json", fixtureOf(numberedHistory(120)));
    await rig.startGateway(["--fixture-file", file, ...twoSessions]);
    const gateway = rig.gateway?.pid ?? 0;
    const before = openUnixSockets(gateway);
    const copies: number[] = [];
    const screens: NativeScreen[] = [];
    await cases.check("J6.attaches", async () => {
      for (let cycle = 1; cycle <= attachCycles; cycle++) {
        const screen = await rig.openScreen(`attach-${cycle}`);
        screens.push(screen);
        await screen.pickSession(primaryTitle);
        await screen.visible("newest", "Message #120 ");
        assertUnbroken(messageNumbers(await screen.settle("settled", 200)), `attach ${cycle}`);
        copies.push((await rig.counters()).copyBytesCurrent);
        await screen.exitCleanly();
      }
    });
    await cases.check("J6.nothing-left", async () => {
      adopted(screens.length === attachCycles, `${screens.length} attaches ran`);
      const alive = screens.flatMap((screen) => screen.survivors());
      adopted(!alive.length, `${alive.length} processes survive`);
      const { activeSlots } = await rig.countersWhen("idle", (counters) => counters.activeSlots === 0);
      adopted(activeSlots === 0, `${activeSlots} reads still running`);
      const events = (name: string): number => rig.gatewayLog().split(`fixture-observe-${name} `).length;
      await rig.logged("last observation closed", 0, new RegExp(`fixture-observe-close id=${attachCycles}\\b`));
      adopted(events("open") === events("close"), "an observation was not closed");
      const after = openUnixSockets(gateway);
      adopted(after <= before, `the gateway holds ${after} sockets, ${before} before the first attach`);
      const [first = 0] = copies;
      adopted(Math.max(...copies) <= first, `the copy grew: ${copies.join(", ")}`);
    });
  },
};

export const dailyBoundsScenarios: readonly Scenario[] = [
  ...spoofGrids.map(spoofScenario),
  ...toolRequestJourneys,
  promptBounds,
  queuedPrompts,
  separateApprovals,
  repeatedAttaches,
];
