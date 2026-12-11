import { describe, expect, test } from "bun:test";
import { createShimApprovals } from "#app/approvals/shim-approval-routes";
import type { ApprovalGatewayPort } from "#app/approvals/session-approval-controller";
import { OpenCodeStream } from "#app/opencode/open-code-stream";
import { createShimStatusController } from "#app/opencode/shim-status-controller";

const SESSION = "ses_1";

/** A scheduler the test ticks by hand; it records whether it was stopped. */
function controlledScheduler() {
  const scheduler = {
    tick: undefined as (() => void) | undefined,
    stopped: false,
    schedule: (tick: () => void): (() => void) => {
      scheduler.tick = tick;
      return (): void => {
        scheduler.stopped = true;
      };
    },
  };
  return scheduler;
}

/** Central's list: the first read answers at once, every later read is held until aborted. */
function heldGateway() {
  const gateway = {
    reads: [] as AbortSignal[],
    port: {
      list: (_sessionId: string, signal: AbortSignal) => {
        gateway.reads.push(signal);
        if (gateway.reads.length === 1) return Promise.resolve({ status: "ready" as const, items: [] });
        return new Promise<never>((_resolve, reject) => {
          signal.addEventListener("abort", () => reject(new Error("the read was aborted")), { once: true });
        });
      },
      decide: () => Promise.reject(new Error("no decision is made in this test")),
    } satisfies ApprovalGatewayPort,
  };
  return gateway;
}

describe("the shim's approvals end with the renderer (R51, review F3)", () => {
  test("dispose stops the periodic re-read, aborts the read in flight, and publishes nothing after", async () => {
    // Arrange: a session the screen has shown, then one periodic re-read held in flight.
    const scheduler = controlledScheduler();
    const gateway = heldGateway();
    const events = new OpenCodeStream(() => {}, { directory: "/tmp/approvals" });
    const status = createShimStatusController({ events, trace: () => {}, refusedWriteCount: () => 0 });
    const approvals = createShimApprovals(
      { gateway: gateway.port, scheduleSync: scheduler.schedule },
      { events, trace: () => {}, now: () => 0 },
      status,
    );
    await approvals.controller.permissions(SESSION, new AbortController().signal);
    scheduler.tick?.();
    while (gateway.reads.length < 2) await Promise.resolve();
    const inFlight = gateway.reads[1];

    // Act
    approvals.dispose();
    for (let turn = 0; turn < 20; turn += 1) await Promise.resolve();
    scheduler.tick?.();
    for (let turn = 0; turn < 20; turn += 1) await Promise.resolve();

    // Assert: the scheduler was stopped, the held read aborted, no read started after, and the
    // aborted read did not turn the status line to "unavailable".
    expect(scheduler.stopped).toBe(true);
    expect(inFlight?.aborted).toBe(true);
    expect(gateway.reads).toHaveLength(2);
    expect(status.getStatus().approval).toEqual({ kind: "none" });
  });
});
