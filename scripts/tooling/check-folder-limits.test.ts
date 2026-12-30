import { expect, test } from "bun:test";
import { existsSync, readFileSync, renameSync, unlinkSync } from "node:fs";
import { join } from "node:path";
import { TemporaryGitRepository } from "../../review/src/test-support/temporary-git-repository.ts";
import { evaluateFolderFileCounts, folderFileCountConfig } from "./check-folder-limits.ts";

const script = "scripts/tooling/check-folder-limits.ts";
const baseline = "architecture/folder-file-count-baseline.json";
const limits = { excludeUnitTestSiblings: true, maxSrcRootFiles: 8, maxSubfolderFiles: 16 };

function inRepository(run: (repo: TemporaryGitRepository) => void): void {
  const repo = new TemporaryGitRepository();
  try {
    run(repo);
  } finally {
    repo.remove();
  }
}

function addFiles(repo: TemporaryGitRepository, directory: string, count: number): void {
  for (let index = 1; index <= count; index++) repo.write(`${directory}/widget_${index}.rs`, "");
}

interface CheckResult {
  readonly status: number;
  readonly stdout: string;
  readonly stderr: string;
}

function check(cwd: string, args: readonly string[] = [], blessEnv = false): CheckResult {
  const result = Bun.spawnSync(
    [process.execPath, "run", join(import.meta.dir, "check-folder-limits.ts"), ...args],
    {
      cwd,
      env: { PATH: process.env.PATH, ARCHITECTURE_BLESS: blessEnv ? "1" : "0" },
    },
  );
  return {
    status: result.exitCode,
    stdout: result.stdout.toString(),
    stderr: result.stderr.toString(),
  };
}

function mapping(value: unknown): Record<string, unknown> {
  if (!value || typeof value !== "object" || Array.isArray(value))
    throw new Error("Expected YAML mapping");
  return Object.fromEntries(Object.entries(value));
}

test("CI runs the base-aware folder check between quarantine validation and Bun tests", () => {
  const workflow = mapping(Bun.YAML.parse(readFileSync(".github/workflows/ci.yml", "utf8")));
  const raw = mapping(mapping(workflow.jobs).typescript).steps;
  if (!Array.isArray(raw)) throw new Error("Missing TypeScript steps");
  const steps = raw.map(mapping);
  const index = steps.findIndex((step) => step.name === "Validate flake quarantine");
  expect(index).toBeGreaterThanOrEqual(0);
  expect(steps[index + 1]).toMatchObject({
    name: "Enforce folder file count limits",
    env: {
      FOLDER_LIMIT_BASE_SHA:
        "${{ github.event.pull_request.base.sha || github.event.merge_group.base_sha || '' }}",
    },
  });
  expect(steps[index + 2]?.run).toBe("bun test");
  expect(steps[index + 1]?.run).toContain(`bun run ${script} --base-ref "$FOLDER_LIMIT_BASE_SHA"`);
});

test("counts direct children at 8 and 16, including tracked, untracked and tests siblings", () => {
  inRepository((repo) => {
    repo.write(".gitignore", "ignored.rs\n");
    addFiles(repo, "crates/a/src", 8);
    addFiles(repo, "crates/a/src/deep", 16);
    addFiles(repo, "ui-rs/b/tests/src", 16);
    const initial = repo.commitAll("at limits");
    for (const name of [
      "ignored.rs",
      "unit_test.rs",
      "view.test.ts",
      "view.spec.tsx",
      "ignored.md",
    ])
      repo.write(`crates/a/src/${name}`, "");
    const passing = check(join(repo.root, "crates/a"), ["--base-ref", initial]);
    expect(passing.status).toBe(0);
    expect(passing.stdout).toContain("3 folders");
    expect(passing.stderr).toBe("");

    repo.write("crates/a/src/new file.tsx", "");
    repo.write("crates/a/src/deep/extra.ts", "");
    repo.write("ui-rs/b/tests/src/view.test.tsx", "");
    const failing = check(repo.root);
    expect(failing.status).toBe(1);
    expect(failing.stderr).toContain('"crates/a/src" (src-root) has 9 files (limit 8)');
    expect(failing.stderr).toContain('"crates/a/src/deep" (subfolder) has 17 files (limit 16)');
    expect(failing.stderr).toContain('"ui-rs/b/tests/src" (subfolder) has 17 files (limit 16)');
    expect(failing.stderr).toContain(
      "Shared prefixes: widget_* (8). Split into subfolders. Do not raise the baseline.",
    );
  });
});

test("bootstrap writes sorted counts, then warns at equality and refuses both growth and additions", () => {
  inRepository((repo) => {
    addFiles(repo, "a/src", 9);
    addFiles(repo, "Z/tests", 17);
    const before = repo.commitAll("first merge");
    const file = join(repo.root, baseline);
    expect(check(repo.root, ["--bless", "--base-ref", before]).status).toBe(0);
    const expected =
      JSON.stringify({ folders: { "Z/tests": 17, "a/src": 9 }, limits }, null, 2) + "\n";
    expect(readFileSync(file, "utf8")).toBe(expected);
    const same = check(repo.root);
    expect(same.status).toBe(0);
    expect(same.stderr).toContain(
      'Folder file count warning: "a/src" (src-root) has 9 files (limit 8, baseline 9). Shared prefixes: widget_* (9).',
    );

    repo.write("a/src/extra.rs", "");
    addFiles(repo, "b/src", 9);
    for (const args of [[], ["--bless"]]) {
      const result = check(repo.root, args);
      expect(result.status).toBe(1);
      expect(result.stderr).toContain("10 files (limit 8, baseline 9)");
      expect(result.stderr).toContain('"b/src" (src-root) has 9 files');
      expect(readFileSync(file, "utf8")).toBe(expected);
    }
  });
});

test("only source siblings obey the exclusion toggle and excluded trees stay out", () => {
  const names = ["one_test.rs", "two.spec.ts", "three.spec.tsx", "four.test.ts", "five.test.tsx"];
  const paths = [
    "test.rs",
    "docs/a/src/foo.ts",
    "tmp/src/a.rs",
    ".agents/src/a.rs",
    ".claude/src/a.rs",
    "review/src/a.rs",
    "not-src/foo.ts",
    ...[
      "generated",
      "__generated__",
      "vendor",
      "vendors",
      "target",
      "node_modules",
      "dist",
      "build",
      "test-fixtures",
    ].map((dir) => `src/${dir}/a.rs`),
    ...["src", "src/views", "tests", "tests/src", "src/tests"].flatMap((dir) =>
      names.map((name) => `${dir}/${name}`),
    ),
  ];
  for (const excludeUnitTestSiblings of [true, false]) {
    const config = {
      ...folderFileCountConfig,
      excludeUnitTestSiblings,
      maxSrcRootFiles: 4,
      maxSubfolderFiles: 4,
    };
    const result = evaluateFolderFileCounts([...paths, ...paths], {}, config);
    const expected = {
      tests: 5,
      "tests/src": 5,
      "src/tests": 5,
      ...(excludeUnitTestSiblings ? {} : { src: 5, "src/views": 5 }),
    };
    expect(result.foldersChecked).toBe(Object.keys(expected).length);
    expect(result.overLimit).toEqual(expected);
  }
});

test("prefixes ignore entry points, rank repeated names and break ties in ASCII order", () => {
  const paths = [
    "index.ts",
    "index.tsx",
    "mod.rs",
    "lib.rs",
    "main.rs",
    "lib_core.rs",
    "viewOne.ts",
    "ViewTwo.tsx",
    "beta-one.ts",
    "beta_two.rs",
    "alpha_a.rs",
    "alpha_b.rs",
    "hot_start.rs",
    "hotStop.ts",
    "hot-end.tsx",
  ];
  const result = evaluateFolderFileCounts(paths.map((name) => `src/${name}`));
  expect(result.errors[0]).toContain("Shared prefixes: hot_* (3), alpha_* (2), beta_* (2).");
  const unique = evaluateFolderFileCounts(
    paths.slice(0, 6).map((name) => `src/${name}`),
    {},
    {
      ...folderFileCountConfig,
      maxSrcRootFiles: 5,
    },
  );
  expect(unique.errors[0]).toContain("Shared prefixes: (none).");
});

test("unstaged moves, deletes and stale entries require a lower baseline before passing", () => {
  inRepository((repo) => {
    addFiles(repo, "src", 10);
    addFiles(repo, "lib/src", 9);
    repo.write(
      baseline,
      JSON.stringify({
        folders: { src: 10, "lib/src": 9, "gone/tests": 17, "stale/src": 2 },
        limits,
      }),
    );
    const base = repo.commitAll("existing exceptions");
    renameSync(join(repo.root, "src/widget_1.rs"), join(repo.root, "moved.rs"));
    unlinkSync(join(repo.root, "lib/src/widget_1.rs"));
    const args = ["--base-ref", base];
    const result = check(repo.root, args);
    expect(result.status).toBe(1);
    expect(result.stderr).toContain("shrank from baseline 10 to 9 (limit 8)");
    expect(result.stderr).toContain('"lib/src" is no longer over the limit (baseline 9, now 8)');
    expect(result.stderr).toContain(
      '"gone/tests" is no longer over the limit (baseline 17, now 0)',
    );
    expect(result.stderr).toContain('"stale/src" is no longer over the limit (baseline 2, now 0)');
    expect(
      result.stderr.split(`Record the lower baseline with: bun run ${script} --bless`),
    ).toHaveLength(5);
    expect(check(repo.root, args, true).status).toBe(0);
    expect(JSON.parse(readFileSync(join(repo.root, baseline), "utf8"))).toEqual({
      folders: { src: 9 },
      limits,
    });
    expect(check(repo.root, args).status).toBe(0);
  });
});

test("the base commit prevents matching a raised allowance or adding a new one, even on bless", () => {
  inRepository((repo) => {
    const path = "custom baseline.json";
    repo.write(path, JSON.stringify({ folders: { src: 9 }, limits }));
    const base = repo.commitAll("original");
    addFiles(repo, "src", 10);
    addFiles(repo, "tests", 17);
    const edited = JSON.stringify({ folders: { src: 10, tests: 17 }, limits });
    repo.write(path, edited);
    const args = ["--base-ref", base, "--baseline", path];
    for (const mode of [[], ["--bless"]]) {
      const result = check(repo.root, [...args, ...mode]);
      expect(result.status).toBe(1);
      expect(result.stderr).toContain(`"src" raised its baseline from 9 to 10 compared to ${base}`);
      expect(result.stderr).toContain(`"tests" was added to the baseline (17) compared to ${base}`);
      expect(readFileSync(join(repo.root, path), "utf8")).toBe(edited);
    }
    unlinkSync(join(repo.root, path));
    expect(check(repo.root, args).stderr).toContain("was deleted");
    const deleted = check(repo.root, [...args, "--bless"]);
    expect(deleted.status).toBe(1);
    expect(deleted.stderr).toContain("was deleted");
    expect(deleted.stderr).toContain("raised its baseline");
    expect(deleted.stderr).toContain("was added");
    expect(existsSync(join(repo.root, path))).toBe(false);
  });
});

test("a deleted baseline still fails when no folder exceeds its limit", () => {
  inRepository((repo) => {
    repo.write(baseline, '{"folders":{}}');
    const base = repo.commitAll("no exceptions");
    const path = join(repo.root, baseline);
    unlinkSync(path);
    for (const mode of [[], ["--bless"]]) {
      const result = check(repo.root, ["--base-ref", base, ...mode]);
      expect(result.status).toBe(1);
      expect(result.stderr).toContain("was deleted");
      expect(existsSync(path)).toBe(false);
    }
  });
});

test("base limits cannot be removed or raised by edits or the proposed bless output", () => {
  inRepository((repo) => {
    const strict = { ...limits, maxSrcRootFiles: 7, maxSubfolderFiles: 15 };
    const original = JSON.stringify({ folders: {}, limits: strict });
    repo.write(baseline, original);
    const base = repo.commitAll("stricter limits");
    const args = ["--base-ref", base];
    const result = check(repo.root, [...args, "--bless"]);
    expect(result.status).toBe(1);
    expect(result.stderr).toContain("maxSrcRootFiles");
    expect(result.stderr).toContain("maxSubfolderFiles");
    expect(readFileSync(join(repo.root, baseline), "utf8")).toBe(original);
    for (const candidate of [
      undefined,
      { ...strict, maxSrcRootFiles: 8 },
      { ...strict, maxSubfolderFiles: 16 },
    ]) {
      repo.write(baseline, JSON.stringify({ folders: {}, limits: candidate }));
      expect(check(repo.root, args).status).toBe(1);
    }
  });
});

test("live limits cannot relax a stricter working baseline even without a base ref", () => {
  inRepository((repo) => {
    const strict = { maxSrcRootFiles: 5, maxSubfolderFiles: 5, excludeUnitTestSiblings: false };
    const original = JSON.stringify({ folders: {}, limits: strict });
    repo.write(baseline, original);
    for (const args of [[], ["--bless"]]) {
      const result = check(repo.root, args);
      expect(result.status).toBe(1);
      for (const key of Object.keys(strict)) expect(result.stderr).toContain(key);
      expect(readFileSync(join(repo.root, baseline), "utf8")).toBe(original);
    }
  });
});

test("tighter live limits require blessing once and survive a base comparison", () => {
  inRepository((repo) => {
    const loose = { ...limits, maxSrcRootFiles: 9, maxSubfolderFiles: 17 };
    repo.write(baseline, JSON.stringify({ folders: {}, limits: loose }));
    const args = ["--base-ref", repo.commitAll("before tightening")];
    const stale = check(repo.root, args);
    expect(stale.status).toBe(1);
    expect(stale.stderr).toContain("maxSrcRootFiles");
    expect(stale.stderr).toContain("maxSubfolderFiles");
    expect(stale.stderr).toContain(`bun run ${script} --bless`);
    expect(check(repo.root, [...args, "--bless"]).status).toBe(0);
    expect(JSON.parse(readFileSync(join(repo.root, baseline), "utf8"))).toEqual({
      folders: {},
      limits,
    });
    expect(check(repo.root, args).status).toBe(0);
  });
});

test("blessing cannot hide removed or raised working limits from the base commit", () => {
  inRepository((repo) => {
    repo.write(baseline, JSON.stringify({ folders: {}, limits }));
    const base = repo.commitAll("recorded policy");
    for (const candidate of [undefined, { ...limits, maxSrcRootFiles: 9 }]) {
      const edited = JSON.stringify({ folders: {}, limits: candidate });
      repo.write(baseline, edited);
      const result = check(repo.root, ["--base-ref", base, "--bless"]);
      expect(result.status).toBe(1);
      expect(result.stderr).toContain(base);
      expect(readFileSync(join(repo.root, baseline), "utf8")).toBe(edited);
    }
  });
});

test("removing a folder from the baseline cannot hide a live limit increase from the base", () => {
  inRepository((repo) => {
    const strict = { ...limits, maxSrcRootFiles: 5 };
    addFiles(repo, "src", 6);
    repo.write(baseline, JSON.stringify({ folders: { src: 6 }, limits: strict }));
    const base = repo.commitAll("six files with a five-file limit");
    const edited = JSON.stringify({ folders: {}, limits: strict });
    repo.write(baseline, edited);
    for (const mode of [[], ["--bless"]]) {
      const result = check(repo.root, ["--base-ref", base, ...mode]);
      expect(result.status).toBe(1);
      expect(result.stderr).toContain("maxSrcRootFiles");
      expect(result.stderr).toContain(base);
      expect(readFileSync(join(repo.root, baseline), "utf8")).toBe(edited);
    }
  });
});

test("the base protects sibling counting even when the working limits match the live config", () => {
  inRepository((repo) => {
    const strict = { ...limits, excludeUnitTestSiblings: false };
    repo.write(baseline, JSON.stringify({ folders: {}, limits: strict }));
    const base = repo.commitAll("count unit tests");
    const edited = JSON.stringify({ folders: {}, limits });
    repo.write(baseline, edited);
    for (const mode of [[], ["--bless"]]) {
      const result = check(repo.root, ["--base-ref", base, ...mode]);
      expect(result.status).toBe(1);
      expect(result.stderr).toContain("excludeUnitTestSiblings");
      expect(result.stderr).toContain(base);
      expect(readFileSync(join(repo.root, baseline), "utf8")).toBe(edited);
    }
  });
});

test("invalid current and committed baselines fail closed without overwriting bytes", () => {
  inRepository((repo) => {
    for (const raw of [
      "{",
      "null",
      "[]",
      "{}",
      '{"folders":[]}',
      '{"folders":{},"extra":true}',
      ...["0", "-1", "1.1", "9007199254740992", '"9"'].map(
        (value) => `{"folders":{"src":${value}}}`,
      ),
      '{"folders":{"":1}}',
      ...[
        null,
        [],
        {},
        { ...limits, maxSrcRootFiles: 0 },
        { ...limits, maxSubfolderFiles: 0 },
        { ...limits, excludeUnitTestSiblings: "true" },
        { ...limits, extra: 1 },
      ].map((value) => JSON.stringify({ folders: {}, limits: value })),
    ]) {
      repo.write(baseline, raw);
      expect(check(repo.root, ["--bless"]).status).toBe(2);
      expect(readFileSync(join(repo.root, baseline), "utf8")).toBe(raw);
    }
    const base = repo.commitAll("invalid base");
    repo.write(baseline, '{"folders":{}}');
    expect(check(repo.root, ["--base-ref", base, "--bless"]).status).toBe(2);
    expect(readFileSync(join(repo.root, baseline), "utf8")).toBe('{"folders":{}}');
  });
});

test("unusable revisions, escaping paths and bad flags are operational errors", () => {
  inRepository((repo) => {
    repo.write("README.md", "");
    const base = repo.commitAll("no baseline");
    expect(check(repo.root, ["--base-ref", "unknown-ref"]).status).toBe(2);
    for (const path of [".", "../outside.json"])
      expect(check(repo.root, ["--base-ref", base, "--baseline", path]).status).toBe(2);
    for (const args of [["--base-ref"], ["--baseline"], ["--baseline", "--bless"], ["--invalid"]]) {
      const result = check(repo.root, args);
      expect(result.status).toBe(2);
      expect(result.stderr).toContain("Usage:");
    }
  });
});
