import { describe, expect, test } from "bun:test";
import type { GatewayCommandResult } from "#gateway/transport/gateway-client";
import { readCommandVerdict } from "#app/driving/command-outcome-reading";

const ID = "01936b2e-1a2b-7c3d-8e4f-5a6b7c8d9e0f";

function onRecord(routerReply?: unknown): GatewayCommandResult {
  return {
    commandId: ID,
    outcome: { kind: "onRecord", receipt: 9n },
    ...(routerReply === undefined ? {} : { routerReply }),
  };
}

const ending = (fields: Record<string, unknown>): unknown => ({
  kind: "answered",
  requestId: ID,
  ending: { eventNumber: 9, ...fields },
});
const standing = (fields: Record<string, unknown>): unknown => ({
  kind: "answered",
  outcome: { kind: "onRecord", eventNumber: 9, ...fields },
});

describe("reading an 'on record' answer through the Router's own reply (R43, R44)", () => {
  test("a command ending the Router decided as received, queued, started, renamed or a stop is success", (): void => {
    // Arrange
    const endings = ["received", "queued", "started", "steered", "stopRequested", "renamed", "forked", "queueChanged"];

    // Act
    const verdicts = endings.map((kind) => readCommandVerdict(onRecord(ending({ kind }))).kind);

    // Assert
    expect(verdicts).toEqual(endings.map(() => "recorded"));
    expect(readCommandVerdict(onRecord())).toEqual({ kind: "recorded", receipt: 9n });
  });

  test("a refusal the Router recorded is refused with its reason and next move, as the Router named them", (): void => {
    // Act
    const known = readCommandVerdict(onRecord(ending({ kind: "refused", reason: "turnEnded", next: "sendNewPrompt" })));
    const unknownMove = readCommandVerdict(onRecord(ending({ kind: "refused", reason: "tooLarge", next: "somethingNew" })));

    // Assert
    expect(known).toEqual({
      kind: "refused",
      reason: "the Router refused it (turnEnded); no turn is running: send a new prompt",
    });
    expect(unknownMove).toEqual({ kind: "refused", reason: "the Router refused it (tooLarge); somethingNew" });
  });

  test("a claim whose answer was lost stays unknown: it may have happened and is never taken as done", (): void => {
    // Act
    const fromCommand = readCommandVerdict(onRecord(ending({ kind: "mayHaveHappened" })));
    const fromStatus = readCommandVerdict(onRecord(standing({ standing: "mayHaveHappened" })));

    // Assert
    expect(fromCommand.kind).toBe("unknown");
    expect(fromStatus.kind).toBe("unknown");
  });

  test("a status standing of refused, expired, cancelled, failed or pulled back is refused; placed and later are success", (): void => {
    // Arrange
    const refusedStandings = ["refused", "expired", "cancelled", "failedBeforeEffect", "pulledBack"];
    const doneStandings = ["received", "queued", "paused", "placed", "seenAtAgent", "ended"];

    // Act
    const refused = refusedStandings.map((name) => readCommandVerdict(onRecord(standing({ standing: name }))).kind);
    const done = doneStandings.map((name) => readCommandVerdict(onRecord(standing({ standing: name }))).kind);
    const withCode = readCommandVerdict(onRecord(standing({ standing: "refused", refusal: "duplicateRequest" })));

    // Assert
    expect(refused).toEqual(refusedStandings.map(() => "refused"));
    expect(done).toEqual(doneStandings.map(() => "recorded"));
    expect(withCode).toEqual({ kind: "refused", reason: "the Router refused it (duplicateRequest)" });
  });
});
