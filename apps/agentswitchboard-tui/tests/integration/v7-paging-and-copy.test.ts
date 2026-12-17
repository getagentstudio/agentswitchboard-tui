import { describe, expect, test } from "bun:test";
import { Effect } from "#gateway/effect-runtime";
import { PAGE_MAX_BYTES } from "#gateway/transport/gateway-client";
import {
  assistantItem,
  countLines,
  gatewayTarget,
  startGateway,
  until,
  userItem,
  type FixtureItem,
} from "./real-gateway.ts";
import { composeScreen, type PageBody } from "./screen-composition.ts";

const users = (count: number, from = 1, text = (place: number) => `Message ${place}`): FixtureItem[] =>
  Array.from({ length: count }, (_, index) => userItem(`u${from + index}`, from + index, text(from + index)));

async function pageJson(response: Response): Promise<PageBody> {
  expect(response.status).toBe(200);
  return (await response.json()) as PageBody;
}

/** Oracle: the screen shows the item's newest body once a page carries it (R36). */
function showsLatestBody(rows: PageBody["data"], id: string, text: string): boolean {
  return rows.some((row) => row.id === `msg_${id}` && row.text === text);
}

/** Oracle: opening reads one ordinary page on demand, never the whole history (R35). */
function openedOnDemand(rows: number, pageRequests: bigint, asked: number): boolean {
  return rows <= asked && asked <= 200 && pageRequests === 1n;
}

describe("V7: the shim pages through the Gateway's bounded copy in whole messages", () => {
  test("V7.1/V7.5: a 60-message open reads one newest-20 page with zero prefetch, and two scrolls give all 60 rows in order", async (): Promise<void> => {
    const gateway = await startGateway({ items: users(60) });
    const screen = await composeScreen(gateway);
    try {
      const first = await pageJson(await screen.page("limit=20&order=desc"));
      const afterOpen = await gateway.stats();
      expect(first.data).toHaveLength(20);
      expect(openedOnDemand(first.data.length, afterOpen.pageRequestsTotal, 20)).toBe(true);
      expect(afterOpen.sourceReadsTotal).toBe(1n);
      await Bun.sleep(100);
      expect((await gateway.stats()).pageRequestsTotal).toBe(1n);

      const second = await pageJson(await screen.page(`limit=20&order=desc&cursor=${encodeURIComponent(first.cursor.next ?? "")}`));
      const third = await pageJson(await screen.page(`limit=20&order=desc&cursor=${encodeURIComponent(second.cursor.next ?? "")}`));
      const ids = [...first.data, ...second.data, ...third.data].map((row) => row.id);
      expect(ids).toEqual(Array.from({ length: 60 }, (_, index) => `msg_u${60 - index}`));
      expect(third.cursor.next).toBeUndefined();
      const afterScrolls = await gateway.stats();
      expect(afterScrolls.pageRequestsTotal).toBe(3n);
      // The first read overread the whole short history into the copy: scrolls read nothing new.
      expect(afterScrolls.sourceReadsTotal).toBe(1n);
    } finally {
      await screen.close();
      await gateway.stop();
    }
  });

  test("V7.2: a three-item assistant group split across two source reads arrives as one whole message", async (): Promise<void> => {
    // Newest 64 items: 62 user messages and the group's two newest items; its first item is the 65th.
    const items = [
      userItem("u0", 1, "Before the group"),
      assistantItem("a1", 2, "g", 2, "group part one"),
      assistantItem("a2", 3, "g", 2, "group part two"),
      assistantItem("a3", 4, "g", 2, "group part three"),
      ...users(62, 5),
    ];
    const gateway = await startGateway({ items });
    try {
      const reply = await Effect.runPromise(
        gateway.client.readPage(gatewayTarget, { selector: { kind: "newest" }, messageLimit: 63, maxBytes: PAGE_MAX_BYTES }, AbortSignal.timeout(5_000)),
      );
      if (reply.kind !== "ok") throw new Error(`expected a page, got ${reply.kind}`);
      const group = reply.page.messages[0]!;
      expect(group.items.map((item) => item.id)).toEqual(["a1", "a2", "a3"]);
      expect(reply.page.messages).toHaveLength(63);
      expect((await gateway.stats()).sourceReadsTotal).toBe(2n);
    } finally {
      await gateway.stop();
    }
  });

  test("V7.3/V7.11: a group larger than the page budget is refused whole and the screen shows no part of it", async (): Promise<void> => {
    // Eleven 400 KiB parts: each fits an item frame, the group (4.4 MiB) passes the 4 MiB bound.
    const chunk = "x".repeat(400 * 1024);
    const items = [
      userItem("u0", 1, "Before the huge group"),
      ...Array.from({ length: 11 }, (_, index) => assistantItem(`big${index}`, 2 + index, "huge", 2, chunk)),
    ];
    const gateway = await startGateway({ items });
    const screen = await composeScreen(gateway, { attach: false });
    try {
      const response = await screen.page("limit=20&order=desc");
      expect(response.status).toBe(503);
      expect(screen.gate.hasLoadedMessage("msg_huge")).toBe(false);
      expect(screen.gate.currentExpectedSnapshot().messages).toEqual([]);
    } finally {
      await screen.close();
      await gateway.stop();
    }
  });

  test("V7.6/V7.7: a byte-limited page is short with a cursor, and a 384 KiB single item arrives whole (wrapped at 4096 cols)", async (): Promise<void> => {
    const bigText = "b".repeat(384 * 1024 - 200);
    const items = [...users(8, 1, (place) => `${place}:${"m".repeat(300 * 1024)}`), userItem("u9", 9, bigText)];
    const gateway = await startGateway({ items });
    const screen = await composeScreen(gateway, { attach: false });
    try {
      const first = await pageJson(await screen.page("limit=20&order=desc"));
      expect(first.data[0]?.id).toBe("msg_u9");
      const rendered = first.data[0]?.text;
      if (typeof rendered !== "string") throw new Error("missing rendered user text");
      for (const line of rendered.split("\n")) expect(Bun.stringWidth(line)).toBeLessThanOrEqual(4096);
      expect(rendered.replaceAll("\n", "")).toBe(bigText);
      expect(first.data.length).toBeLessThan(9);
      expect(first.cursor.next).toBeDefined();
      const rest: string[] = [];
      let cursor = first.cursor.next;
      while (cursor) {
        const next = await pageJson(await screen.page(`limit=20&order=desc&cursor=${encodeURIComponent(cursor)}`));
        rest.push(...next.data.map((row) => row.id));
        cursor = next.cursor.next;
      }
      expect([...first.data.map((row) => row.id), ...rest]).toEqual(
        Array.from({ length: 9 }, (_, index) => `msg_u${9 - index}`),
      );

      // Read directly after the cursor walk so a second newest page cannot change its pin.
      const reply = await Effect.runPromise(
        gateway.client.readPage(
          gatewayTarget,
          { selector: { kind: "newest" }, messageLimit: 1, maxBytes: PAGE_MAX_BYTES },
          AbortSignal.timeout(5_000),
        ),
      );
      if (reply.kind !== "ok") throw new Error(`expected a page, got ${reply.kind}`);
      const item = reply.page.messages[0]?.items[0];
      if (item?.body.kind !== "user") throw new Error("expected the newest user item");
      expect(item.id).toBe("u9");
      expect(item.body.body.text.text).toBe(bigText);
    } finally {
      await screen.close();
      await gateway.stop();
    }
  });

  test("V7.8: cancelling the screen's page request cancels the held source read and frees its slot", async (): Promise<void> => {
    const gateway = await startGateway({ items: users(10), timing: { pageReadDelayMs: 5_000 } });
    const screen = await composeScreen(gateway);
    try {
      const abort = new AbortController();
      const pending = screen.page("limit=20&order=desc", abort.signal).catch((error: unknown) => error);
      await until("source read held", async () => ((await gateway.stats()).activeSlots === 1n ? true : undefined));
      abort.abort();
      await pending;
      const counters = await until("source read cancelled", async () => {
        const stats = await gateway.stats();
        return stats.sourceCancelsTotal === 1n ? stats : undefined;
      });
      expect(counters.activeSlots).toBe(0n);
      expect(countLines(await gateway.log(), "fixture-read-cancelled kind=page")).toBe(1);
    } finally {
      await screen.close();
      await gateway.stop();
    }
  });

  test("V7.4: closing the session drops the copy at once, and a read completing after the close never refills it", async (): Promise<void> => {
    const gateway = await startGateway({ items: users(40), timing: { pageReadDelayMs: 600 } });
    const screen = await composeScreen(gateway);
    try {
      await pageJson(await screen.page("limit=5&order=desc"));
      expect((await gateway.stats()).copyBytesCurrent).toBeGreaterThan(0n);

      // A second read is held in the source while the attachment (the session) closes.
      const late = Effect.runPromise(
        gateway.client.readPage(gatewayTarget, { selector: { kind: "newest" }, messageLimit: 5, maxBytes: PAGE_MAX_BYTES }, AbortSignal.timeout(5_000)),
      );
      await until("late read held", async () => ((await gateway.stats()).activeSlots === 1n ? true : undefined));
      await screen.close();
      await until("copy dropped on close", async () => ((await gateway.stats()).copyBytesCurrent === 0n ? true : undefined));
      const reply = await late;
      expect(reply.kind).toBe("startAgain");
      const after = await gateway.stats();
      expect(after.copyBytesCurrent).toBe(0n);
      expect(after.sessionsCached).toBe(0n);
    } finally {
      await gateway.stop();
    }
  });

  test("V7.9/V7.10: an unloaded item's live change reaches the older page that carries it; past the bound the range goes dirty and a fresh witnessed cut follows", async (): Promise<void> => {
    const items = users(100);
    const gateway = await startGateway(
      {
        items,
        liveScript: [
          [userItem("u1", 1, "u1 edited while unloaded")],
          [userItem("u2", 2, "u2 edit"), userItem("u3", 3, "u3 edit"), userItem("u4", 4, "u4 edit")],
        ],
      },
      ["--unloaded-changes", "2"],
    );
    const screen = await composeScreen(gateway);
    try {
      const first = await pageJson(await screen.page("limit=20&order=desc"));
      await until("first page witnessed", () => (screen.gate.hasActiveUnwitnessedBody() ? undefined : true));
      gateway.publish();
      await until("unloaded change retained", async () => ((await gateway.stats()).unloadedChangesCurrent === 1n ? true : undefined));

      // Scroll to the bottom: the page that carries u1 must show its live body.
      const rows: PageBody["data"][number][] = [...first.data];
      let cursor = first.cursor.next;
      while (cursor) {
        const next = await pageJson(await screen.page(`limit=200&order=desc&cursor=${encodeURIComponent(cursor)}`));
        rows.push(...next.data);
        cursor = next.cursor.next;
        await until("older page witnessed", () => (screen.gate.hasActiveUnwitnessedBody() ? undefined : true));
      }
      expect(showsLatestBody(rows, "u1", "u1 edited while unloaded")).toBe(true);

      // A wrong build that dropped the unloaded change and advanced would page the saved body:
      // a second Gateway that never saw the change shows what that build would draw.
      const dropped = await startGateway({ items });
      try {
        const wrong = await Effect.runPromise(
          dropped.client.readPage(gatewayTarget, { selector: { kind: "newest" }, messageLimit: 200, maxBytes: PAGE_MAX_BYTES }, AbortSignal.timeout(5_000)),
        );
        if (wrong.kind !== "ok") throw new Error("expected a page");
        const wrongRows = wrong.page.messages.flatMap((message) =>
          message.items.map((item) => ({
            id: `msg_${item.id}`,
            type: "user",
            text: item.body.kind === "user" ? item.body.body.text.text : "",
          })),
        );
        expect(showsLatestBody(wrongRows, "u1", "u1 edited while unloaded")).toBe(false);
      } finally {
        await dropped.stop();
      }

      // Crossing the bound: three more unloaded changes mark the range dirty.
      const refreshed = await pageJson(await screen.page("limit=20&order=desc"));
      await until("refresh witnessed", () => (screen.gate.hasActiveUnwitnessedBody() ? undefined : true));
      gateway.publish();
      await until("range dirty", async () => ((await gateway.stats()).dirtyRangesMarkedTotal === 1n ? true : undefined));
      expect((await gateway.stats()).unloadedChangesCurrent).toBe(0n);
      const dirty = await screen.page(`limit=20&order=desc&cursor=${encodeURIComponent(refreshed.cursor.next ?? "")}`);
      expect(dirty.status).toBe(503);
      expect(screen.stale).toContain("older-range-start-again");
      expect(screen.gate.isPositionFrozen()).toBe(true);

      // The fresh witnessed baseline cut reads current bodies and unfreezes the position.
      const fresh = await pageJson(await screen.page("limit=200&order=desc"));
      await until("fresh cut witnessed", () => (screen.gate.isPositionFrozen() ? undefined : true));
      expect(showsLatestBody(fresh.data, "u3", "u3 edit")).toBe(true);
    } finally {
      await screen.close();
      await gateway.stop();
    }
  });

  test("V7.12: opening never loads the whole history; a load-whole-history build fails the same check", async (): Promise<void> => {
    const gateway = await startGateway({ items: users(300) });
    const screen = await composeScreen(gateway);
    try {
      const first = await pageJson(await screen.page("limit=20&order=desc"));
      expect(openedOnDemand(first.data.length, (await gateway.stats()).pageRequestsTotal, 20)).toBe(true);
      // A build that loads the whole history at open asks for every message it can at once.
      const wholeHistory = await Effect.runPromise(
        gateway.client.readPage(gatewayTarget, { selector: { kind: "newest" }, messageLimit: 200, maxBytes: PAGE_MAX_BYTES }, AbortSignal.timeout(5_000)),
      );
      if (wholeHistory.kind !== "ok") throw new Error("expected a page");
      expect(openedOnDemand(wholeHistory.page.messages.length, 2n, 20)).toBe(false);
    } finally {
      await screen.close();
      await gateway.stop();
    }
  });
});
