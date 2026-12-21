import { expect, test } from "bun:test";
import { WitnessTracker } from "#app/opencode/publication-witness";
import { ManualClockScheduler } from "../../tests/support/manual-clock-scheduler.ts";

test("a missing witness ACK expires at 600 ms and a disabled witness pauses for 30 ms", async (): Promise<void> => {
  for (const enabled of [true, false]) {
    const scheduler = new ManualClockScheduler();
    const tracker = new WitnessTracker({
      scheduler,
      sessionId: "session",
      binding: { machineId: "m", consumerId: "c", linkId: "l", attachmentId: "a", historyId: "h" },
      channel: {
        enabled: () => enabled,
        emitBegin: () => {},
        emitCheck: () => {},
        emitStale: () => {},
        publishLiveEvent: () => {},
      },
    });
    let settled = false;
    const result = tracker
      .beginLoadHandshake({ id: "group", kind: "first", generation: 1 })
      .finally(() => {
        settled = true;
      });
    await scheduler.tick(enabled ? 599 : 29);
    expect(settled).toBe(false);
    await scheduler.tick(1);
    expect(settled).toBe(true);
    expect(await result).toBe(!enabled);
    expect(scheduler.pendingCount()).toBe(0);
  }
});
