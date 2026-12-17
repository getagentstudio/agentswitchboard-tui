import { describe, expect, test } from "bun:test";
import { cargoBuildCommand } from "./cargo-build-command.ts";

describe("cargoBuildCommand", () => {
  test("uses plain cargo build when the cargo-gc plugin is not on PATH", () => {
    const looked: string[] = [];
    const command = cargoBuildCommand("agentstudio-gateway", (name) => {
      looked.push(name);
      return null;
    });

    expect(command).toEqual(["cargo", "build", "-p", "agentstudio-gateway", "--features", "fixture-gateway"]);
    expect(looked).toEqual(["cargo-gc"]);
  });

  test("uses cargo gc build when the cargo-gc plugin is on PATH", () => {
    const command = cargoBuildCommand("agentstudio-daemon", (name) =>
      name === "cargo-gc" ? "/plugins/cargo-gc" : null,
    );

    expect(command).toEqual(["cargo", "gc", "build", "-p", "agentstudio-daemon"]);
  });
});
