// Each state starts a fresh gateway. The retry fixture loses the first
// acknowledgement and refuses a changed operation id.
import { fixtureOf, numberedHistory } from "./closure-fixtures.ts";
import { adopted, type Scenario } from "./journey-case-recorder.ts";
import { primaryTitle, twoSessions } from "./stage1-journeys.ts";

const grids = ["48x24", "80x30", "120x36"] as const;
const actions = {
  "empty-machine": "Start the first session on a Mac that has no sessions.",
  "choose-on-enter": "Type a prompt at home. Enter asks for the workspace and folder, then sends once.",
  "start-first": "Start a session and send its first prompt. The new session shows the prompt.",
  "start-refused": "Start without owner rights. The notice explains the refusal and the draft remains.",
  "start-retry": "Lose the start reply. Press Enter again. The same operation opens one session.",
  "one-workspace": "Open F5 with a single workspace. The folder list opens directly.",
  "many-workspaces": "Open F5 with several workspaces. Pick a workspace and a folder.",
  "home-agents": "Open agents at home. The available programs and modes are listed.",
  "home-models": "Open models at home. The last catalog supplies the choices.",
  "home-effort": "Open effort at home. The selected model offers its variants.",
  "attached-agents": "Open an agent's modes in a session. Select plan and send a prompt.",
  "attached-models": "Select a model in the session. The next prompt uses the selected model.",
  "attached-effort": "Select a different effort for the next prompt.",
  "setting-refused": "The catalog changes before send. The prompt stays in the composer.",
  "agent-skill": "Choose a skill and send text. A single slash prompt reaches the session.",
  "agent-command": "Run an agent command. The slash prompt appears in the session.",
  "older-router": "Try compact on a version-one Router. The notice calls for an update.",
  "codex-catalog": "Open models with Codex attached. The notice explains the missing catalog.",
};
export const clientCaptions = Object.entries(actions);
function scenario(state: string, outcome: string, grid: typeof grids[number]): Scenario {
  const id = `C2.${state}.${grid}`;
  const clientScenario = new Map([
    ["empty-machine", "emptyMachine"], ["one-workspace", "oneWorkspace"], ["start-refused","startRefused"],
    ["start-retry","answerLost"], ["older-router","legacy"], ["codex-catalog","codex"],
    ["setting-refused","settingRefused"],
  ]).get(state) ?? "standard";
  return {
    name: `${state}-${grid}`,
    outcomes: { [id]: outcome },
    async run(rig,cases): Promise<void> {
      const fixture = rig.writeFixture("fixture.json",{...fixtureOf(numberedHistory(20)),clientScenario});
      await rig.startGateway(["--fixture-file",fixture,...twoSessions]);
      const screen = await rig.openScreen("ui",grid);
      await screen.visible("picker","Enter switch",state === "empty-machine" ? "No sessions" : primaryTitle);
      await cases.check(id,async (): Promise<void> => {
        const submit = async (text:string): Promise<void> => {
          await screen.type(text);
          screen.send("Enter");
        };
        if (state === "choose-on-enter" || state === "empty-machine") {
          screen.send("Escape");
          await screen.gone("picker-closed","Enter switch");
          const offset = rig.gatewayLog().length;
          const text = "first prompt here";
          await submit(text);
          if (state === "choose-on-enter") {
            await screen.visible("workspace","Workspace");
            await rig.capture(screen,"workspace-on-enter");
            screen.send("Enter");
            await screen.visible("folder","Folder","/workspace/demo","Type a folder");
            adopted(!rig.gatewayLog().slice(offset).includes("action=autoPrompt"),"sent before folder choice");
            screen.send("Enter");
          }
          await rig.logged("first send",offset,/action=autoPrompt/);
          await screen.visible("first",text);
          adopted((rig.gatewayLog().slice(offset).match(/action=autoPrompt/g) ?? []).length === 1,"expected one first prompt");
          await rig.capture(screen,state);
          return;
        }
        if (state.endsWith("workspaces") || state === "one-workspace") {
          screen.send("Escape");
          await screen.gone("picker-closed","Enter switch");
          screen.send("F5");
          if (state === "many-workspaces") {
            await screen.visible("workspace","Workspace");
            await rig.capture(screen,"workspace-choice");
            screen.send("Enter");
          }
          await screen.visible("folder","Folder","/workspace/demo","Type a folder");
          await rig.capture(screen,state);
          screen.send("Enter");
          return;
        }
        await screen.pickSession(primaryTitle);
        await screen.visible("loaded","Message #20");
        if (state.startsWith("home-") || state.startsWith("start-")) {
          screen.send("C-x","n");
          await screen.gone("home","Message #20");
        }
        const offset = rig.gatewayLog().length;
        if (state.startsWith("start-")) {
          const text = "first client prompt";
          await submit(text);
          if (state === "start-refused") {
            await screen.visible("refused","Only an owner",text);
            adopted(!rig.gatewayLog().slice(offset).includes("action=autoPrompt"),"a refused start sent a prompt");
          } else {
            if (state === "start-retry") {
              await screen.visible("unknown","Press Enter",text);
              await rig.capture(screen,"start-unknown");
              screen.send("Enter");
            }
            await rig.logged("first send",offset,/action=autoPrompt/);
            await screen.visible("first",text);
            adopted((rig.gatewayLog().slice(offset).match(/action=autoPrompt/g) ?? []).length === 1,"first prompt was not sent exactly once");
          }
        } else if (state === "older-router" || state === "codex-catalog") {
          await screen.command(state === "older-router" ? "Compact session" : "Switch model");
          await screen.visible("reason",state === "older-router" ? "is older" : "Codex doesn't tell");
        } else if (state === "agent-command" || state === "agent-skill") {
          if (state === "agent-skill") {
            await screen.type("@code-review");
            await screen.visible("skill","code-review","skill");
            screen.send("Enter");
            await submit(" review this");
          } else await submit("/review-diff review this");
          await rig.logged("slash prompt",offset,/action=autoPrompt/);
          await screen.visible("slash",state === "agent-skill"?"/code-review review this":"/review-diff review this");
        } else {
          const mode = state.endsWith("agents") || state === "setting-refused";
          const effort = state.endsWith("effort");
          await screen.command(mode?"Switch agent":effort?"Switch model variant":"Switch model");
          const choice = mode?"plan":effort?"high":"GPT 5";
          await screen.visible("choices",choice);
          if (state !== "setting-refused") await rig.capture(screen,state);
          if (state.startsWith("home-")) return;
          await screen.type(choice);
          screen.send("Enter");
          await submit("client choice");
          if (state !== "setting-refused") {
            await rig.logged("changed setting",offset,/session_settings_change/);
            await rig.logged("sent",offset,/action=autoPrompt/);
            return;
          }
          await screen.visible("declined","no longer offers","client choice");
          adopted(!rig.gatewayLog().slice(offset).includes("action=autoPrompt"),"prompt sent after refusal");
        }
        await rig.capture(screen,state);
      });
      await screen.exitCleanly();
    },
  };
}
export const clientJourneys = clientCaptions.flatMap(([state,outcome]) =>
  grids.map((grid) => scenario(state,outcome,grid)),
);
