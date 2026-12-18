import { describe, expect, test } from "bun:test";
import { createLaunchArgs, createLaunchConfig } from "#app/launch/launch-config";

describe("the TUI's auto-accept is off and cannot be turned on (R51 case 8)", () => {
  test("permissions prompt from launch and stay prompting when the settings ask to auto-accept", async () => {
    // Arrange
    const config = createLaunchConfig();

    // Act
    const initial = await config.get();
    const afterToggle = await config.update((draft) => {
      draft.session = { ...draft.session, permissions: "autoaccept", new_location: "launch", verbosity: "high" };
    });

    // Assert: the display toggle stays; auto-accept is put back to prompt.
    expect(initial.plugins).toEqual([]);
    expect(
      (
        await config.update((draft) => {
          draft.plugins = ["-switchboard.stage1"];
        })
      ).plugins,
    ).toEqual([]);
    expect(initial.session?.new_location).toBe("inherit");
    expect(afterToggle.session?.new_location).toBe("inherit");
    expect(initial.session?.permissions).toBe("prompt");
    expect(afterToggle.session?.permissions).toBe("prompt");
    expect(afterToggle.session?.verbosity).toBe("high");
    expect((await config.get()).session?.permissions).toBe("prompt");
  });

  test("the launch never passes the TUI's --auto", () => {
    expect(createLaunchArgs(undefined)).toEqual({});
    expect(createLaunchArgs("ses_1")).toEqual({ sessionID: "ses_1" });
  });
});
