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
