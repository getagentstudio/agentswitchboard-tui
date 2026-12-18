import { test, expect } from "bun:test";
import { SessionAliasMap } from "#app/opencode/shim-session-aliases";
import { fixtureEndpoint } from "#app/session/fixture-display";
test("client retries share an operation and only one screen owns each target", () => {
  let now = 123;
  const map = new SessionAliasMap(() => now++);
  const id = map.operationIdForClient("ses_a");
  expect(id).toMatch(/^[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/);
  expect(map.operationIdForClient("ses_a")).toBe(id);
  expect(map.operationIdForClient("ses_b")).not.toBe(id);
  const target = { endpoint: fixtureEndpoint, sessionId: "router" };
  map.bind("ses_a", target);
  map.bind("ses_a", target);
  expect(map.routerId("ses_a")).toBe("router");
  expect(map.screenId("router")).toBe("ses_a");
  expect(map.screenId("listed")).toBe("listed");
  expect(() => map.bind("ses_b", target)).toThrow();
  expect(() => map.bind("ses_a", { ...target, sessionId: "new" })).toThrow();
});
