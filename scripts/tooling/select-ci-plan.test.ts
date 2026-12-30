import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { TemporaryGitRepository } from "../../review/src/test-support/temporary-git-repository.ts";
import { buildCiPlanOutputs, parseGitChanges, selectCiMode } from "./select-ci-plan.ts";

function modeFor(...paths: string[]): string {
  return selectCiMode(
    "pull_request",
    paths.map((path) => ({ path, symlink: false })),
  );
}

const doc = "docs/guide.md";
const skill = ".agents/skills/review-tool/SKILL.md";
const ui = "ui-rs/crates/client/src/session_view.rs";
const core = "crates/client/src/session_view.rs";

test("every combination of docs, guidance and UI selects the expected mode in either order", () => {
  for (const [paths, expected] of [
    [[], "full"],
    [[doc], "docs"],
    [[skill], "ts_only"],
    [[ui], "ui_only"],
    [[doc, skill], "ts_only"],
    [[doc, ui], "ui_only"],
    [[skill, ui], "ui_only"],
    [[doc, skill, ui], "ui_only"],
  ] as const) {
    expect(modeFor(...paths)).toBe(expected);
    expect(modeFor(...paths.toReversed())).toBe(expected);
    expect(modeFor(...paths, core)).toBe("full");
    expect(modeFor(core, ...paths)).toBe("full");
  }
});

test("only pull requests can reduce CI by path", () => {
  for (const event of ["push", "workflow_dispatch", "", "pull_request_target"]) {
    expect(selectCiMode(event, [{ path: doc, symlink: false }])).toBe("full");
  }
});

test("only an opted-in push warms caches", () => {
  const paths = [{ path: doc, symlink: false }];
  for (const mergeQueueActive of [true, false]) {
    const options = { mergeQueueActive };
    expect(selectCiMode("push", paths, options)).toBe(mergeQueueActive ? "cache_warm" : "full");
    expect(selectCiMode("merge_group", paths, options)).toBe("full");
    expect(selectCiMode("pull_request", paths, options)).toBe("docs");
    expect(selectCiMode("pull_request", [], options)).toBe("full");
  }
});

test("root markdown and documentation assets qualify, including non-ASCII paths", () => {
  expect(modeFor("README.MD", "docs/café/guide.txt", "docs/page.html")).toBe("docs");
  for (const extension of ["svg", "png", "jpeg", "jpg", "webp"]) {
    expect(modeFor(`docs/assets/image.${extension}`)).toBe("docs");
  }
  expect(modeFor(".claude/skills/example/notes.txt")).toBe("ts_only");
});

for (const policy of ["REVIEW.md", "AGENTS.md", "VERIFICATION.md", "AUTOMATIONS.md"]) {
  test(`${policy} runs review checks alone and alongside ordinary docs`, () => {
    expect([modeFor(policy), modeFor(doc, policy), modeFor(policy, doc)]).toEqual([
      "ts_only",
      "ts_only",
      "ts_only",
    ]);
    expect(modeFor(ui, policy)).toBe("ui_only");
    expect(modeFor(policy, "CLA.md")).toBe("full");
    expect(modeFor(`docs/${policy}`)).toBe("docs");
  });
}

test("legal, tooling, shared and unknown paths force full CI even in a mixed change", () => {
  for (const path of [
    ".github/CODEOWNERS",
    "scripts/tooling/flake-quarantine.json",
    "LICENSE",
    "CLA.md",
    "CONTRIBUTING.md",
    "THIRD_PARTY_NOTICES.md",
    ".github/workflows/ci.yml",
    ".config/nextest.toml",
    "Cargo.toml",
    "Cargo.lock",
    "rust-toolchain.toml",
    "rust-toolchain.md",
    "deny.toml",
    "clippy.toml",
    ".oxlintrc.json",
    "rustfmt.toml",
    "vendors/opencode",
    ".gitmodules",
    "review/src/tool.test.ts",
    "review/README.md",
    "package.json",
    "bun.lock",
    "tsconfig.base.json",
    "scripts/tooling/select-ci-plan.ts",
    "scripts/tooling/select-ci-plan.test.ts",
    "scripts/tooling/verify-release-licenses.ts",
    "other/guide.md",
    "docs/../guide.md",
    "docs/.agents/guide.md",
    "docs/page.md.sh",
    ".claude/skills/regular-file",
    ".agents/skills/example/tool.ts",
    "unknown",
    "",
  ]) {
    expect(modeFor(path)).toBe("full");
    expect(modeFor(doc, path, ui)).toBe("full");
  }
  for (const extension of ["rs", "ts", "tsx", "js", "json", "yaml", "yml", "toml", "sh"]) {
    expect(modeFor(`docs/sample.${extension}`)).toBe("full");
  }
});

test("Git records preserve both sides of a move, newlines and actual symlink modes", () => {
  const removed = ":100644 000000 abc1234 0000000 D\0";
  const added = ":000000 100644 0000000 abc1234 A\0";
  const link = ":000000 120000 0000000 abc1234 A\0";
  const moved = parseGitChanges(`${removed}${core}\0${added}docs/café\nnotes.md\0`);
  expect(moved.map(({ path }) => path)).toEqual([core, "docs/café\nnotes.md"]);
  expect(selectCiMode("pull_request", moved)).toBe("full");
  for (const [name, expected] of [
    ["review-tool", "ts_only"],
    ["tool.ts", "full"],
  ] as const) {
    expect(selectCiMode("pull_request", parseGitChanges(`${link}.claude/skills/${name}\0`))).toBe(
      expected,
    );
  }
  expect(parseGitChanges(`${added}${doc}\0truncated`)).toEqual([]);
});

function planOutputs(repo: TemporaryGitRepository, base: string, head: string): string[] {
  const output = join(repo.root, `outputs-${head}`);
  const run = Bun.spawnSync(
    [process.execPath, "run", join(import.meta.dirname, "select-ci-plan.ts")],
    {
      cwd: repo.root,
      env: {
        PATH: process.env.PATH,
        CI_EVENT_NAME: "pull_request",
        CI_DIFF_BASE: base,
        CI_DIFF_HEAD: head,
        GITHUB_OUTPUT: output,
      },
    },
  );
  expect(run.exitCode).toBe(0);
  return readFileSync(output, "utf8").trim().split("\n");
}

test("moving a crate file into docs requires every job, editing the doc alone skips them", () => {
  const repo = new TemporaryGitRepository();
  try {
    repo.write(core, "unchanged contents\n");
    repo.write(doc, "# Guide\n");
    repo.write("scripts/tooling/flake-quarantine.json", '{"version":1,"entries":[]}');
    const base = repo.commitAll("base");
    repo.git("mv", core, "docs/renamed.md");
    const head = repo.commitAll("move into docs");
    expect(repo.git("diff", "-M", "--name-status", base, head)).toBe(
      `R100\t${core}\tdocs/renamed.md`,
    );
    repo.write("docs/renamed.md", "# New guide\n");
    const edited = repo.commitAll("edit docs");
    expect(planOutputs(repo, base, head)).toEqual([
      "mode=full",
      "run_rust_checks=true",
      "run_rust_tests=true",
      "run_typescript=true",
      "run_rust_ui=true",
      "quarantine_root_exclude=",
      "quarantine_root_include=",
      "quarantine_ui_exclude=",
      "quarantine_ui_include=",
    ]);
    expect(planOutputs(repo, head, edited)).toEqual([
      "mode=docs",
      "run_rust_checks=false",
      "run_rust_tests=false",
      "run_typescript=false",
      "run_rust_ui=false",
      "quarantine_root_exclude=",
      "quarantine_root_include=",
      "quarantine_ui_exclude=",
      "quarantine_ui_include=",
    ]);
  } finally {
    repo.remove();
  }
});

test("the push CLI rejects malformed quarantine before writing and accepts an empty policy", () => {
  const repo = new TemporaryGitRepository();
  try {
    const file = "scripts/tooling/flake-quarantine.json";
    const output = join(repo.root, "plan");
    const script = join(import.meta.dirname, "select-ci-plan.ts");
    const run = () =>
      Bun.spawnSync([process.execPath, script], {
        cwd: repo.root,
        env: { CI_EVENT_NAME: "push", CI_MERGE_QUEUE_ACTIVE: "true", GITHUB_OUTPUT: output },
      });
    repo.write("plan", "");
    repo.write(file, '{"version":1,"entries":[{}]}');
    expect(run().exitCode).toBe(1);
    expect(readFileSync(output, "utf8")).toBe("");
    repo.write(file, '{"version":1,"entries":[]}');
    expect(run().exitCode).toBe(0);
    expect(readFileSync(output, "utf8").trimEnd().split("\n")).toEqual([
      "mode=cache_warm",
      "run_rust_checks=true",
      "run_rust_tests=true",
      "run_typescript=false",
      "run_rust_ui=true",
      "quarantine_root_exclude=",
      "quarantine_root_include=",
      "quarantine_ui_exclude=",
      "quarantine_ui_include=",
    ]);
  } finally {
    repo.remove();
  }
});

test("warm plan emits only the active workspace's filters at the injected time", () => {
  const fixture = {
    id: "ui-01",
    workspace: "ui-rs",
    crate: "agstui-native-ui",
    test: "view::draw",
    reason: "Intermittent draw failure",
    cause: "cause unknown, being looked at",
    approvedByLead: "CI Lead",
    issueUrl: "https://linear.app/tui/issue/CI-1",
    addedAt: "2026-01-01T00:00:00Z",
    expiresAt: "2026-01-02T00:00:00Z",
  };
  const policy = { version: 1, entries: [fixture] };
  const start = Date.parse(fixture.addedAt);
  const protectedPolicy = { version: 1, entries: [{ ...fixture, test: "dialog::approval" }] };
  expect(() => buildCiPlanOutputs("full", protectedPolicy, start)).toThrow(/protected test/);
  expect(() => buildCiPlanOutputs("cache_warm", policy, start - 1)).toThrow(
    /addedAt is in the future/,
  );
  expect(buildCiPlanOutputs("cache_warm", policy, start)).toEqual([
    "mode=cache_warm",
    "run_rust_checks=true",
    "run_rust_tests=true",
    "run_typescript=false",
    "run_rust_ui=true",
    "quarantine_root_exclude=",
    "quarantine_root_include=",
    "quarantine_ui_exclude=not ((package(=agstui-native-ui) & test(=view::draw)))",
    "quarantine_ui_include=(package(=agstui-native-ui) & test(=view::draw))",
  ]);
});
