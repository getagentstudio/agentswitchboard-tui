import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { commands } from "./command-titles.ts";

test("every scripted palette title is registered by the pinned shell or Switchboard", () => {
  const plugin = "ui-rs/crates/agstui-switchboard-plugin/src/";
  const read = (file: string) => readFileSync(new URL("../../../" + file, import.meta.url), "utf8");
  const controls = read(plugin + "session_controls.rs");
  const controlState = read(plugin + "control_state.rs");
  const actions = read("vendors/opencode/packages/cli-rs/crates/tui/src/routes/session/actions.rs");
  const declarations = [
    ...actions.matchAll(/command\("session\.(?:fork|compact)", "([^"]+)", [^)]+\)\.palette\(/g),
    ...controlState.slice(0, controlState.indexOf("fn sendable")).matchAll(/\((?:SEND|DELETE|PULL|RESUME|RENAME), "([^"]+)"\)/g),
    ...controls.matchAll(/Command::new\(PARENT\)\s*\.title\("([^"]+)"\)/g),
    ...read(plugin + "driving_status_surface.rs").matchAll(/\(RECONNECT, "([^"]+)"\)/g),
    ...read(plugin + "search_dialog_surface.rs").matchAll(/register_dialog\(setup, NAME, "([^"]+)"\)/g),
  ];
  expect(declarations.map(match => match[1]).sort()).toEqual(Object.values(commands).sort());
});
