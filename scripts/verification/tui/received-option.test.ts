import { expect, test } from "bun:test";
import { OutcomeMismatch } from "./journey-case-recorder.ts";
import { assertOptionReceived, type ResendOption } from "./received-option.ts";

/** A gateway that saved `saved` under the operation, as the fixture gateway answers resends. */
const gatewayThatSaved =
  (saved: number): ResendOption =>
  (optionId) =>
    Promise.resolve(optionId === saved ? "savedDecision" : "operationConflict");

test("the exact option is told apart from every other one the request offered", async (): Promise<void> => {
  const offered = [1, 2, 3];
  for (const expected of offered)
    for (const saved of offered) {
      const check = assertOptionReceived(gatewayThatSaved(saved), offered, expected);
      // A decline in place of an allow, or a lasting allow in place of one, also ends the request.
      if (saved === expected) await expect(check).resolves.toBeUndefined();
      else await expect(check).rejects.toBeInstanceOf(OutcomeMismatch);
    }
});

test("an answer that doesn't identify the option is not a pass", async (): Promise<void> => {
  for (const kind of ["alreadyDecided", "savedDecision", "notVisible", undefined])
    await expect(assertOptionReceived(() => Promise.resolve(kind), [1, 2, 3], 1)).rejects.toThrow(
      "expected the gateway to have received option 1",
    );
  await expect(assertOptionReceived(gatewayThatSaved(4), [1, 2, 3], 4)).rejects.toThrow("option 4");
});
