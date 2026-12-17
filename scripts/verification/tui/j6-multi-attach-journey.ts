import { readFileSync } from "node:fs";
import { appTrace, completeLines, until, type TerminalHarness } from "./fixture-terminal.ts";
import {
  matchedAnswer, terminalEvidence, verifyJ6MultiAttachStress, type ReliabilityOptions,
} from "./reliability-journey-oracles.ts";

type AttachTarget =
  | { readonly kind: "fixture"; readonly socket: string; readonly log: string }
  | ({ readonly kind: "live" } & NonNullable<ReliabilityOptions["live"]>);

export async function runJ6(terminal: TerminalHarness, target: AttachTarget, requestedAttaches: number) {
  // agstui parses a single session value. The last argument replaces the harness fixture default.
  const args = target.kind === "live"
    ? ["--session", target.session, "--endpoint-service-id", target.service, "--endpoint-id", target.endpoint]
    : [];
  const cycles = [];
  const closes = () => target.kind === "fixture"
    ? completeLines(target.log).filter(line => line.startsWith("fixture-observe-close ")).length
    : undefined;
  for (let index = 1; index <= requestedAttaches; index++) {
    const before = closes();
    const pane = terminal.launch("j6-" + index, target.socket, args);
    await terminal.visible(pane, "connected", "Link: connected");
    await until("J6 accepted witness " + index, () => appTrace(pane).find(event =>
      matchedAnswer(event) && (target.kind === "fixture" || event.sessionId === target.session)));
    const pid = terminal.verifyRunning(pane);
    await terminal.detach(pane);
    cycles.push({ pid, ...terminalEvidence(appTrace(pane), Number(readFileSync(pane.exitFile, "utf8"))) });
    if (before !== undefined) {
      await until("fixture observation close " + index, () => (closes() ?? 0) > before ? true : undefined);
    }
  }
  const gatewayObserveCloses = closes();
  const result = {
    target: target.kind, requestedAttaches, cycles,
    ...(gatewayObserveCloses === undefined ? {} : { gatewayObserveCloses }),
  };
  verifyJ6MultiAttachStress(result);
  return result;
}
