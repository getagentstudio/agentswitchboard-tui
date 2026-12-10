import { expect, test } from "bun:test";
import type { GatewaySearchReply } from "#gateway/transport/gateway-client";
import { ShimSearchRoutes } from "#app/opencode/shim-search-routes";

const target = {
  endpoint: { serviceId: "00000000-0000-4000-8000-000000000001", endpointId: "far-mac" },
  sessionId: "ses_remote",
};

const hitRef = (place: string) => ({ historyId: "history-1", itemId: `item-${place}`, place, revision: place });

test("a Router hit without snippet, depth or cut reaches the plugin with an empty snippet and no depth; a measured hit keeps its own", async (): Promise<void> => {
  // Arrange: one hit as a Router search over the link sends it, one as the local Gateway measures it.
  const reply: GatewaySearchReply = {
    kind: "ok",
    truncated: false,
    hits: [
      { target, hit: hitRef("7"), matchedField: "assistantText" },
      {
        target,
        hit: hitRef("9"),
        matchedField: "userMessage",
        snippet: "the build failed",
        depthAtCut: 4,
        cut: { kind: "savedHistory", historyId: "history-1", event: "40" },
      },
    ],
  };
  const routes = new ShimSearchRoutes({
    searchReader: () => ({ search: async () => reply }),
    gates: new Map(),
    trace: () => {},
  });

  // Act
  const answer = await routes.search({ sessionId: "ses_remote", generation: 1n, words: "build" });

  // Assert: strict, so a field present as undefined is a failure, not an absent field.
  expect(answer).toStrictEqual({
    generation: 1,
    outcome: {
      kind: "hits",
      truncated: false,
      hits: [
        { hit: hitRef("7"), matchedField: "assistantText", snippet: "" },
        {
          hit: hitRef("9"),
          matchedField: "userMessage",
          snippet: "the build failed",
          depthAtCut: 4,
          cut: { kind: "savedHistory", historyId: "history-1", event: "40" },
        },
      ],
    },
  });
});
