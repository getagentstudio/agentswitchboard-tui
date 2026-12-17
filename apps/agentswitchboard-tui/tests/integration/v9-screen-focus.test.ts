import { expect, test } from "bun:test";
import { OpenCodeStream } from "#app/opencode/open-code-stream";
import { createShimStatusController } from "#app/opencode/shim-status-controller";
import { createGatewayAttachment } from "#app/session/gateway-attachment";
import { countLines, gatewayTarget, startGateway, userItem } from "./real-gateway.ts";

/**
 * V9 / M11 against the real local Gateway serving every session of one machine
 * (`--endpoint-scope`): each tab switch the shim takes reaches the Gateway's `session_focus`
 * with the next switch number, and a session of another machine is refused.
 */
test("the shim's switches between tabs of one machine reach the real Gateway with rising switch numbers", async (): Promise<void> => {
  // Arrange
  const gateway = await startGateway({ items: [userItem("u1", 1, "hello")] }, ["--endpoint-scope"]);
  const port = createGatewayAttachment(gateway.client, gatewayTarget.endpoint);
  const answers: { readonly sessionId: string; readonly accepted: boolean; readonly current: bigint }[] = [];
  const status = createShimStatusController({
    events: new OpenCodeStream((): void => {}, { directory: "/v9" }),
    trace: (event) => {
      if (event.kind === "screen-focus") {
        answers.push({
          sessionId: String(event.sessionId),
          accepted: event.accepted === true,
          current: BigInt(String(event.currentSwitchNumber)),
        });
      }
    },
    refusedWriteCount: () => 0,
    focusGateway: port.focus,
  });
  const signal = AbortSignal.timeout(5_000);

  try {
    // Act: A, B, B again (no switch), back to A.
    await status.focusSession("ses_fixture", signal);
    await status.focusSession("ses_other_tab", signal);
    await status.focusSession("ses_other_tab", signal);
    await status.focusSession("ses_fixture", signal);
    const elsewhere = await port
      .focus?.("ses_fixture", 9, signal)
      .then(() => "taken")
      .catch((error: unknown) => String(error));
    const otherMachine = await createGatewayAttachment(gateway.client, {
      serviceId: gatewayTarget.endpoint.serviceId,
      endpointId: "another-machine",
    })
      .focus?.("ses_fixture", 10, signal)
      .then(() => "taken")
      .catch((error: unknown) => String(error));
    const log = await gateway.log();

    // Assert
    expect(answers).toEqual([
      { sessionId: "ses_fixture", accepted: true, current: 1n },
      { sessionId: "ses_other_tab", accepted: true, current: 2n },
      { sessionId: "ses_fixture", accepted: true, current: 3n },
    ]);
    expect(countLines(log, "tool=session_focus")).toBe(4);
    for (const number of [1, 2, 3]) expect(log).toContain(`switch=${number}`);
    expect(elsewhere).toBe("taken");
    expect(otherMachine).toContain("scopeDenied");
  } finally {
    await gateway.stop();
  }
});
