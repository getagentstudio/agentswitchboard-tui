import { expect, test } from "bun:test";
import { hasNewPromptReceipt } from "./prompt-receipt.ts";

test("only a newer autoPrompt receipt after Enter confirms submission", () => {
  const prior = "fixture-observe-open id=1 epoch=1 sequence=520\nfixture-published epoch=1 sequence=523\n";
  const check = (receipt: string) => hasNewPromptReceipt(prior + receipt, prior.length);
  const command = "fixture-command id=id action=autoPrompt receipt=";
  expect(check(command + "524\n")).toBe(true);
  expect(check(command + "523\n")).toBe(false);
  expect(check(command + "521\n")).toBe(false);
  expect(check(command + "524")).toBe(false);
  expect(check("fixture-command id=id action=compactSession receipt=524\n")).toBe(false);
  expect(hasNewPromptReceipt(command + "524\n", 0)).toBe(false);
  const big = command + "9007199254740992\n";
  expect(hasNewPromptReceipt(big + command + "9007199254740993\n", big.length)).toBe(true);
});
