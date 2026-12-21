import { ManualClockScheduler } from "../../tests/support/manual-clock-scheduler.ts";
import { describe, expect, test } from "bun:test";
import type { GatewayRecord } from "#gateway/transport/gateway-frames";
import { fakeGatewayPages } from "#app/opencode/fake-gateway-pages";
import { fixtureDirectory, fixtureSession, fixtureSessionId } from "#app/session/fixture-display";
import { installLaunchTransport, syntheticOrigin } from "#app/launch/launch-transport";
import { createOpenCodeShimWithController } from "#app/opencode/open-code-shim";
import { OpenCodeStream } from "#app/opencode/open-code-stream";
import { SessionPublicationGate } from "#app/opencode/publication-gate";

function userRecords(count: number): GatewayRecord[] {
  return Array.from({ length: count }, (_, idx) => ({
    sequence: BigInt((idx + 1) * 3),
    event: {
      kind: "itemStarted" as const,
      item: { itemId: `msg_r${idx + 1}`, kind: { kind: "userMessage" as const }, text: `Message ${idx + 1}` },
    },
  }));
}

describe("OpenCode shim ordinary page limit (R35)", () => {
  test("R35: an ordinary page asks the Gateway once for at most 200 whole messages; 201 is refused with zero reads", async (): Promise<void> => {
    const { reader, calls } = fakeGatewayPages(userRecords(300));
    const gate = new SessionPublicationGate({ scheduler: new ManualClockScheduler(), now: () => 0,
      sessionId: fixtureSessionId,
      sessionTitle: fixtureSession.title,
      binding: {
        machineId: "01890f2e-7b4c-7cc0-98c4-000000000001",
        consumerId: "tui-test",
        linkId: "link-1",
        attachmentId: "att-1",
        historyId: "hist-1",
      },
      pageReader: reader,
      fallbackPauseMs: 0,
      channel: {
        enabled: () => false,
        emitBegin: () => {},
        emitCheck: () => {},
        emitStale: () => {},
        publishLiveEvent: () => {},
      },
    });
    const events = new OpenCodeStream((): void => {}, { directory: fixtureDirectory });
    const shim = createOpenCodeShimWithController({
      events,
      publicationGate: gate,
      attached: fixtureSession,
      temporaryDirectory: "/tmp/r35",
      trace: (): void => {},
    });
    const transport = installLaunchTransport(shim.fetch, (): void => {});
    try {
      const refused = await fetch(`${syntheticOrigin}/api/session/${fixtureSessionId}/message?limit=201`);
      expect(refused.status).toBe(400);
      expect(calls).toHaveLength(0);

      const page = await fetch(`${syntheticOrigin}/api/session/${fixtureSessionId}/message?limit=200`);
      expect(page.status).toBe(200);
      const body = (await page.json()) as { readonly data: readonly unknown[]; readonly cursor: { readonly next?: string } };
      expect(body.data).toHaveLength(200);
      expect(body.cursor.next).toBeDefined();
      // One read for the one page: no open-all, no prefetch of the older 100.
      expect(calls).toEqual([{ selector: { kind: "newest" }, messageLimit: 200 }]);
    } finally {
      transport.close();
    }
  });
});
