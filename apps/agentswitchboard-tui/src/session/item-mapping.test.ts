import { describe, expect, test } from "bun:test";
import { Effect } from "#gateway/effect-runtime";
import type { RouterItem } from "#gateway/contract/generated-contract";
import type { GatewayClient } from "#gateway/transport/gateway-client";
import type { GatewayFrame, GatewayRecord } from "#gateway/transport/gateway-frames";
import { okPageReply } from "#app/opencode/fake-gateway-pages";
import { userRowRouterItemIds } from "#app/opencode/publication-paging";
import { createGatewayAttachment } from "#app/session/gateway-attachment";
import { projectRouterItemsToOpenCodeMessages, stableMessageId, userRowId } from "#app/session/item-mapping";

function userItem(id: string, place: number, displayAlias?: string | null): RouterItem {
  return {
    id,
    turn: `t_${id}`,
    order: String(place),
    firstSeenAtMs: 1_700_000_000_000 + place,
    body: {
      kind: "user",
      body: {
        kind: "message",
        sender: "",
        text: { cut: false, text: `text of ${id}` },
        ...(displayAlias === undefined ? {} : { displayAlias }),
      },
    },
  };
}

describe("a user row's id on every screen and replay (R47)", () => {
  test("a page shows a user item under the sender's display alias and keeps the Router's item for a cut fork", (): void => {
    // Arrange
    const items = [userItem("router-item-1", 1, "msg_sender_row"), userItem("router-item-2", 2)];

    // Act
    const rows = projectRouterItemsToOpenCodeMessages(items).map((message) => message.id);
    const routerItemIds = userRowRouterItemIds(items);

    // Assert
    expect(rows).toEqual(["msg_sender_row", stableMessageId("router-item-2")]);
    expect(routerItemIds.get("msg_sender_row")).toBe("router-item-1");
    expect(routerItemIds.get(stableMessageId("router-item-2"))).toBe("router-item-2");
  });

  test("an empty, null or absent alias falls back to the id derived from the Router's item", (): void => {
    // Act
    const empty = userRowId(userItem("router-item-3", 3, ""));
    const absent = userRowId(userItem("router-item-4", 4));
    const nullAlias = userRowId(userItem("router-item-5", 5, null));

    // Assert
    expect(empty).toBe(stableMessageId("router-item-3"));
    expect(absent).toBe(stableMessageId("router-item-4"));
    expect(nullAlias).toBe(stableMessageId("router-item-5"));
  });

  test("a live and a snapshot user item arrive under the alias with the Router's item behind them", async (): Promise<void> => {
    // Arrange
    const record = (sequence: bigint, item: RouterItem): GatewayRecord => ({ sequence, event: { kind: "sessionItem", item } });
    const cursor = (sequence: bigint) => ({ epoch: 1n, sequence });
    const frames: GatewayFrame[] = [
      { kind: "history", cursor: cursor(1n), record: record(1n, userItem("router-item-1", 1, "msg_sender_row")), rawData: "" },
      { kind: "snapshotEnd", cursor: cursor(1n) },
      { kind: "live", cursor: cursor(2n), record: record(2n, userItem("router-item-2", 2, "msg_second_row")), rawData: "" },
      { kind: "ended", reason: "completed" },
    ];
    async function* feed(): AsyncGenerator<GatewayFrame> {
      yield* frames;
    }
    const endpoint = { serviceId: "00000000-0000-4000-8000-000000000001", endpointId: "claude-local" };
    const client: GatewayClient = {
      inspect: (target) =>
        Effect.succeed({
          target,
          history: "available",
          readiness: { kind: "live", historyId: "history-1", savedHead: "2", routerRunId: "run-1" },
        }),
      observe: () => Effect.succeed(feed()),
      readPage: () => Effect.succeed(okPageReply({ asOf: 1n, items: [] })),
      search: () => Effect.succeed({ kind: "ok", hits: [], truncated: false }),
      stats: () => Effect.die("not part of this check"),
      focusSession: () => Effect.die("not part of this check"),
    };

    // Act
    const admission = await createGatewayAttachment(client, endpoint).open("ses_fixture");
    if (admission.kind !== "attached") throw new Error("Expected an attachment");
    const reader = admission.attachment.observations.getReader();
    const snapshot = (await reader.read()).value;
    const live = (await reader.read()).value;
    admission.attachment.close();

    // Assert
    expect(snapshot?.kind === "snapshot" ? snapshot.snapshot.entries : []).toEqual([
      expect.objectContaining({ id: "msg_sender_row", kind: "user", routerItemId: "router-item-1" }),
    ]);
    expect(live).toMatchObject({
      kind: "event",
      event: { kind: "entry", entry: { id: "msg_second_row", routerItemId: "router-item-2" } },
    });
  });
});
