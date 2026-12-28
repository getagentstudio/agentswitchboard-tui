// The UI stays focused while an independent fixture publisher changes the session.
import { fixtureOf, numberedHistory } from "./closure-fixtures.ts";
import { callGatewayTool, primarySession } from "./gateway-tool-client.ts";
import { adopted, type Scenario } from "./journey-case-recorder.ts";
import { primaryTitle, twoSessions } from "./stage1-journeys.ts";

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
  "turn-from-outside": [[running], [ended]],
  "reconnect-during-turn": [[running], [{ kind: "disconnectFollow" }], [ended]],
  "compact-after-end": [[{ kind: "finishPrompt" }]],
};
const outcomes = {
  "approval-while-watching": "F7 appears without input and disappears after another client answers",
  "turn-from-outside": "An outside turn offers interrupt only while it runs",
  "reconnect-during-turn": "A fresh follow restores the running turn and receives its end",
  "compact-after-end": "Compact succeeds immediately after Ready",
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
        adopted(!/Running|Interrupt turn|F7 Review requests/.test(screen.flat()), "unexpected initial activity");
        if (kind === "approval-while-watching") {
          await rig.publish();
          await screen.visible("arrived", "F7 Review requests");
          await rig.capture(screen, name + "-waiting", true);
          const { body } = await callGatewayTool(rig.socket, "approval_decide", {
            target: primarySession, requestId, operationId: Bun.randomUUIDv7(),
            answer: { kind: "approval", optionId: 1 },
          });
          adopted(body.includes("savedDecision"), "second client did not save the decision");
          await screen.gone("decided-elsewhere", "F7 Review requests");
          adopted(!screen.flat().includes("Requests not readable"), "approval read failed");
        } else if (kind === "compact-after-end") {
          await screen.type("One prompt");
          screen.send("Enter");
          await screen.visible("busy", "Running", "Interrupt turn");
          await rig.publish();
          await screen.visible("finished", "Ready");
          const offset = rig.gatewayLog().length;
          await screen.command("Compact session");
          await rig.logged("compact", offset, /action=compactSession/);
          await screen.visible("confirmed", "Session compacted");
        } else {
          await rig.publish();
          await screen.visible("external", "Running", "Interrupt turn");
          await rig.capture(screen, name + "-running", true);
          if (kind === "reconnect-during-turn") {
            const offset = rig.gatewayLog().length;
            await rig.publish();
            await rig.logged("new follow", offset, /fixture-observe-open/);
            await screen.observe("resumed", (text) => text.includes("Running") &&
              text.includes("Interrupt turn") && !text.includes("Connection lost"));
          }
          await rig.publish();
          await screen.gone("ended", "Running", "Interrupt turn");
          adopted(!rig.gatewayLog().includes("action=autoPrompt"), "the UI started the outside turn");
        }
        await rig.capture(screen, name + "-after");
      });
      await screen.exitCleanly();
    },
  };
}

export const watchedTurnJourneys = (Object.keys(scripts) as (keyof typeof scripts)[])
  .flatMap((kind) => grids.map((grid) => journey(kind, grid)));
