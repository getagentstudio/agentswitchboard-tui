import { expect, test } from "bun:test";
import { checkInterfaceWords } from "./interface-words.ts";

test("notices and waiting reasons use sentences even when the transcript discusses protocol errors", (): void => {
  checkInterfaceWords(["Message #409 contains UnexpectedStatus and forkUnsupported", "1 waiting · after this turn"], "transcript");
  for (const line of ["x ┃ ForkUnsupported", "Error: declared error 400", "1 waiting · stopSettling", "Refused: UnexpectedStatus", "x ┃ HTTP 502"]) {
    expect((): void => checkInterfaceWords([line], "frame")).toThrow("frame");
  }
});
