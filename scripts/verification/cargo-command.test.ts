import { describe, expect, test } from "bun:test";
import { cargoArgs, cargoCommand, type ExecutableLookup } from "./cargo-command.ts";

const withCargoGc: ExecutableLookup = (name) => (name === "cargo-gc" ? "/Users/dev/.cargo/bin/cargo-gc" : null);
const withoutCargoGc: ExecutableLookup = () => null;

describe("cargoArgs and cargoCommand", () => {
  test("prefix gc when the cargo-gc plugin is on PATH", () => {
    expect(cargoArgs(["build", "--locked"], withCargoGc)).toEqual(["gc", "build", "--locked"]);
    expect(cargoCommand(["nextest", "run"], withCargoGc)).toEqual(["cargo", "gc", "nextest", "run"]);
  });

  test("leave the subcommand bare when the cargo-gc plugin is not on PATH", () => {
    const looked: string[] = [];
    const recordingLookup: ExecutableLookup = (name) => {
      looked.push(name);
      return null;
    };

    expect(cargoArgs(["build", "--locked"], recordingLookup)).toEqual(["build", "--locked"]);
    expect(cargoCommand(["nextest", "run"], withoutCargoGc)).toEqual(["cargo", "nextest", "run"]);
    expect(looked).toEqual(["cargo-gc"]);
  });

  test("never mutate or alias the caller's arguments", () => {
    const args = ["build", "-p", "agentstudio-gateway"];
    const snapshot = [...args];

    const withGc = cargoArgs(args, withCargoGc);
    const withoutGc = cargoArgs(args, withoutCargoGc);
    withoutGc.push("--release");

    expect(args).toEqual(snapshot);
    expect(withGc).not.toBe(args);
    expect(withoutGc).not.toBe(args);
  });
});
