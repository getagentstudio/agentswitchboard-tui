import { readFileSync } from "node:fs";
import { join } from "node:path";
import { appTrace, must, until, type TerminalHarness } from "./fixture-terminal.ts";
import { matchedAnswer, terminalEvidence, verifyJ3QueuedWitness } from "./reliability-journey-oracles.ts";
import { jsonRpcToolResult, startScriptedUnixGateway, type ScriptedRecord } from "./scripted-unix-gateway.ts";

const busyPrompt = "Run busy turn J3-BUSY-END";
const queuedPrompt = "Follow up J3-QUEUED-OK";
const busyReply = "Busy turn complete J3-BUSY-END";
const queuedReply = "Queued turn settled J3-QUEUED-OK-REPLY";

function message(sequence: bigint, turn: string, id: string, order: string, text: string,
  role: "user" | "assistant", displayAlias?: string): ScriptedRecord {
  const content = { kind: "message", text: { cut: false, text } };
  const body = role === "user"
    ? { kind: role, body: { ...content, sender: "", displayAlias } }
    : { kind: role, group: { id: "group_" + turn, order }, body: content };
  return { sequence, event: { kind: "sessionItem", item: {
    id, turn, order, firstSeenAtMs: 1_700_000_000_000 + Number(order), body,
  } } };
}

function record(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

export async function runJ3(terminal: TerminalHarness, runtime: string) {
  const history = [
    message(10n, "t_initial", "j3_u_initial", "1", "Initial prompt", "user"),
    message(20n, "t_initial", "j3_a_initial", "2", "J3 baseline ready", "assistant"),
  ];
  const submissions: { alias: string; requestId: string }[] = [];
  const gateway = startScriptedUnixGateway({
    socketPath: join(runtime, "j3.sock"), history,
    onToolCall({ tool, rpcId, args, sessionId }) {
      if (tool !== "session_command_submit" || sessionId !== "ses_fixture") return;
      const request = args.request;
      const queued = submissions.length === 1;
      if (submissions.length > 1 || !record(request) || !record(request.action) ||
        request.action.kind !== (queued ? "queuePrompt" : "autoPrompt") ||
        typeof request.displayAlias !== "string" || !request.displayAlias ||
        typeof request.requestId !== "string" || !request.requestId) return;
      const parts = request.action.parts;
      if (!Array.isArray(parts) || parts.length !== 1 || !record(parts[0]) ||
        parts[0].text !== (queued ? queuedPrompt : busyPrompt)) return;
      submissions.push({ alias: request.displayAlias, requestId: request.requestId });
      // The remote gateway projects saved transcript items without separate turn markers.
      if (!queued) {
        publish(message(30n, "t_busy", "j3_u_busy", "3", busyPrompt, "user", request.displayAlias));
      }
      return jsonRpcToolResult(rpcId, {
        commandId: request.requestId, outcome: { kind: "onRecord", receipt: queued ? 40n : 30n },
        routerReply: { kind: "answered", ending: queued ? { kind: "queued", version: 1 } : { kind: "started" } },
      });
    },
  });
  function publish(...events: ScriptedRecord[]): void {
    history.push(...events);
    gateway.setHistory(history);
    for (const event of events) gateway.pushLive(event);
  }
  try {
    const pane = terminal.launch("j3", gateway.socketPath);
    const witness = (position: string) => until("confirmed position " + position, () =>
      appTrace(pane).find(event => matchedAnswer(event) && event.confirmedPosition === position &&
        event.positionFrozen === false));
    await terminal.visible(pane, "baseline", "J3 baseline ready", "Link: connected");
    terminal.verifyRunning(pane);
    await witness("20");
    terminal.sendKeys(pane, busyPrompt, "Enter");
    const busy = await until("autoPrompt", () => submissions[0]);
    await witness("30");
    publish(message(35n, "t_busy", "j3_a_busy", "4", "Busy turn running...", "assistant"));
    await terminal.visible(pane, "busy", "Busy turn running...");
    terminal.sendKeys(pane, queuedPrompt, "C-x", "Enter");
    const queued = await until("queuePrompt", () => submissions[1]);
    must(busy.alias !== queued.alias && busy.requestId !== queued.requestId, "Prompt identities reused");
    const banner = await terminal.visible(pane, "queued", "1 queued", "Busy turn running...");
    publish(
      message(40n, "t_busy", "j3_a_busy", "4", busyReply, "assistant"),
      message(55n, "t_queued", "j3_u_queued", "5", queuedPrompt, "user", queued.alias),
      message(60n, "t_queued", "j3_a_queued", "6", queuedReply, "assistant"),
    );
    await witness("60");
    const settled = await until("J3 ordered replies and cleared queue", () => {
      const screen = terminal.screen(pane);
      return screen.includes(busyReply) && screen.includes(queuedReply) && !/\b\d+ queued\b/i.test(screen)
        ? screen : undefined;
    });
    terminal.save("j3-settled.txt", settled);
    await terminal.detach(pane);
    const trace = appTrace(pane);
    const answers = trace.filter(event => event.kind === "witness-answer");
    const result = {
      ...terminalEvidence(trace, Number(readFileSync(pane.exitFile, "utf8"))),
      confirmedPositions: answers.map(event => String(event.confirmedPosition)),
      expectedFinalPosition: "60", queuedBannerSeenWhileBusy: banner.includes("1 queued"),
      queuedBannerClearedOnSettle: !/\b\d+ queued\b/i.test(settled),
      busyMarkerIndex: settled.indexOf(busyReply), queuedMarkerIndex: settled.indexOf(queuedReply),
    };
    terminal.save("j3-result.json", JSON.stringify(result, null, 2));
    if (result.witnessMismatchCount || result.frozenAnswers) {
      console.error("J3 witness history", answers.map(answer => ({
        rangeEnd: trace.find(event => event.kind === "witness-check" &&
          event.markerNonce === answer.markerNonce)?.rangeEnd,
        confirmed: answer.confirmedPosition, matched: answer.matched, frozen: answer.positionFrozen,
      })));
    }
    verifyJ3QueuedWitness(result);
    return result;
  } finally {
    gateway.stop();
  }
}
