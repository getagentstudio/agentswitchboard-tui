import { commands } from "./command-titles.ts";
// Each state starts a fresh gateway. The retry fixture loses the first
// acknowledgement and refuses a changed operation id.
import { attachmentCaptions, attachmentJourneys } from "./attachment-journeys.ts";
import { fixtureOf, numberedHistory } from "./closure-fixtures.ts";
import { adopted, type Scenario } from "./journey-case-recorder.ts";
import { noticeText } from "./interface-words.ts";
import type { JourneyRig, NativeScreen } from "./native-journey-rig.ts";
import { primaryTitle, twoSessions } from "./stage1-journeys.ts";

const grids = ["48x24", "80x30", "120x36"] as const;
const actions = {
  "mention-file": "Choose a session file. The prompt carries its path.",
  "mention-folder": "Complete a folder with Tab and choose a file inside it.",
  "mention-missing": "A file query without a match shows the empty list.",
  "mention-older": "The older Router explains why file search is unavailable.",
  "empty-machine": "Start the first session on a Mac that has no sessions.",
  "choose-on-enter": "Type a prompt at home. Enter asks for the workspace and folder, then sends once.",
  "start-first": "Start a session and send its first prompt. The new session shows the prompt.",
  "start-refused": "Start without owner rights. The notice explains the refusal and the draft remains.",
  "start-retry": "Lose the start reply. Press Enter again. The same operation opens one session.",
  "one-workspace": "Open /folder with a single workspace. The folder list opens directly.",
  "many-workspaces": "Open /folder with several workspaces. Pick a workspace and a folder.",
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
  "codex-catalog": "Open /models in Codex. The notice explains how to continue.",
};
const baseCaptions = Object.entries(actions);
export const clientCaptions: [string, string][] = [...baseCaptions, ...attachmentCaptions,
  ["codex-open", "Read a Codex session while the Router is disconnected."],
  ["codex-draft", "The draft stays in the composer when sending is unavailable."],
];
// Observe every PTY update so that a warning cleared on the next redraw
// fails the journey just like one still present when Home settles.
export async function openHomeWithoutNotice(
  screen: Pick<NativeScreen, "raw" | "type" | "send" | "gone" | "visible" | "settle"> & {
    pty: Pick<NativeScreen["pty"], "onOutput">;
  },
): Promise<void> {
  const prior = screen.pty.onOutput;
  let notice: string | undefined;
  const inspect = (raw: string) => {
    notice ??= noticeText(raw.split("\n"))[0];
  };
  screen.pty.onOutput = (at) => {
    prior?.(at);
    inspect(screen.raw());
  };
  try {
    await screen.type("/new");
    screen.send("Enter");
    await screen.gone("home", "Message #20");
    inspect(await screen.visible("home-agent", "Claude · Auto"));
    inspect(await screen.settle("new-session"));
    adopted(notice === undefined, `/new showed a notice: ${notice}`);
  } finally {
    screen.pty.onOutput = prior;
  }
}

// Suspend only this scenario's fixture gateway. Home cannot finish its
// fresh list reads until the wait line and the retained draft are captured.
async function captureWaiting(
  rig: JourneyRig,
  screen: NativeScreen,
  grid: typeof grids[number] | "80x24",
  text: string,
): Promise<void> {
  const gateway = rig.gateway;
  if (!gateway) throw new Error("Missing fixture gateway");
  gateway.kill("SIGSTOP");
  try {
    screen.send("C-x", "n");
    await screen.gone("home", "Message #20");
    await screen.type(text);
    screen.send("Enter");
    const line = grid === "48x24" ? "Waiting for another Mac …" : "Waiting for another Mac. Your prompt goes out then.";
    await screen.visible("waiting", line, text);
    const raw = await screen.settle("start-waiting");
    adopted(raw.includes(line) && raw.includes(text), "held prompt or waiting line disappeared");
    await rig.capture(screen, "start-waiting", true);
  } finally {
    gateway.kill("SIGCONT");
  }
}

function scenario(state: string, outcome: string, grid: typeof grids[number] | "80x24"): Scenario {
  const id = `${state.startsWith("mention-") ? "C3" : "C2"}.${state}.${grid}`;
  const clientScenario = new Map([
    ["mention-older", "legacy"], ["empty-machine", "emptyMachine"], ["one-workspace", "oneWorkspace"], ["start-refused","startRefused"],
    ["start-retry","answerLost"], ["older-router","legacy"], ["codex-catalog","codexNoLog"],
    ["setting-refused","settingRefused"],
  ]).get(state) ?? "standard";
  return {
    name: `${state}-${grid}`,
    outcomes: { [id]: outcome },
    async run(rig,cases): Promise<void> {
      const fixture = rig.writeFixture("fixture.json",{...fixtureOf(numberedHistory(20)),clientScenario});
      await rig.startGateway(["--fixture-file",fixture,...twoSessions]);
      const screen = await rig.openScreen("ui",grid);
      await screen.visible("picker","Sessions","Search sessions",state === "empty-machine" ? "No sessions" : primaryTitle);
      await cases.check(id,async (): Promise<void> => {
        const submit = async (text:string): Promise<void> => {
          await screen.type(text);
          screen.send("Enter");
        };
        if (state === "choose-on-enter" || state === "empty-machine") {
          screen.send("Escape");
          await screen.gone("picker-closed","Search sessions");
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
          await screen.visible("first-running", text, "esc interrupt");
          await rig.capture(screen,state,true);
          return;
        }
        if (state === "one-workspace") {
          screen.send("Escape");
          await screen.gone("picker-closed","Search sessions");
          screen.send("-l","/projects");
          await screen.visible("projects-typed","/projects");
          screen.send("Enter");
          await screen.visible("folder","Open","demo");
          await rig.capture(screen,state);
          screen.send("Enter");
          await screen.gone("folder-closed","Search sessions and projects");
          return;
        }
        if (state.endsWith("workspaces")) {
          screen.send("Escape");
          await screen.gone("picker-closed","Search sessions");
          await submit("choose folder");
          await screen.visible("workspace","Workspace");
          await rig.capture(screen,"workspace-choice");
          screen.send("Enter");
          await screen.visible("folder","Folder","/workspace/demo","Type a folder");
          await rig.capture(screen,state);
          screen.send("Enter");
          return;
        }
        await screen.pickSession(primaryTitle);
        if (state !== "codex-catalog") await screen.visible("loaded","Message #20");
        if (state === "home-agents") {
          await screen.visible("session-agent", "Claude · Code");
          await openHomeWithoutNotice(screen);
        } else if (state !== "start-retry" && (state.startsWith("home-") || state.startsWith("start-"))) {
          screen.send("C-x","n");
          await screen.gone("home","Message #20");
        }
        const offset = rig.gatewayLog().length;
        if (state.startsWith("mention-")) {
          if (state === "mention-older" || state === "mention-missing") {
            await screen.type("@zzzz");
            await screen.visible("file-result",state === "mention-older" ? "is older" : "No matching files");
            await rig.capture(screen,state);
            screen.send("Escape");
            await screen.gone("completion-closed","No matching files");
            screen.send("C-c");
            return;
          }
          if (state === "mention-folder") {
            await screen.type("@sr");
            await screen.visible("folder-hit","src");
            screen.send("Tab");
          } else await screen.type("@main");
          await screen.visible("file-hit","src/main.rs");
          await rig.capture(screen,state);
          screen.send("Enter");
          await screen.visible("file-in-draft","@src/main.rs");
          await submit("check");
          await rig.logged("path sent",offset,/action=autoPrompt/);
          await screen.visible("path-only","@src/main.rs check");
          adopted(!rig.gatewayLog().slice(offset).includes("session_attachment_"),"a remote path was uploaded");
          return;
        }
        if (state.startsWith("start-")) {
          const text = "first client prompt";
          if (state === "start-retry") await captureWaiting(rig, screen, grid, text);
          else await submit(text);
          if (state === "start-refused") {
            await screen.visible("refused","Only an owner",text);
            await screen.settle("start-refusal-settled");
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
        } else if (state === "codex-catalog") {
          const reason = "Codex chats can't be driven from this TUI yet. Open this chat in Codex.";
          const strip = grid === "48x24" ? "Codex chats can't be driven from this TUI…" : reason;
          await screen.visible("codex-open", "Codex", strip);
          await rig.logged("codex page read", 0, /tool=session_read_page/);
          adopted(
            screen.flat().split("Codex chats can't be driven").length === 2,
            "Codex driving notice duplicated or missing",
          );
          await rig.capture(screen, "codex-open");
          await screen.type("/models");
          await screen.visible("models-command", "Switch model");
          screen.send("Enter");
          await screen.observe("models-notice", (_, raw) =>
            noticeText(raw.split("\n")).some((notice) => notice.includes(reason)));
          await rig.capture(screen, state, true);
          await screen.gone("models-command-closed", "Switch model");
          const draft = "Keep this draft";
          await screen.type(draft);
          await screen.visible("draft", draft);
          screen.send("Enter", "C-x", "Enter");
          const frame = await screen.settle("send-disabled");
          adopted(frame.includes(draft), "Codex lost the draft");
          adopted(!/Connection lost|Trying again|declared error|session not admitted/.test(frame), "false link loss on Codex");
          adopted(!rig.gatewayLog().includes("fixture-observe-open"), "opened a follow without a log");
          adopted(!rig.gatewayLog().slice(offset).includes("session_command_submit"), "Codex submitted a prompt");
          await rig.capture(screen, "codex-draft");
          return;
        } else if (state === "older-router") {
          await screen.command(commands.compact);
          await screen.visible("reason","is older");
        } else if (state === "agent-command" || state === "agent-skill") {
          if (state === "agent-skill") {
            await screen.type("/echo");
            await screen.visible("echo-typed", "/echo");
            screen.send("Escape");
            await Bun.sleep(100);
            screen.send("Enter");
            await screen.visible("unknown", "No command or skill called /echo.", "/echo");
            await screen.settle("unknown-command-settled");
            adopted(!rig.gatewayLog().slice(offset).includes("action=autoPrompt"), "an unknown slash command was sent");
            screen.send("BSpace","BSpace","BSpace","BSpace","BSpace");
            await screen.type("/code-review");
            await screen.visible("skill", "/code-review");
            await submit(" review this");
          } else await submit("/review-diff review this");
          await rig.logged("slash prompt",offset,/action=autoPrompt/);
          adopted((rig.gatewayLog().slice(offset).match(/action=autoPrompt/g) ?? []).length === 1, "slash sent more than once");
          await screen.visible("slash",state === "agent-skill"?"/code-review review this":"/review-diff review this");
          // The running spinner never settles. Capture the asserted live frame.
          await rig.capture(screen,state,true);
          return;
        } else {
          const mode = state.endsWith("agents") || state === "setting-refused";
          const effort = state.endsWith("effort");
          await screen.type(mode ? "/agents" : effort ? "/variants" : "/models");
          screen.send("Enter");
          const choice = mode?"Plan":effort?"high":"GPT 5";
          await screen.visible("choices",choice);
          if (state === "home-agents") await screen.visible("codex-note", "Codex: start it in Codex for now");
          if (state !== "setting-refused") await rig.capture(screen,state);
          if (state.startsWith("home-")) return;
          if (mode) {
            await screen.type(choice);
            screen.send("Enter");
          } else if (effort) {
            // The variant dialog has no text filter.
            screen.send("Down","Down","Down","Enter");
            await screen.gone("variant-chosen","Select variant");
            await screen.visible("effort-ready","high");
          } else {
            await screen.type(choice);
            screen.send("Enter");
            await screen.visible("variant","Select variant","high");
            screen.send("Enter");
            await screen.gone("model-chosen","Select variant");
            await screen.visible("model-ready","GPT 5");
          }
          await submit("client choice");
          if (state !== "setting-refused") {
            await rig.logged("changed setting",offset,/session_settings_change/);
            await rig.logged("sent",offset,/action=autoPrompt/);
            return;
          }
          await screen.visible("declined","Not changed","no longer offers","client choice","Claude · Code");
          await screen.settle("choice-refusal-settled");
          adopted(!rig.gatewayLog().slice(offset).includes("action=autoPrompt"),"prompt sent after refusal");
        }
        const running = state === "start-first" || state === "start-retry";
        if (running) await screen.visible("first-running", "first client prompt", "esc interrupt");
        await rig.capture(screen,state,running);
      });
      await screen.exitCleanly();
    },
  };
}
export const clientJourneys = baseCaptions.flatMap(([state,outcome]) =>
  (state === "codex-catalog" ? [...grids, "80x24" as const] : grids).map((grid) => scenario(state,outcome,grid)),
).concat(attachmentJourneys);
