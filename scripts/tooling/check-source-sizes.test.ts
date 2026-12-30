import { expect, test } from "bun:test";
import { renameSync, unlinkSync } from "node:fs";
import { join } from "node:path";
import { TemporaryGitRepository } from "../../review/src/test-support/temporary-git-repository.ts";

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

function check(cwd: string, ...args: string[]): CheckResult {
  const script = join(import.meta.dir, "check-source-sizes.ts");
  const result = Bun.spawnSync([process.execPath, "run", script, ...args], {
    cwd,
    env: { PATH: process.env.PATH },
  });
  return {
    status: result.exitCode,
    stdout: result.stdout.toString().trimEnd(),
    stderr: result.stderr.toString(),
  };
}

test("counts direct children only, passing both limits without file length warnings", () => {
  inRepository((repo) => {
    repo.write("README.md", "");
    const base = repo.commitAll("empty source tree");
    addFiles(repo, "src", 7);
    repo.write("src/lib.rs", "\n".repeat(1200));
    addFiles(repo, "src/deep", 16);
    addFiles(repo, "tests/src", 16);
    expect(check(join(repo.root, "src/deep"), base)).toEqual({
      status: 0,
      stdout: "Source sizes are fine (3 checked).",
      stderr: "",
    });
  });
});

test("reports every growing over-limit folder in ASCII order including new Rust and TS files", () => {
  inRepository((repo) => {
    addFiles(repo, "a/src", 8);
    addFiles(repo, "a/src/nested", 16);
    const base = repo.commitAll("at limits");
    repo.write("a/src/new file.tsx", "");
    repo.write("a/src/nested/new:file.ts", "");
    addFiles(repo, "Z/src", 9);
    const result = check(repo.root, base);
    expect(result.status).toBe(1);
    expect(result.stdout).toBe("");
    expect(result.stderr.trimEnd().split("\n")).toEqual([
      "error: Z/src has 9 files, before 0, limit 8. Move code to its own folder or crate.",
      "error: a/src has 9 files, before 8, limit 8. Move code to its own folder or crate.",
      "error: a/src/nested has 17 files, before 16, limit 16. Move code to its own folder or crate.",
    ]);
  });
});

test("existing excess is quiet through equality and shrinkage but cannot grow", () => {
  inRepository((repo) => {
    addFiles(repo, "pkg/src", 10);
    const base = repo.commitAll("over limit");
    const unchanged = check(repo.root, base);
    expect(unchanged.status).toBe(0);
    expect(unchanged.stderr).toBe("");
    unlinkSync(join(repo.root, "pkg/src/widget_1.rs"));
    expect(check(repo.root, base)).toEqual(unchanged);
    repo.write("pkg/src/added.rs", "");
    repo.write("pkg/src/another.rs", "");
    const grown = check(repo.root, base);
    expect(grown.status).toBe(1);
    expect(grown.stderr).toContain("pkg/src has 11 files, before 10, limit 8.");
  });
});

test("empty tracked files matching ignore rules count but ignored untracked files do not", () => {
  inRepository((repo) => {
    addFiles(repo, "src", 8);
    repo.write(".gitignore", "widget_*.rs\n");
    repo.git("add", "-f", "src");
    const base = repo.commitAll("tracked despite ignore rule");
    repo.write("src/widget_9.rs", "");
    repo.write("src/visible.rs", "");
    const result = check(repo.root, base);
    expect(result.status).toBe(1);
    expect(result.stderr).toContain("src has 9 files, before 8, limit 8.");
  });
});

test("an unstaged move stops counting at its source and counts at its destination", () => {
  inRepository((repo) => {
    addFiles(repo, "src", 8);
    addFiles(repo, "src/sub", 16);
    const base = repo.commitAll("full folders");
    renameSync(join(repo.root, "src/widget_1.rs"), join(repo.root, "src/sub/moved.rs"));
    repo.write("src/replacement.ts", "");
    const result = check(repo.root, base);
    expect(result.status).toBe(1);
    expect(result.stderr).toBe(
      "error: src/sub has 17 files, before 16, limit 16. Move code to its own folder or crate.\n",
    );
  });
});

test("unit siblings are excluded only outside tests, including when tests contains src", () => {
  inRepository((repo) => {
    addFiles(repo, "src", 8);
    addFiles(repo, "tests", 12);
    addFiles(repo, "pkg/tests/src", 12);
    const base = repo.commitAll("ordinary modules");
    for (const dir of ["src", "tests", "pkg/tests/src"]) {
      for (const file of ["a_test.rs", "a.test.ts", "a.test.tsx", "a.spec.ts", "a.spec.tsx"])
        repo.write(`${dir}/${file}`, "");
    }
    const result = check(repo.root, base);
    expect(result.status).toBe(1);
    expect(result.stderr).toContain("error: tests has 17 files, before 12, limit 16.");
    expect(result.stderr).toContain("error: pkg/tests/src has 17 files, before 12, limit 16.");
    expect(result.stderr).not.toContain("error: src has");
  });
});

test("skips generated and excluded trees, non-source extensions and unrelated directories", () => {
  inRepository((repo) => {
    repo.write("README.md", "");
    const base = repo.commitAll("empty");
    for (const dir of ["docs", "tmp", ".agents", ".claude", "review"])
      repo.write(`${dir}/src/file.ts`, "");
    for (const dir of [
      "generated",
      "__generated__",
      "vendor",
      "vendors",
      "target",
      "node_modules",
      "dist",
      "build",
      "test-fixtures",
    ])
      repo.write(`pkg/tests/${dir}/file.rs`, "");
    repo.write("nonsrc/file.rs", "");
    repo.write("src/file.js", "");
    repo.write("pkg/docs/src/generated_name.ts", "");
    expect(check(repo.root, base)).toEqual({
      status: 0,
      stdout: "Source sizes are fine (1 checked).",
      stderr: "",
    });
  });
});

test("default comparison uses the merge base while an explicit revision selects its own tree", () => {
  inRepository((repo) => {
    addFiles(repo, "src", 8);
    repo.commitAll("shared ancestor");
    repo.git("switch", "-q", "-c", "upstream");
    addFiles(repo, "src", 10);
    const upstream = repo.commitAll("upstream grew");
    repo.git("update-ref", "refs/remotes/origin/main", upstream);
    repo.git("switch", "-q", "main");
    repo.write("src/branch.ts", "");
    repo.commitAll("branch grew independently");
    const result = check(repo.root);
    expect(result.status).toBe(1);
    expect(result.stderr).toContain("src has 9 files, before 8, limit 8.");
    expect(check(repo.root, upstream).status).toBe(0);
  });
});

test("missing bases, invalid revisions and unsupported arguments fail closed", () => {
  inRepository((repo) => {
    repo.write("README.md", "");
    repo.commitAll("no remote");
    for (const args of [[], ["missing"], ["HEAD^{tree}"]]) {
      const result = check(repo.root, ...args);
      expect(result.status).toBe(2);
      expect(result.stderr).not.toBe("");
    }
    for (const args of [["--help"], ["HEAD", "HEAD"]]) {
      const result = check(repo.root, ...args);
      expect(result.status).toBe(2);
      expect(result.stderr).toContain("Usage:");
    }
  });
});

test("outside a Git worktree the CLI reports an operational failure", () => {
  const result = check("/", "HEAD");
  expect(result.status).toBe(2);
  expect(result.stdout).toBe("");
  expect(result.stderr).not.toBe("");
});
