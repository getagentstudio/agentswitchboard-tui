import { readFileSync } from "node:fs";
import { appTrace, completeLines, must, until, type TerminalHarness } from "./fixture-terminal.ts";
import { matchedAnswer, terminalEvidence, verifyJ5IsolatedApprovals } from "./reliability-journey-oracles.ts";

const question = "How should the release go out?";
const permission = "Permission required";
const cleared = (screen: string) => !screen.includes(permission) && !screen.includes(question) &&
  !screen.includes("Allow once") && !screen.includes("Release name");

export async function runJ5(terminal: TerminalHarness, socket: string, log: string) {
  const pane = terminal.launch("j5", socket);
  const saved = () => appTrace(pane).filter(event =>
    event.kind === "approval-decided" && event.outcome === "savedDecision");
  const decision = (index: number) => until("saved decision " + index, () => saved()[index - 1]);
  const first = await terminal.visible(pane, "allow", permission, "Allow once", "Run the test suite");
  terminal.verifyRunning(pane);
  terminal.sendKeys(pane, "Enter");
  await decision(1);
  const second = await terminal.visible(pane, "reject", permission, "Reject", "Edit the agent settings");
  terminal.sendKeys(pane, "Right", "Enter");
  await decision(2);
  const form = await terminal.visible(pane, "question", question, "Release name");
  terminal.sendKeys(pane, "v2.0", "Enter", "7", "Enter", "Enter", "Enter", "Enter", "Down", "Enter");
  terminal.sendKeys(pane, "Tab", "Enter");
  await decision(3);
  await until("J5 accepted witness", () => appTrace(pane).find(matchedAnswer));
  const settled = await until("J5 overlays dismissed", () => {
    const screen = terminal.screen(pane);
    return screen.includes("Link: connected") && cleared(screen) ? screen : undefined;
  });
  terminal.save("j5-settled.txt", settled);
  await terminal.detach(pane);
  const decisions = saved();
  must(new Set(decisions.map(event => event.requestId)).size === 3, "Expected three distinct approvals");
  const dispatches = completeLines(log);
  for (const event of decisions) {
    must(dispatches.some(line => line.startsWith("gateway-dispatch tool=approval_decide ") &&
      line.endsWith("approval=" + event.requestId + " operation=" + event.operationId)),
      "Missing gateway approval dispatch for saved decision");
  }
  const result = {
    ...terminalEvidence(appTrace(pane), Number(readFileSync(pane.exitFile, "utf8"))),
    savedDecisions: decisions.length,
    gatewaySavedDecisions: dispatches.filter(line => line.startsWith("gateway-approval-decided ") &&
      line.endsWith("outcome=savedDecision")).length,
    approvalPromptVisible: first.includes(permission) && second.includes(permission),
    questionPromptVisible: form.includes(question), overlaysClearedOnSettle: cleared(settled),
  };
  verifyJ5IsolatedApprovals(result);
  return result;
}
