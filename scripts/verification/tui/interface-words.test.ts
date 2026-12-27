import { expect, test } from "bun:test";
import { checkInterfaceWords } from "./interface-words.ts";

test("notices and waiting reasons use sentences even when the transcript discusses protocol errors", (): void => {
  checkInterfaceWords(["Message #409 contains UnexpectedStatus and forkUnsupported", "1 waiting · after this turn"], "transcript");
  for (const line of ["x ┃ ForkUnsupported", "Error: declared error 400", "1 waiting · stopSettling", "Refused: UnexpectedStatus", "x ┃ HTTP 502", "Not sent: agentCannot", "Cancelled: stageRetired"]) {
    expect((): void => checkInterfaceWords([line], "frame")).toThrow("frame");
  }
});

test("wrapped notices reject API tags but permit English explanations", (): void => {
  checkInterfaceWords(["1 waiting · held: the Router was restarted", "2. draft · held: you stopped the turn"], "queue");
  for (const line of ["1 waiting · restarted", "1 waiting · held: stopSettling", " ┃ SessionCommandRefused: A turn is   x  ┃", "Error: NamedTurnRequired"]) {
    expect((): void => checkInterfaceWords([line], "frame")).toThrow("frame");
  }
});
