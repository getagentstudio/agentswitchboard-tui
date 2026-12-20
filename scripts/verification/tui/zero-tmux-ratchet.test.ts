import { expect, test } from "bun:test";
import { resolve } from "node:path";
import { findForbiddenTmuxMatches, scanRepositoryForTmux } from "./zero-tmux-ratchet.ts";

test("verification and product sources have no multiplexer dependency", () => {
  expect(scanRepositoryForTmux(resolve(import.meta.dir, "../../.."))).toEqual([]);
});

test("commands, socket names, and executable lookup are forbidden regardless of case", () => {
  const source = [
    "tmux new-session",
    "tmux.sock",
    'Bun.which("TMUX")',
    'command("tmux", args)',
  ].join("\n");
  expect(findForbiddenTmuxMatches("scripts/check.ts", source).map((match) => match.line)).toEqual([
    1, 2, 3, 4,
  ]);
});

test("only product environment passthrough is exempt", () => {
  const variable = "const terminal = process.env.TMUX";
  expect(findForbiddenTmuxMatches("apps/client.ts", variable)).toEqual([]);
  expect(findForbiddenTmuxMatches("packages/client.rs", 'env::var_os("TMUX")')).toEqual([]);
  const launcher = "crates/agstui-launcher/src/main.rs";
  expect(findForbiddenTmuxMatches(launcher, 'env::var_os("TMUX")')).toEqual([]);
  expect(findForbiddenTmuxMatches(launcher, 'Command::new("tmux")')).toHaveLength(1);
  expect(findForbiddenTmuxMatches("scripts/check.ts", variable)).toHaveLength(1);
  expect(findForbiddenTmuxMatches("apps/client.ts", variable + '; Bun.which("tmux")')).toHaveLength(
    1,
  );
});
