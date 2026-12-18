import type { SessionMessagesResponse } from "#opencode-client";
import { Schema } from "#gateway/effect-runtime";
import type { CompositionTrace } from "#app/launch/launch-transport";
import type { OpenCodeStream } from "#app/opencode/open-code-stream";
import type { SessionPublicationGate } from "#app/opencode/publication-gate";
import { ORDINARY_PAGE_MESSAGE_LIMIT } from "#app/opencode/publication-paging";
import { refuse } from "#app/opencode/shim-plugin-rpc";
import type { ShimStatusController } from "#app/opencode/shim-status-controller";

const pageQuery = Schema.Struct({
  limit: Schema.optionalKey(
    Schema.NumberFromString.check(
      Schema.isInt(),
      Schema.isGreaterThanOrEqualTo(1),
      // R35: an ordinary screen page holds at most 200 whole messages.
      Schema.isLessThanOrEqualTo(ORDINARY_PAGE_MESSAGE_LIMIT),
    ),
  ),
  order: Schema.optionalKey(Schema.Literals(["asc", "desc"])),
  type: Schema.optionalKey(
    Schema.Literals([
      "user",
      "synthetic",
      "agent-switched",
      "model-switched",
      "location-switched",
      "system",
      "skill",
      "shell",
      "assistant",
      "compaction",
      "idle",
    ]),
  ),
  cursor: Schema.optionalKey(Schema.String),
});

/**
 * Answer the screen's `GET /api/session/:id/message` through the session's publication gate
 * (`M11`). A page is read only after every switch the shim took has reached the Gateway, so a
 * newly focused tab's page never carries the previous tab's focus (`R10`).
 */
export async function answerTranscriptPage(input: {
  readonly sessionId: string;
  readonly gate: SessionPublicationGate;
  readonly status: ShimStatusController;
  readonly events: OpenCodeStream;
  readonly trace: CompositionTrace;
  readonly query: URLSearchParams;
  readonly signal: AbortSignal;
}): Promise<Response> {
  const { sessionId, gate, events, trace } = input;
  let decoded: typeof pageQuery.Type;
  try {
    decoded = Schema.decodeUnknownSync(pageQuery)(Object.fromEntries(input.query));
  } catch {
    return refuse(400, "BadRequest", "Invalid transcript page");
  }
  const switching = input.status.switchesInFlight();
  if (switching) {
    trace({ kind: "page-waits-for-switch", sessionId });
    await switching;
  }
  const { limit = 20, order = "desc", cursor, type } = decoded;
  const answer = await gate.handlePageRequest({ limit, order, cursor, type, signal: input.signal });
  trace({
    kind: "page-served",
    sessionId,
    status: answer.status,
    rows: answer.data?.length ?? 0,
    hasNextCursor: answer.nextCursor !== undefined,
    groupId: answer.groupId ?? "",
    cutSequence: answer.cutSequence?.toString() ?? "",
    confirmedPosition: gate.getConfirmedPosition().toString(),
    heldLive: gate.getHeldLiveCount(),
  });
  if (answer.status === 409) {
    return refuse(409, "Conflict", answer.error ?? "Stale transcript cursor");
  }
  if (answer.status === 503) {
    return refuse(503, "ServiceUnavailable", answer.error ?? "Witness declined page load");
  }
  for (const msg of answer.data ?? []) {
    events.markMessageLoaded(msg.id, msg.type === "assistant" && msg.time.completed !== undefined, sessionId);
  }
  return Response.json({
    data: [...(answer.data ?? [])],
    cursor: answer.nextCursor !== undefined ? { next: answer.nextCursor } : {},
  } satisfies SessionMessagesResponse);
}
