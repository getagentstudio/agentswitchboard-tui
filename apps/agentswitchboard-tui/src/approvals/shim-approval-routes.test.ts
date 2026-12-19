import { ManualClockScheduler, createDeterministicEntropyPort } from "../../tests/support/manual-clock-scheduler.ts";
import { describe, expect, test } from "bun:test";
import type { WaitingRequest } from "#app/approvals/central-approval-mapping";
import {
  createShimApprovals,
  parseInitialApprovalState,
  shimApprovalWiring,
} from "#app/approvals/shim-approval-routes";
import type { ApprovalGatewayPort } from "#app/approvals/session-approval-controller";
import { syntheticOrigin } from "#app/launch/launch-transport";
import { fakeGatewayPages } from "#app/opencode/fake-gateway-pages";
import { createOpenCodeShimWithController } from "#app/opencode/open-code-shim";
import { OpenCodeStream } from "#app/opencode/open-code-stream";
import { SessionPublicationGate } from "#app/opencode/publication-gate";
import { createShimStatusController } from "#app/opencode/shim-status-controller";
import type { PluginApprovalState } from "#app/plugins/generated-plugin-contract";
import { fixtureDirectory, fixtureSession, fixtureSessionId } from "#app/session/fixture-display";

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
      { events, trace: () => {}, now: () => 0, randomBytes: createDeterministicEntropyPort().randomBytes },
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

const waitingApproval: WaitingRequest = {
  kind: "providerApproval",
  requestId: "req-a",
  title: "Run the tests",
  description: null,
  subject: null,
  options: [{ id: 1, label: "Allow once", effect: "allow", lasts: "thisRequest", allowAlways: false }],
};

/**
 * The shim as the renderer composes it: Central's list through `shimApprovalWiring`, the launch's
 * named status (or none) on the status line. The screen reads `/permission` and one periodic
 * re-read runs; the status line is what is left.
 */
async function statusAfterTheScreenReads(
  centralWaiting: readonly WaitingRequest[],
  namedStatus: PluginApprovalState | undefined,
): Promise<{
  readonly approval: PluginApprovalState;
  readonly centralReads: number;
  /** The approval prompts the screen's `/permission` read was served. */
  readonly served: readonly unknown[];
}> {
  const scheduler = controlledScheduler();
  let centralReads = 0;
  const central: ApprovalGatewayPort = {
    list: async () => {
      centralReads += 1;
      return { status: "ready", items: centralWaiting };
    },
    decide: () => Promise.reject(new Error("no decision is made in this test")),
  };
  const events = new OpenCodeStream(() => {}, { directory: fixtureDirectory });
  const gate = new SessionPublicationGate({ scheduler: new ManualClockScheduler(),
    now: () => 0,
    sessionId: fixtureSessionId,
    sessionTitle: fixtureSession.title,
    binding: { machineId: "m", consumerId: "c", linkId: "l", attachmentId: "a", historyId: "h" },
    pageReader: fakeGatewayPages([]).reader,
    channel: {
      enabled: () => false,
      emitBegin: () => {},
      emitCheck: () => {},
      emitStale: () => {},
      publishLiveEvent: () => {},
    },
  });
  const shim = createOpenCodeShimWithController({
    attached: fixtureSession,
    temporaryDirectory: "/tmp/approvals",
    publicationGate: gate,
    events,
    trace: () => {},
    randomBytes: createDeterministicEntropyPort().randomBytes,
    approvals: shimApprovalWiring(central, namedStatus, scheduler.schedule),
    initialApprovalState: namedStatus ?? { kind: "none" },
  });
  const permissions = await shim.fetch(
    new Request(`${syntheticOrigin}/api/session/${encodeURIComponent(fixtureSessionId)}/permission`),
  );
  expect(permissions.status).toBe(200);
  const served = ((await permissions.json()) as { readonly data: readonly unknown[] }).data;
  scheduler.tick?.();
  for (let turn = 0; turn < 20; turn += 1) await Promise.resolve();
  shim.dispose();
  return { approval: shim.status.getStatus().approval, centralReads, served };
}

describe("a launch that names the approval status (--approval-status, review R2)", () => {
  test("a named status is shown as given, even when Central lists nothing waiting", async () => {
    // Arrange: Stage 1 names both statuses against a Gateway with no approvals.
    const named: readonly PluginApprovalState[] = [
      { kind: "waitingApproval", count: 2, message: "Waiting for 2 approval(s)" },
      { kind: "unavailable", reason: "Central is unreachable" },
    ];

    // Act
    const shown = await Promise.all(named.map((status) => statusAfterTheScreenReads([], status)));

    // Assert
    expect(shown.map((result) => result.approval)).toEqual([...named]);
    expect(shown.map((result) => result.centralReads)).toEqual([0, 0]);
  });

  test("with no status named, Central's list drives the status line", async () => {
    // Act
    const shown = await statusAfterTheScreenReads([waitingApproval], undefined);

    // Assert
    expect(shown.approval).toEqual({ kind: "waitingApproval", count: 1, message: "Waiting for 1 approval(s)" });
    expect(shown.centralReads).toBeGreaterThan(0);
  });
});

describe("the --approval-status flag as the CLI reads it (main.ts, verifier V-R2-1)", () => {
  test("a launch without the flag loads Central's waiting approvals", async () => {
    // Act: what `main.ts` hands the renderer when the flag is absent.
    const shown = await statusAfterTheScreenReads([waitingApproval], parseInitialApprovalState(undefined));

    // Assert
    expect(shown.centralReads).toBeGreaterThan(0);
    expect(shown.served).toHaveLength(1);
    expect(shown.approval).toEqual({ kind: "waitingApproval", count: 1, message: "Waiting for 1 approval(s)" });
  });

  test("each named flag is shown as given and Central is not read", async () => {
    // Arrange: Central has an approval waiting, which a named status must not show.
    const flags = ["none", "waitingApproval", "unavailable"] as const;

    // Act
    const shown = await Promise.all(
      flags.map((flag) => statusAfterTheScreenReads([waitingApproval], parseInitialApprovalState(flag))),
    );

    // Assert
    expect(shown.map((result) => result.approval)).toEqual([
      { kind: "none" },
      { kind: "waitingApproval", count: 1, message: "waiting for an approval; answer it in Central" },
      { kind: "unavailable", reason: "Central authority unavailable in Stage 1" },
    ]);
    expect(shown.map((result) => result.centralReads)).toEqual([0, 0, 0]);
    expect(shown.map((result) => result.served.length)).toEqual([0, 0, 0]);
  });
});

test("background list results cannot clear the focused session's approval", async () => {
  const events = new OpenCodeStream(() => {}, { directory: "/tmp/approvals" });
  const status = createShimStatusController({ events, trace: () => {}, refusedWriteCount: () => 0 });
  const signal = new AbortController().signal;
  await status.focusSession(SESSION, signal);
  const approvals = createShimApprovals({
    gateway: {
      list: async (id) => id === "offline"
        ? { status: "unavailable", reason: "offline" }
        : { status: "ready", items: id === SESSION ? [waitingApproval] : [] },
      decide: async () => { throw new Error("unexpected decision"); },
    },
    scheduleSync: controlledScheduler().schedule,
  }, { events, trace: () => {}, now: () => 0, randomBytes: createDeterministicEntropyPort().randomBytes }, status);
  try {
    for (const id of [SESSION, "empty", "offline"]) {
      await approvals.controller.sync(id, signal);
      expect(status.getStatus().approval.kind).toBe("waitingApproval");
    }
    await status.focusSession("empty", signal);
    expect(status.getStatus().approval.kind).toBe("none");
    await status.focusSession("offline", signal);
    expect(status.getStatus().approval.kind).toBe("unavailable");
  } finally {
    approvals.dispose();
  }
});
