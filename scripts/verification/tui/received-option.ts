// Which option a decision carried when it reached the gateway. The gateway's log names the request
// and the operation but never the answer, and a request also leaves the list when it is declined
// by mistake. A saved operation answers the question: sent again with the same option it returns
// the saved decision, and with any other option it is a conflict that changes nothing.
import { callGatewayTool, type JsonObject, type SessionTarget } from "./gateway-tool-client.ts";
import { adopted } from "./journey-case-recorder.ts";
import type { JourneyRig } from "./native-journey-rig.ts";

/** Sends the saved operation again with this option and returns the kind of the answer. */
export type ResendOption = (optionId: number) => Promise<unknown>;

export async function assertOptionReceived(
  resend: ResendOption,
  offered: readonly number[],
  expected: number,
): Promise<void> {
  const answers: string[] = [];
  for (const optionId of offered) answers.push(`${optionId}:${String(await resend(optionId))}`);
  const wanted = offered.map((id) => `${id}:${id === expected ? "savedDecision" : "operationConflict"}`);
  adopted(
    offered.includes(expected) && answers.join() === wanted.join(),
    `expected the gateway to have received option ${expected}; resending gave ${answers.join(", ")}`,
  );
}

export interface ExpectedDecision {
  readonly target: SessionTarget;
  readonly requestId: string;
  readonly offered: readonly number[];
  readonly optionId: number;
}

/** Waits for the UI's own decision after `offset` in the log, then checks the option it carried. */
export async function decidedWith(
  rig: JourneyRig,
  offset: number,
  { target, requestId, offered, optionId }: ExpectedDecision,
): Promise<void> {
  const sent = await rig.logged(
    `decision on ${requestId}`,
    offset,
    new RegExp(`approval_decide .*approval=${requestId} operation=([0-9a-f-]{36})\\s`),
  );
  await rig.logged("decision saved", offset, /gateway-approval-decided .*outcome=savedDecision/);
  const operationId = sent[1];
  const resend = async (id: number): Promise<unknown> => {
    const answer: JsonObject = { kind: "approval", optionId: id };
    const call = { target, requestId, operationId, answer };
    const { content, httpStatus } = await callGatewayTool(rig.socket, "approval_decide", call);
    return content?.kind ?? `HTTP ${httpStatus}`;
  };
  await assertOptionReceived(resend, offered, optionId);
}
