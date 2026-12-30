import { commands } from "./command-titles.ts";
// The UI stays focused while an independent fixture publisher changes the session.
import { assistantItem, messageBody, fixtureOf, numberedHistory } from "./closure-fixtures.ts";
import { callGatewayTool, fixtureSession, primarySession } from "./gateway-tool-client.ts";
import { adopted, type Scenario } from "./journey-case-recorder.ts";
import { checkLostFrame, linkBanner, primaryTitle, secondTitle, twoSessions } from "./stage1-journeys.ts";

const requestId = "01938a3e-7c2d-7a11-8b22-3344556678b1";
const request = {
  kind: "providerApproval", requestId, sessionId: "01938a3e-7c2d-7a11-8b22-3344556677c2",
  offer: {
    title: "Read guide", subject: "docs/guide.md", description: null,
    options: [
      { id: 1, label: "Allow once", effect: "allow", lasts: { kind: "thisRequest" } },
      { id: 2, label: "Reject", effect: "decline", lasts: { kind: "thisRequest" } },
    ],
  },
  state: { kind: "waiting", status: "pending" },
  window: { raisedAt: "2026-12-11T10:00:00Z", deadline: "2026-12-11T11:00:00Z" },
};

const running = { kind: "turnChanged", state: "running", turnId: "external" };
const ended = { ...running, state: "ended" };
const scripts = {
  "approval-while-watching": [[{ kind: "raiseApproval", request }]],
  "approval-after-new": [
    [{ kind: "finishPrompt", createdSession: true }],
    [{ kind: "finishPrompt", createdSession: true }],
    [{ kind: "raiseApproval", request, createdSession: true, failFirst: true }],
  ],
  "router-restart": [[running], [{kind:"routerAway"}], [ended, {...assistantItem(3, messageBody("Answer during the restart")), turn:"external"}, {kind:"routerBack"}]],
  "turn-from-outside": [[running], [ended]],
  "reconnect-during-turn": [[running], [{ kind: "disconnectFollow" }], [ended]],
  "compact-after-end": [[{ kind: "finishPrompt" }]],
};
const outcomes = {
  "approval-while-watching": "An approval prompt line appears without input and disappears after another client answers",
  "approval-after-new": "The third prompt after /new shows the approval line even when the first approval read fails",
  "router-restart": "The next page brings back an answer that ended during the Router outage, without a key",
  "turn-from-outside": "An outside turn offers interrupt only while it runs",
  "reconnect-during-turn": "A fresh follow restores the running turn and receives its end",
  "compact-after-end": "Compact succeeds immediately once the turn goes idle",
};
const grids = ["120x36", "80x30", "48x24"] as const;

function journey(kind: keyof typeof scripts, grid: (typeof grids)[number]): Scenario {
  const name = kind + "-" + grid;
  return {
    name,
    outcomes: { [name]: outcomes[kind] },
    async run(rig, cases) {
      const file = rig.writeFixture("watched.json", { ...fixtureOf(numberedHistory(2)), liveScript: scripts[kind] });
      await rig.startGateway(["--fixture-file", file, ...twoSessions]);
      const screen = await rig.openScreen("ui", grid);
      await screen.pickSession(primaryTitle);
      await screen.visible("loaded", "Message #2");
      await rig.logged("follow subscribed", 0, /fixture-observe-open/);
      await cases.check(name, async () => {
        await rig.logged("initial approval read", 0, /fixture-observe-open[\s\S]*gateway-dispatch tool=session_approvals_list/);
        await screen.settle("initial-cut-settled");
        adopted(!/\bReady\b|\bRunning\b|esc interrupt|Interrupt turn|asks:|Review requests/.test(screen.flat()), "unexpected initial activity");
        if (kind === "approval-while-watching" || kind === "approval-after-new") {
          const created = kind === "approval-after-new";
          if (created) {
            await screen.type("/new");
            screen.send("Enter");
            await screen.gone("home", "Message #2");
            await screen.visible("home-agent", "Claude · Auto");
            adopted(!screen.flat().includes("on another Mac"), "Home showed retired remote label");
            for (const turn of [1, 2, 3]) {
              const offset = rig.gatewayLog().length;
              await screen.type("Prompt " + turn);
              screen.send("Enter");
              await rig.logged("prompt-" + turn, offset, /action=autoPrompt/);
              if (turn === 1) await rig.logged("child subscribed", offset, /fixture-observe-open/);
              await screen.visible("running-" + turn, "esc interrupt");
              if (turn < 3) {
                await rig.publish();
                await screen.gone("ended-" + turn, "esc interrupt");
              }
            }
          }
          const offset = rig.gatewayLog().length;
          await rig.publish();
          const hint = await rig.logged("approval hint", offset, /fixture-approval-hint session=(\S+)/);
          const session = hint[1] ?? "";
          adopted(created ? /^ses_daily_[a-f0-9-]+$/.test(session) : session === primarySession.sessionId,
            "hint belongs to another session");
          const target = fixtureSession(session);
          await rig.logged("early read", offset, created ? /fixture-approval-early .*failed=true/ : /fixture-approval-early .*failed=false/);
          await rig.logged("request visible", offset, /fixture-approval-visible/);
          await screen.visible("arrived", "Claude asks: approval needed");
          await rig.capture(screen, name + "-waiting", true);
          screen.tap("asks:");
          await screen.visible("open-request", "Read guide");
          const { body } = await callGatewayTool(rig.socket, "approval_decide", {
            target, requestId, operationId: Bun.randomUUIDv7(),
            answer: { kind: "approval", optionId: 1 },
          });
          adopted(body.includes("savedDecision"), "second client did not save the decision");
          await rig.logged("list after decision", offset, /tool=approval_decide[\s\S]*tool=session_approvals_list/);
          await screen.gone("decided-elsewhere", "asks:", "Read guide", "No waiting requests");
          await screen.type("draft after approval");
          await screen.visible("typing-again", "draft after approval");
          if (created) await screen.visible("still-running", "esc interrupt", "draft after approval");
          else await screen.settle("approval-cleared");
          adopted(!/Approvals unavailable|Requests not readable/.test(screen.flat()), "approval read failed");
        } else if (kind === "compact-after-end") {
          await screen.type("One prompt");
          screen.send("Enter");
          await screen.visible("busy", "esc interrupt");
          await rig.publish();
          await screen.gone("finished", "esc interrupt");
          const offset = rig.gatewayLog().length;
          await screen.command(commands.compact);
          await rig.logged("compact", offset, /action=compactSession/);
          await screen.visible("confirmed", "Session compacted");
        } else {
          await rig.publish();
          await screen.visible("external", "esc interrupt");
          await rig.capture(screen, name + "-running", true);
          if (kind === "router-restart") {
            await rig.publish();
            const loss = await screen.visible("router-down", linkBanner);
            checkLostFrame(loss);
            adopted(!loss.includes("esc interrupt"), "running hint shown while the Router was away");
            const offline = await screen.settle("router-down-settled");
            adopted(offline.includes(linkBanner) && !offline.includes("esc interrupt"), "the offline state did not hold");
            await rig.capture(screen, name + "-offline", true);
            const offset = rig.gatewayLog().length;
            await rig.publish();
            await rig.logged("resubscribe", offset, /fixture-observe-open/);
            await screen.visible("answered", "Answer during the restart");
            await screen.gone("restored", linkBanner, "esc interrupt");
          } else if (kind === "reconnect-during-turn") {
            const offset = rig.gatewayLog().length;
            await rig.publish();
            const lost = await screen.visible("link-lost", linkBanner);
            checkLostFrame(lost);
            // This outage heals on its own. Sample at resubscription instead of
            // asking the running animation to stop for a quiet interval.
            await rig.logged("new follow", offset, /fixture-observe-open/);
            const switching = screen.raw();
            if (switching.includes("Connection lost")) checkLostFrame(switching);
            const resumed = await screen.observe("resumed", (text) =>
              text.includes("esc interrupt") && !text.includes("Connection lost"));
            adopted(!/\bReady\b/.test(resumed), "retired idle banner shown after resuming an active turn");
          }
          if (kind !== "router-restart") await rig.publish();
          await screen.gone("ended", "esc interrupt");
          adopted(!rig.gatewayLog().includes("action=autoPrompt"), "the UI started the outside turn");
        }
        await rig.capture(screen, name + "-after", kind === "approval-after-new");
      });
      await screen.exitCleanly();
    },
  };
}

const backgroundTabs: Scenario = {
  name: "background-tabs",
  outcomes: { "background-tabs": "An open chat finishes behind the current one, then asks for help" },
  async run(rig, cases) {
    const file = rig.writeFixture("background.json", {
      ...fixtureOf(numberedHistory(2)), clientScenario: "backgroundTabs",
      liveScript: [[running], [ended], [running, { kind: "raiseApproval", request }]],
    });
    await rig.startGateway(["--fixture-file", file, ...twoSessions]);
    const screen = await rig.openScreen("ui", "120x36");
    const rowPair = (raw: string, title: string): [string, string] | undefined => {
      const lines = raw.split("\n");
      const at = lines.findIndex((row) => row.includes(title));
      return at >= 0 ? [lines[at] ?? "", lines[at + 1] ?? ""] : undefined;
    };
    await cases.check("background-tabs", async () => {
      await screen.pickSession(primaryTitle);
      await screen.visible("front", "Message #2");
      await rig.publish();
      await screen.visible("running", "esc interrupt");
      await screen.pickSession(secondTitle);
      await screen.visible("second", "Daily fixture assistant reply");
      screen.send("-l", "/sessions", "Enter");
      await screen.observe("behind-running", (_, raw) => {
        const pair = rowPair(raw, primaryTitle);
        return !!pair && pair[1].includes("Running");
      });
      await rig.publish();
      await screen.observe("behind-done", (_, raw) => {
        const pair = rowPair(raw, primaryTitle);
        return !!pair && !pair[1].includes("Running");
      });
      await rig.capture(screen, "behind-done", true);
      screen.send("Escape");
      await screen.gone("closed", "Search sessions");
      await rig.publish();
      await screen.settle("behind-waits-settled");
      await screen.visible("stays-second", "Daily fixture assistant reply");
      adopted(!screen.flat().includes("Read guide"), "a background approval opened a dialog");
      await rig.capture(screen, "behind-waits", true);
      screen.send("-l", "/sessions", "Enter");
      await screen.observe("behind-first", (flat, raw) => {
        const lines = raw.split("\n");
        const first = lines.findIndex((row) => row.includes(primaryTitle));
        const second = lines.findIndex((row) => row.includes(secondTitle));
        return flat.includes("Waiting (1)") &&
          raw.includes("Search sessions") &&
          first >= 0 &&
          (second < 0 || first < second) &&
          (lines[first + 1] ?? "").includes("Needs approval");
      });
      screen.send("Escape");
      await screen.gone("behind-picker-closed", "Search sessions");
      await screen.visible("background-still-waiting", "Daily fixture assistant reply");
      adopted(!screen.flat().includes("Read guide"), "a background approval opened after closing /sessions");
    });
    await screen.exitCleanly();
  },
};
const returningApproval: Scenario = {
  name: "returning-approval",
  outcomes: { "returning-approval": "An open approval survives a link cut and becomes actionable without manual reconnect" },
  async run(rig, cases) {
    const file = rig.writeFixture("returning.json", { ...fixtureOf(numberedHistory(2)),
      liveScript: [[running], [{ kind: "raiseApproval", request }], [{ kind: "disconnectFollow" }]] });
    await rig.startGateway(["--fixture-file", file, ...twoSessions]);
    const screen = await rig.openScreen("ui", "120x36");
    await screen.pickSession(primaryTitle);
    await cases.check("returning-approval", async () => {
      await screen.visible("ready", "Message #2");
      await screen.settle("initial-ready");
      await rig.publish();
      await screen.visible("running", "esc interrupt");
      await rig.publish();
      await screen.visible("waiting", "Claude asks: approval needed");
      screen.tap("asks:");
      await screen.visible("before-cut", "Read guide", "Allow once");
      const offset = rig.gatewayLog().length;
      await rig.publish();
      const lost = await screen.visible("lost", "The connection is lost.", "Read guide");
      adopted(!lost.includes("Allow once"), "offline decision offered");
      await rig.capture(screen, "approval-lost", true);
      await rig.logged("whole return", offset, /fixture-observe-open[\s\S]*fixture-read-page[\s\S]*tool=session_approvals_list/);
      const live = await screen.visible("returned", "Read guide", "Allow once");
      adopted(!/connection is lost|Reading what happened|Trying again/.test(live), "incomplete return");
      adopted(!rig.gatewayLog().slice(offset).includes("tool=approval_decide"), "return submitted an answer");
      await rig.capture(screen, "approval-returned", true);
      screen.send("Escape");
      await screen.gone("box-closed", "Approval 1/1", "Allow once");
      await screen.visible("still-waiting", "esc interrupt", "Claude asks: approval needed");
    });
    await screen.exitCleanly();
  },
};
export const watchedTurnJourneys = (Object.keys(scripts) as (keyof typeof scripts)[])
  .flatMap((kind) => grids.map((grid) => journey(kind, grid))).concat(backgroundTabs, returningApproval);
