import { describe, expect, test } from "bun:test";
import {
  forkRequest,
  interruptRequest,
  mintCommandId,
  promptRequest,
  renameRequest,
} from "#app/driving/command-request-builders";

const NOW_MS = 1_765_000_000_000;
const ID = "01936b2e-1a2b-7c3d-8e4f-5a6b7c8d9e0f";

describe("the Router command requests this screen makes (Router command_call.rs)", () => {
  test("every command carries a numeric expiresAtMs a minute past now, which the Router requires", (): void => {
    // Arrange
    const requests = [
      promptRequest({ commandId: ID, text: "hi", delivery: "sendNow", displayAlias: "msg_row", nowMs: NOW_MS }),
      interruptRequest(ID, "turn-1", NOW_MS),
      renameRequest(ID, "Title", NOW_MS),
      forkRequest(ID, undefined, NOW_MS),
    ];

    // Act
    const expiries = requests.map((request) => request.expiresAtMs);

    // Assert
    expect(expiries).toEqual([NOW_MS + 60_000, NOW_MS + 60_000, NOW_MS + 60_000, NOW_MS + 60_000]);
    for (const request of requests) expect(request.requestId).toBe(ID);
  });

  test("a fork names the message it cuts at as cutItemId, and a whole-session fork names none", (): void => {
    // Act
    const cut = forkRequest(ID, "msg_7", NOW_MS);
    const whole = forkRequest(ID, undefined, NOW_MS);

    // Assert
    expect(cut.action).toEqual({ kind: "forkSession", cutItemId: "msg_7" });
    expect(whole.action).toEqual({ kind: "forkSession" });
  });

  test("a command id is a canonical lowercase UUIDv7 carrying the time it was made", (): void => {
    // Act
    const id = mintCommandId(NOW_MS, (count) => new Uint8Array(count).fill(0xff));

    // Assert
    expect(id).toMatch(/^[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/);
    expect(Number.parseInt(id.replaceAll("-", "").slice(0, 12), 16)).toBe(NOW_MS);
  });
});
