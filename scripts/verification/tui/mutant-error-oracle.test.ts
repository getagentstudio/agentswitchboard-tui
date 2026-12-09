import { expect, test } from "bun:test";
import { isBlockedEffectMutantError } from "./mutant-error-oracle.ts";

const mutantDir = "/tmp/s1p-test/mutant-effect-plugin";

test("F5 oracle accepts exact blocked `effect` module resolution error for the mutant plugin", (): void => {
  const realEvent = {
    kind: "tui-error",
    message: "plugin operation failed",
    tags: JSON.stringify({
      component: "plugin",
      id: 4,
      stage: "read",
      durationMs: 2,
      error: `Cannot find package 'effect' imported from ${mutantDir}/tui.tsx`,
      reconciliation: 1,
      target: mutantDir,
      entrypoint: `file://${mutantDir}/tui.tsx`,
    }),
  };
  expect(isBlockedEffectMutantError(realEvent, mutantDir)).toBe(true);
});

test("F5 oracle rejects unrelated errors carrying the same mutant-effect-plugin path", (): void => {
  const unrelatedSetupError = {
    kind: "tui-error",
    message: "plugin operation failed",
    tags: JSON.stringify({
      component: "plugin",
      id: 5,
      stage: "setup",
      durationMs: 1,
      error: "TypeError: boom in setup",
      target: mutantDir,
      entrypoint: `file://${mutantDir}/tui.tsx`,
    }),
  };
  expect(isBlockedEffectMutantError(unrelatedSetupError, mutantDir)).toBe(false);

  const unrelatedReadError = {
    kind: "tui-error",
    message: "plugin operation failed",
    tags: JSON.stringify({
      component: "plugin",
      id: 6,
      stage: "read",
      durationMs: 1,
      error: `SyntaxError: unexpected token imported from ${mutantDir}/tui.tsx`,
      target: mutantDir,
      entrypoint: `file://${mutantDir}/tui.tsx`,
    }),
  };
  expect(isBlockedEffectMutantError(unrelatedReadError, mutantDir)).toBe(false);

  const differentPackageError = {
    kind: "tui-error",
    message: "plugin operation failed",
    tags: JSON.stringify({
      component: "plugin",
      id: 7,
      stage: "read",
      durationMs: 1,
      error: `Cannot find package 'lodash' imported from ${mutantDir}/tui.tsx`,
      target: mutantDir,
      entrypoint: `file://${mutantDir}/tui.tsx`,
    }),
  };
  expect(isBlockedEffectMutantError(differentPackageError, mutantDir)).toBe(false);

  const teardownError = {
    kind: "tui-error",
    message: "plugin operation failed",
    tags: JSON.stringify({
      component: "plugin",
      id: 39,
      stage: "cleanup",
      error: "dispose is not a function",
      target: mutantDir,
    }),
  };
  expect(isBlockedEffectMutantError(teardownError, mutantDir)).toBe(false);
});
