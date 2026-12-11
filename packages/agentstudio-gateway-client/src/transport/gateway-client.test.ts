import { expect, test } from "bun:test";
import { Effect } from "#gateway/effect-runtime";
import { createGatewayClient, type GatewayTraceEvent } from "#gateway/transport/gateway-client";
import type { GatewayTarget } from "#gateway/transport/gateway-frames";

test("the consumed history and cut receipts share the request ID and omit records", async (): Promise<void> => {
  const target: GatewayTarget = {
    endpoint: { serviceId: "00000000-0000-4000-8000-000000000001", endpointId: "claude-local" },
    sessionId: "ses_fixture",
  };
  const bytes = [
    'event: item\ndata: {"phase":"history","cursor":{"epoch":"2","sequence":"9007199254740993"},"record":{"sequence":9007199254740993,"event":{"kind":"itemStarted","item":{"kind":{"kind":"notice"},"itemId":"msg_hidden","text":"peer-only-witness"}}}}\n\n',
    'event: snapshotEnd\ndata: {"cursor":{"epoch":"2","sequence":"9007199254740993"}}\n\n',
    'event: ended\ndata: {"reason":"completed"}\n\n',
  ].join("");
  const platformFetch = Object.assign(
    async (): Promise<Response> =>
      new Response(bytes, { headers: { "content-type": "text/event-stream" } }),
    globalThis.fetch,
  );
  const captured: GatewayTraceEvent[] = [];
  const client = createGatewayClient({
    socketPath: "/test/socket",
    platformFetch,
    trace: (event): void => {
      captured.push(event);
    },
  });
  const stream = await Effect.runPromise(client.observe(target, new AbortController().signal));
  const request = captured.at(0);
  if (request?.kind !== "gateway-request") throw new Error("Expected a Gateway request trace");

  expect(captured.map((entry) => entry.kind)).toEqual(["gateway-request", "gateway-response"]);
  expect((await stream.next()).value?.kind).toBe("history");
  expect(captured.at(-1)).toEqual({
    kind: "gateway-frame-consumed",
    requestId: request.requestId,
    frame: "history",
    epoch: "2",
    sequence: "9007199254740993",
  });
  expect((await stream.next()).value?.kind).toBe("snapshotEnd");
  expect(captured.at(-1)).toEqual({
    kind: "gateway-frame-consumed",
    requestId: request.requestId,
    frame: "snapshotEnd",
    epoch: "2",
    sequence: "9007199254740993",
  });
  expect(JSON.stringify(captured)).not.toContain("peer-only-witness");
  await stream.return(undefined);
});

const focusTarget: GatewayTarget = {
  endpoint: { serviceId: "00000000-0000-4000-8000-000000000001", endpointId: "claude-local" },
  sessionId: "ses_fixture",
};

/** A Gateway that answers `session_focus` with `currentSwitchNumber` as raw wire digits. */
function focusGateway(currentSwitchNumberDigits: string) {
  const asked: { readonly name: unknown; readonly arguments: unknown }[] = [];
  const platformFetch = Object.assign(async (_input: unknown, init?: RequestInit): Promise<Response> => {
    const request = JSON.parse(String(init?.body)) as {
      readonly id: string;
      readonly params: { readonly name: unknown; readonly arguments: unknown };
    };
    asked.push(request.params);
    const structured = `{"accepted":false,"currentSwitchNumber":${currentSwitchNumberDigits}}`;
    const reply = `{"jsonrpc":"2.0","id":${JSON.stringify(request.id)},"result":{"isError":false,"content":[{"type":"text","text":${JSON.stringify(structured)}}],"structuredContent":${structured}}}`;
    return new Response(reply, { headers: { "content-type": "application/json" } });
  }, globalThis.fetch);
  return { asked, client: createGatewayClient({ socketPath: "/test/socket", platformFetch }) };
}

test("a focus with a switch number below 1, or not a safe whole number, is refused before it reaches the Gateway", async (): Promise<void> => {
  // Arrange
  const gateway = focusGateway("1");
  const signal = new AbortController().signal;

  // Act
  const refusals = await Promise.all(
    [0, -1, 1.5, Number.MAX_SAFE_INTEGER + 1].map((switchNumber) =>
      Effect.runPromise(gateway.client.focusSession(focusTarget, switchNumber, signal)).then(
        (): string => "sent",
        (error: unknown): string => String(error),
      ),
    ),
  );

  // Assert
  for (const refusal of refusals) expect(refusal).toContain("A switch number is a whole number of 1 or more");
  expect(gateway.asked).toEqual([]);
});

test("a focus answer's current switch number above 2^53 - 1 decodes exactly as a bigint", async (): Promise<void> => {
  // Arrange: 2^53 + 1, which a JavaScript number would round to 2^53.
  const gateway = focusGateway("9007199254740993");

  // Act
  const answer = await Effect.runPromise(
    gateway.client.focusSession(focusTarget, 7, new AbortController().signal),
  );

  // Assert
  expect(answer).toEqual({ accepted: false, currentSwitchNumber: 9007199254740993n });
  expect(gateway.asked).toEqual([
    { name: "session_focus", arguments: { target: focusTarget, switchNumber: 7 } },
  ]);
});

const commandId = "01936b2e-1a2b-7c3d-8e4f-5a6b7c8d9e0f";

/** A Gateway that answers every driving tool with `structured` as raw wire text. */
function drivingGateway(structured: string) {
  const asked: { readonly name: unknown; readonly arguments: unknown }[] = [];
  const platformFetch = Object.assign(async (_input: unknown, init?: RequestInit): Promise<Response> => {
    const request = JSON.parse(String(init?.body)) as {
      readonly id: string;
      readonly params: { readonly name: unknown; readonly arguments: unknown };
    };
    asked.push(request.params);
    const reply = `{"jsonrpc":"2.0","id":${JSON.stringify(request.id)},"result":{"isError":false,"content":[{"type":"text","text":${JSON.stringify(structured)}}],"structuredContent":${structured}}}`;
    return new Response(reply, { headers: { "content-type": "application/json" } });
  }, globalThis.fetch);
  return { asked, client: createGatewayClient({ socketPath: "/test/socket", platformFetch }) };
}

test("a submitted prompt goes up as session_command_submit and its receipt above 2^53 - 1 decodes exactly", async (): Promise<void> => {
  // Arrange: receipt 2^53 + 1, which a JavaScript number would round to 2^53.
  const gateway = drivingGateway(
    `{"commandId":"${commandId}","outcome":{"kind":"onRecord","receipt":9007199254740993},"routerReply":{"kind":"answered","ending":{"kind":"received","eventNumber":9007199254740993}}}`,
  );
  const request = {
    requestId: commandId,
    expiresAtMs: 1_800_000_000_000,
    action: { kind: "queuePrompt", parts: [{ kind: "text", text: "hello" }], settings: {} },
  };

  // Act
  const answer = await Effect.runPromise(
    gateway.client.submitCommand(focusTarget, request, new AbortController().signal),
  );

  // Assert
  expect(answer.outcome).toEqual({ kind: "onRecord", receipt: 9007199254740993n });
  expect(answer.commandId).toBe(commandId);
  expect(gateway.asked).toEqual([
    { name: "session_command_submit", arguments: { target: focusTarget, request } },
  ]);
});

test("a 3 MiB prompt of quotes given back at the call bound is read whole past the read tools' 4 MiB answer bound", async (): Promise<void> => {
  // Arrange: an eighth of the text is quotes, escaped once in structured content and twice in
  // the content text, so the answer is well over 4 MiB.
  const text = Array.from({ length: 3 * 1024 * 1024 }, (_, index) => (index % 8 === 0 ? '"' : "q")).join("");
  const gateway = drivingGateway(
    JSON.stringify({
      commandId,
      outcome: { kind: "unknown", cause: "callBoundPassed" },
      returnedText: text,
    }),
  );
  const request = {
    requestId: commandId,
    expiresAtMs: 1_800_000_000_000,
    action: { kind: "queuePrompt", parts: [{ kind: "text", text }], settings: {} },
  };

  // Act
  const answer = await Effect.runPromise(
    gateway.client.submitCommand(focusTarget, request, new AbortController().signal),
  );

  // Assert
  expect(answer.outcome).toEqual({ kind: "unknown", cause: "callBoundPassed" });
  expect(answer.returnedText).toBe(text);
});

test("a command naming a field the daemon owns, or with an id that is not a UUID, is refused before it reaches the Gateway", async (): Promise<void> => {
  // Arrange
  const gateway = drivingGateway(`{"commandId":"${commandId}","outcome":{"kind":"waiting"}}`);
  const signal = new AbortController().signal;
  const action = { kind: "interruptTurn", targetTurnId: "turn-1" };

  // Act
  const refusals = await Promise.all([
    gateway.client.submitCommand(focusTarget, { requestId: commandId, address: {}, action }, signal),
    gateway.client.interruptCommand(focusTarget, { requestId: commandId, readVersion: 1, action }, signal),
    gateway.client.interruptCommand(focusTarget, { requestId: "not-a-uuid", action }, signal),
    gateway.client.commandStatus(focusTarget, "01936B2E-1A2B-7C3D-8E4F-5A6B7C8D9E0F", signal),
  ].map((call) => Effect.runPromise(call).then((): string => "sent", (error: unknown): string => String(error))));

  // Assert
  expect(refusals[0]).toContain("never names address");
  expect(refusals[1]).toContain("never names readVersion");
  expect(refusals[2]).toContain("A command id is a lowercase UUID");
  expect(refusals[3]).toContain("A command id is a lowercase UUID");
  expect(gateway.asked).toEqual([]);
});

test("an answer naming another command is refused", async (): Promise<void> => {
  // Arrange
  const other = "01936b2e-1a2b-7c3d-8e4f-000000000000";
  const gateway = drivingGateway(`{"commandId":"${other}","outcome":{"kind":"cannotTellYet"}}`);

  // Act
  const outcome = await Effect.runPromise(
    gateway.client.commandStatus(focusTarget, commandId, new AbortController().signal),
  ).then((): string => "accepted", (error: unknown): string => String(error));

  // Assert
  expect(outcome).toContain("Gateway answered for a different command");
});

test("a stop, a status question and a body range read each go up as their own tool with the text the Gateway returns", async (): Promise<void> => {
  // Arrange
  const gateway = drivingGateway(
    `{"commandId":"${commandId}","outcome":{"kind":"unknown","cause":"callBoundPassed"},"returnedText":"hello"}`,
  );
  const signal = new AbortController().signal;
  const stop = { requestId: commandId, action: { kind: "interruptTurn", targetTurnId: "turn-1" } };
  const range = { blobId: "01936b2e-1a2b-7c3d-8e4f-5a6b7c8d9e01", offset: 0, maxBytes: 1024 };

  // Act
  const stopped = await Effect.runPromise(gateway.client.interruptCommand(focusTarget, stop, signal));
  await Effect.runPromise(gateway.client.commandStatus(focusTarget, commandId, signal));
  await Effect.runPromise(gateway.client.readBodyRange(focusTarget, commandId, range, signal));

  // Assert
  expect(stopped.returnedText).toBe("hello");
  expect(stopped.outcome).toEqual({ kind: "unknown", cause: "callBoundPassed" });
  expect(gateway.asked).toEqual([
    { name: "session_command_interrupt", arguments: { target: focusTarget, request: stop } },
    { name: "session_command_status", arguments: { target: focusTarget, commandId } },
    {
      name: "session_command_body_range",
      arguments: { target: focusTarget, commandId, request: range },
    },
  ]);
});
