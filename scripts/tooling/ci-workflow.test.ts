import { expect, test } from "bun:test";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { TemporaryGitRepository } from "../../review/src/test-support/temporary-git-repository.ts";
import { WRITER_JOB_NAMES } from "./prune-main-caches.ts";

type Fields = Record<string, unknown>;

function fields(value: unknown): Fields {
  if (!value || typeof value !== "object" || Array.isArray(value))
    throw new Error("Expected YAML mapping");
  return Object.fromEntries(Object.entries(value));
}

function workflow(name: string): Fields {
  const url = new URL(`../../.github/workflows/${name}.yml`, import.meta.url);
  return fields(Bun.YAML.parse(readFileSync(url, "utf8")));
}

function steps(job: Fields): Fields[] {
  if (!Array.isArray(job.steps)) throw new Error("Missing job steps");
  return job.steps.map(fields);
}

function runScript(step: Fields, env: Record<string, string>, cwd?: string): number {
  if (typeof step.run !== "string") throw new Error("Expected shell step");
  const result = Bun.spawnSync(["bash", "-eo", "pipefail", "-c", step.run], {
    cwd,
    env: { PATH: process.env.PATH, ...env },
  });
  return result.exitCode;
}

const ci = workflow("ci");
const jobs = fields(ci.jobs);
const release = workflow("release");
const signing = fields(fields(release.jobs).release);
const checks = ["rust-checks", "rust-tests", "typescript", "rust-ui"];

test("the planner feeds each job and the always-running gate", () => {
  expect(ci.on).toHaveProperty("pull_request");
  expect(ci.on).toMatchObject({
    merge_group: { types: ["checks_requested"] },
    push: { branches: ["main"] },
  });
  const plan = fields(jobs.plan);
  expect(steps(plan).find((step) => step.id === "select")).toMatchObject({
    run: "bun run scripts/tooling/select-ci-plan.ts",
    env: {
      CI_MERGE_QUEUE_ACTIVE: "${{ vars.CI_MERGE_QUEUE_ACTIVE || 'false' }}",
      CI_EVENT_NAME: "${{ github.event_name }}",
      CI_DIFF_BASE: "${{ github.event.pull_request.base.sha }}",
      CI_DIFF_HEAD: "${{ github.event.pull_request.head.sha }}",
    },
  });
  const gate = fields(jobs["ci-gate"]);
  expect(gate.name).toBe("CI Gate");
  expect(gate.if).toBe("always()");
  expect(gate.needs).toEqual(["plan", ...checks]);
  const outputs = fields(plan.outputs);
  const env = fields(steps(gate)[0]?.env);
  expect(steps(plan).some((step) => String(step.run).includes("bun install"))).toBe(false);
  for (const key of [
    "quarantine_root_exclude",
    "quarantine_root_include",
    "quarantine_ui_exclude",
    "quarantine_ui_include",
  ]) {
    expect(outputs[key]).toBe(`\${{ steps.select.outputs.${key} }}`);
  }
  expect(outputs.mode).toBe("${{ steps.select.outputs.mode }}");
  expect(env.MODE).toBe("${{ needs.plan.outputs.mode }}");
  expect(env.PLAN_RESULT).toBe("${{ needs.plan.result }}");
  for (const name of checks) {
    const key = name.replace("-", "_");
    const flag = `run_${key}`;
    const job = fields(jobs[name]);
    expect(job.needs).toBe("plan");
    expect(job.if).toBe(`needs.plan.outputs.${flag} == 'true'`);
    expect(outputs[flag]).toBe(`\${{ steps.select.outputs.${flag} }}`);
    expect(env[flag.toUpperCase()]).toBe(`\${{ needs.plan.outputs.${flag} }}`);
    expect(env[`${key.toUpperCase()}_RESULT`]).toBe(`\${{ needs.${name}.result }}`);
  }
});

test("the gate rejects incomplete plans, required skips, cancellations and failures", () => {
  const [gate] = steps(fields(jobs["ci-gate"]));
  if (!gate) throw new Error("Missing CI gate");
  for (const [mode, required] of [
    ["docs", []],
    ["ts_only", ["typescript"]],
    ["ui_only", ["typescript", "rust-ui"]],
    ["full", checks],
    ["cache_warm", ["rust-checks", "rust-tests", "rust-ui"]],
  ] satisfies [string, string[]][]) {
    const env: Record<string, string> = {
      GITHUB_EVENT_NAME: mode === "cache_warm" ? "push" : "pull_request",
      MODE: mode,
      PLAN_RESULT: "success",
    };
    for (const name of checks) {
      const key = name.toUpperCase().replace("-", "_");
      env[`RUN_${key}`] = String(required.includes(name));
      env[`${key}_RESULT`] = required.includes(name) ? "success" : "skipped";
    }
    expect(runScript(gate, { ...env, GITHUB_EVENT_NAME: "merge_group" })).toBe(
      mode === "full" ? 0 : 1,
    );
    expect(runScript(gate, { ...env, GITHUB_EVENT_NAME: "pull_request" })).toBe(
      mode === "cache_warm" ? 1 : 0,
    );
    expect(runScript(gate, env)).toBe(0);
    expect(runScript(gate, { ...env, PLAN_RESULT: "failure" })).toBe(1);
    expect(runScript(gate, { ...env, MODE: "unknown" })).toBe(1);
    for (const name of checks) {
      const key = name.toUpperCase().replace("-", "_");
      expect(runScript(gate, { ...env, [`RUN_${key}`]: "" })).toBe(1);
      expect(runScript(gate, { ...env, [`RUN_${key}`]: String(!required.includes(name)) })).toBe(1);
      for (const result of ["success", "skipped", "failure", "cancelled"]) {
        const allowed = result === "success" || (result === "skipped" && !required.includes(name));
        expect(runScript(gate, { ...env, [`${key}_RESULT`]: result })).toBe(allowed ? 0 : 1);
      }
    }
  }
});

test("Rust jobs isolate their pinned caches and only tests use the shared runner variable", () => {
  expect(fields(ci.env)).toMatchObject({
    MBX_RESTORE_HARDLINK: "0",
    MBX_STORE_HARDLINK: "0",
  });
  expect(fields(ci.env)).not.toHaveProperty("CARGO_INCREMENTAL");
  expect(fields(jobs["rust-checks"])["runs-on"]).toMatch(
    /vars\.TUI_RUST_CHECKS_RUNNER\s*\|\| 'ubuntu-latest'/,
  );
  expect(fields(jobs["rust-checks"])["runs-on"]).not.toContain("vars.TUI_RUST_RUNNER");
  expect(fields(jobs["rust-tests"])["runs-on"]).toContain("vars.TUI_RUST_RUNNER");
  expect(fields(jobs["rust-ui"])["runs-on"]).toBe("ubuntu-latest");
  for (const name of ["rust-checks", "rust-tests", "rust-ui"]) {
    const jobSteps = steps(fields(jobs[name]));
    const caches = jobSteps.filter((step) =>
      /mr-boxington-action|rust-cache|actions\/cache/i.test(String(step.uses)),
    );
    expect(caches).toHaveLength(1);
    expect(caches[0]?.uses).toBe(
      "jdx/mr-boxington-action@fa2438baea736deb5fc7c78eb80d1d1625f34bed",
    );
    const settings = fields(caches[0]?.with);
    expect(settings).toMatchObject({
      backend: "github",
      version: "2.6.1",
      toolchain: "1.98.1",
      "cache-key-suffix": name,
      "cache-generation": "v2",
      incremental: "false",
      "compiler-warm": "false",
    });
    expect(settings).not.toHaveProperty("cache-mode");
    expect(String(settings["save-on-pull-request"] ?? false)).toBe("false");
    if (name === "rust-ui") expect(settings["working-directory"]).toBe("ui-rs");
    for (const step of jobSteps)
      expect(String(step.run)).not.toMatch(
        /\bcargo (?:check|clippy|nextest|build|test)\b|target\/e2e-bins/,
      );
  }
});

test("prune-caches runs only on successful main pushes with minimal write permissions", () => {
  const writers = ["rust-checks", "rust-tests", "rust-ui"];
  expect(writers.map((id) => fields(jobs[id]).name)).toEqual([...WRITER_JOB_NAMES]);
  expect(ci.permissions).toEqual({ contents: "read" });
  expect(fields(jobs["ci-gate"]).needs).toEqual(["plan", ...checks]);

  const prune = fields(jobs["prune-caches"]);
  expect(prune.needs).toEqual(["plan", ...writers]);
  expect(prune.if).toBe("github.event_name == 'push' && github.ref == 'refs/heads/main'");
  expect(prune["runs-on"]).toBe("ubuntu-latest");
  expect(prune["timeout-minutes"]).toBe(10);
  expect(prune.permissions).toEqual({ actions: "write", contents: "read" });
  expect(steps(prune)).toEqual([
    { uses: "actions/checkout@v4", with: { "persist-credentials": false } },
    { uses: "oven-sh/setup-bun@v2", with: { "bun-version": "1.4.4", "no-cache": true } },
    {
      name: "Prune superseded main caches and enforce 10 GB budget",
      env: {
        GH_TOKEN: "${{ github.token }}",
        GITHUB_REPOSITORY: "${{ github.repository }}",
        GITHUB_RUN_ID: "${{ github.run_id }}",
        GITHUB_RUN_ATTEMPT: "${{ github.run_attempt }}",
      },
      run: "bun run scripts/tooling/prune-main-caches.ts --apply",
    },
  ]);
});

test("the plugin builds independently of the host features enabled by the UI workspace", () => {
  const ui = steps(fields(jobs["rust-ui"]));
  const format = ui.findIndex(
    (step) => step.run === "cargo fmt --manifest-path ui-rs/Cargo.toml --all -- --check",
  );
  expect(format).toBeGreaterThanOrEqual(0);
  expect(ui[format + 1]).toMatchObject({
    run: "mbx check -p agstui-switchboard-plugin --locked",
    "working-directory": "ui-rs",
  });
  expect(ui[format + 1]).not.toHaveProperty("if");
});

test("UI-only runs retain the root architecture and ignored cycle checks", () => {
  const ui = steps(fields(jobs["rust-ui"]));
  const policy = ui.find((step) => step.if === "needs.plan.outputs.mode == 'ui_only'");
  expect(policy?.["working-directory"] ?? ".").toBe(".");
  expect(policy?.run).toContain("mbx nextest run -p workspace-architecture-check --locked");
  expect(policy?.run).toContain(
    "mbx nextest run -p workspace-architecture-check --run-ignored only --locked",
  );
  expect(
    ui.some(
      (step) =>
        step.uses === "taiki-e/install-action@v2" &&
        String(fields(step.with).tool).includes("cargo-modules@0.28.0"),
    ),
  ).toBe(true);
});

test("release is manual, production-only and has no shared cache", () => {
  expect(Object.keys(fields(release.on))).toEqual(["workflow_dispatch"]);
  expect(release.on).toMatchObject({
    workflow_dispatch: { inputs: { tag: { type: "string", required: false } } },
  });
  expect(signing.environment).toBe("production");
  expect(JSON.stringify(release)).not.toMatch(/mr-boxington-action|rust-cache|actions\/cache/i);
  expect(steps(signing).find((step) => step.uses === "oven-sh/setup-bun@v2")?.with).toMatchObject({
    "no-cache": true,
  });
});

test("main dispatch passes the validated tag to both release manifest commands", () => {
  const step = steps(signing).find(
    (item) => item.name === "Bind notices and verify the extracted release",
  );
  if (!step) throw new Error("Missing release notices step");
  const root = mkdtempSync(join(tmpdir(), "release-notices-"));
  try {
    mkdirSync(join(root, "bundle"));
    writeFileSync(join(root, "bundle", "example"), "fixture\n");
    // Record what each Bun process receives while the workflow packs and extracts the fixture.
    writeFileSync(
      join(root, "bun"),
      '#!/bin/sh\nset -eu\ntest "$1" = run\nprintf "%s %s\\n" "$2" "$GITHUB_REF_NAME" >> "$RUNNER_TEMP/calls"\n',
      { mode: 0o755 },
    );
    const result = runScript(
      step,
      {
        PATH: `${root}:${process.env.PATH}`,
        RUNNER_TEMP: root,
        GITHUB_REF_NAME: "main",
        RELEASE_TAG: "v1.2.3",
      },
      root,
    );
    expect(result).toBe(0);
    expect(readFileSync(join(root, "calls"), "utf8").trimEnd().split("\n")).toEqual([
      "scripts/tooling/generate-release-notices.ts v1.2.3",
      "scripts/tooling/verify-release-licenses.ts v1.2.3",
    ]);
    expect(step.env).toMatchObject({ RELEASE_TAG: "${{ steps.version.outputs.tag }}" });
    expect(step.env).not.toHaveProperty("GITHUB_REF_NAME");
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test("release accepts only direct version tags or explicit versions from main", () => {
  const [guard, checkout, verify] = steps(signing);
  if (!guard || !verify) throw new Error("Missing release guards");
  const direct = {
    GITHUB_REF_TYPE: "tag",
    GITHUB_REF: "refs/tags/v0.1.0",
    GITHUB_REF_NAME: "v0.1.0",
    INPUT_TAG: "",
    GITHUB_OUTPUT: "/dev/null",
  };
  const main = {
    ...direct,
    GITHUB_REF_TYPE: "branch",
    GITHUB_REF: "refs/heads/main",
    GITHUB_REF_NAME: "main",
  };
  expect(guard.env).toMatchObject({ INPUT_TAG: "${{ inputs.tag }}" });
  expect(runScript(guard, direct)).toBe(0);
  expect(runScript(guard, { ...main, INPUT_TAG: "v1.0.0" })).toBe(0);
  expect(runScript(guard, main)).toBe(1);
  expect(runScript(guard, { ...direct, INPUT_TAG: "v1.0.0" })).toBe(1);
  for (const tag of ["v0.0.9", "v01.0.0", "v1.2", "v1.2.3-rc", "v1.2.3\nother"]) {
    expect(runScript(guard, { ...direct, GITHUB_REF_NAME: tag })).toBe(1);
    expect(runScript(guard, { ...main, INPUT_TAG: tag })).toBe(1);
  }
  expect(checkout?.with).toMatchObject({
    ref: "refs/tags/${{ steps.version.outputs.tag }}",
    "fetch-depth": 0,
    "persist-credentials": false,
  });
  expect(guard.id).toBe("version");
  expect(verify.env).toMatchObject({
    RELEASE_TAG: "${{ steps.version.outputs.tag }}",
    HAS_CERTIFICATE: "${{ secrets.APPLE_CERTIFICATE_BASE64 != '' }}",
  });
});

interface ReleaseDispatch {
  readonly tag: string;
  readonly ref: "main" | "tag";
  readonly sha: string;
  readonly hasCertificate?: boolean;
}

function verifyRelease(repo: TemporaryGitRepository, dispatch: ReleaseDispatch): number {
  const [validate, , verify] = steps(signing);
  if (!validate || typeof verify?.run !== "string") throw new Error("Missing release guards");
  const output = join(repo.root, ".git", "dispatch-output");
  repo.write(".git/dispatch-output", "");
  const fromMain = dispatch.ref === "main";
  const env = {
    INPUT_TAG: fromMain ? dispatch.tag : "",
    GITHUB_REF: fromMain ? "refs/heads/main" : `refs/tags/${dispatch.tag}`,
    GITHUB_REF_TYPE: fromMain ? "branch" : "tag",
    GITHUB_REF_NAME: fromMain ? "main" : dispatch.tag,
    GITHUB_SHA: dispatch.sha,
    GITHUB_OUTPUT: output,
  };
  expect(runScript(validate, env, repo.root)).toBe(0);
  const selected = readFileSync(output, "utf8");
  expect(selected).toBe(`tag=${dispatch.tag}\n`);
  // The Bun job also runs on Linux. Model the release runner's CPU, keeping Git real.
  const armRunner = 'uname() { test "$1" = -m && echo arm64; }';
  return runScript(
    { run: `${armRunner}\n${verify.run}` },
    {
      ...env,
      RELEASE_TAG: selected.slice("tag=".length).trimEnd(),
      HAS_CERTIFICATE: String(dispatch.hasCertificate ?? true),
    },
    repo.root,
  );
}

test("main accepts either tag type only at the tagged commit in its history", () => {
  const repo = new TemporaryGitRepository();
  try {
    repo.write("version", "1");
    const tagged = repo.commitAll("release");
    repo.git("tag", "--no-sign", "v1.0.0");
    repo.git("tag", "--no-sign", "-a", "v1.0.1", "-m", "annotated release");
    repo.write("version", "2");
    const main = repo.commitAll("advance main");
    repo.git("update-ref", "refs/remotes/origin/main", main);
    const dispatch = { ref: "main", tag: "v1.0.0", sha: main } as const;
    // HEAD is on main but does not match the selected tag.
    expect(verifyRelease(repo, dispatch)).toBe(1);
    repo.git("switch", "--quiet", "--detach", tagged);
    expect(verifyRelease(repo, dispatch)).toBe(0);
    expect(verifyRelease(repo, { ...dispatch, tag: "v1.0.1" })).toBe(0);
    expect(verifyRelease(repo, { ...dispatch, hasCertificate: false })).toBe(1);
    repo.write("version", "alternate");
    repo.commitAll("release outside main");
    repo.git("tag", "--no-sign", "v2.0.0");
    expect(verifyRelease(repo, { ...dispatch, tag: "v2.0.0" })).toBe(1);
  } finally {
    repo.remove();
  }
});

test("direct dispatch rejects a moved tag even when the checkout matches its new target", () => {
  const repo = new TemporaryGitRepository();
  try {
    repo.write("version", "1");
    const original = repo.commitAll("original release");
    repo.git("tag", "--no-sign", "v1.0.0");
    const dispatch = { ref: "tag", tag: "v1.0.0", sha: original } as const;
    expect(verifyRelease(repo, dispatch)).toBe(0);
    repo.write("version", "2");
    const moved = repo.commitAll("different source");
    repo.git("update-ref", "refs/tags/v1.0.0", moved, original);
    expect(verifyRelease(repo, dispatch)).toBe(1);
  } finally {
    repo.remove();
  }
});

test("direct annotated dispatch accepts the commit SHA and the tag object SHA", () => {
  const repo = new TemporaryGitRepository();
  try {
    repo.write("version", "1");
    const commit = repo.commitAll("release");
    repo.git("tag", "--no-sign", "-a", "v1.0.0", "-m", "annotated release");
    const tagObject = repo.git("rev-parse", "refs/tags/v1.0.0^{tag}");
    expect(tagObject).not.toBe(commit);
    const dispatch = { ref: "tag", tag: "v1.0.0" } as const;
    expect(verifyRelease(repo, { ...dispatch, sha: commit })).toBe(0);
    expect(verifyRelease(repo, { ...dispatch, sha: tagObject })).toBe(0);
  } finally {
    repo.remove();
  }
});

test("warm builds compile test variants without running suites or policy checks", () => {
  const warm = "needs.plan.outputs.mode == 'cache_warm'";
  const normal = "needs.plan.outputs.mode != 'cache_warm'";
  const root = steps(fields(jobs["rust-tests"]));
  const ui = steps(fields(jobs["rust-ui"]));
  expect(steps(fields(jobs["rust-checks"])).find((step) => step.if === warm)?.run).toBe(
    "mbx nextest run -p workspace-architecture-check --locked --no-run",
  );
  const builds = root.find((step) => step.if === warm);
  expect(builds?.run).toContain(
    "mbx nextest run -p agentstudio-gateway --no-default-features --locked --no-run",
  );
  for (const target of [
    "--workspace --locked",
    "-p agentstudio-link-quiche --features test-support --locked",
    "-p agentstudio-daemon --features staged-bearer-file --locked",
    "-p agentstudio-gateway --features staged-bearer-file --locked",
    '-p "$crate" --features fixture-broker --locked',
    "--release --locked -p agentstudio-router-broker",
  ])
    expect(builds?.run).toContain(`mbx nextest run --no-run ${target}`);
  expect(builds?.run).toContain(
    "for crate in agentstudio-router-broker agentstudio-gateway agentstudio-daemon",
  );
  expect(
    root.filter((step) => step.if === normal && String(step.run).includes("mbx nextest run")),
  ).toHaveLength(6);
  expect(ui.find((step) => step.if === warm)).toMatchObject({
    run: "mbx nextest run --workspace --locked --no-run",
    "working-directory": "ui-rs",
  });
  const policies = [...steps(fields(jobs["rust-checks"])), ...ui];
  for (const name of ["Module-cycle ratchet", "Dependency policy", "UI dependency policy"]) {
    expect(policies.find((step) => step.name === name)?.if).toBe(normal);
  }
  expect(policies.find((step) => String(step.run).includes("verify-release-licenses.ts"))?.if).toBe(
    normal,
  );
  const ts = steps(fields(jobs.typescript));
  expect(
    ts[ts.findIndex((step) => step.name === "Install root verification dependencies") + 1]?.run,
  ).toBe("bun run scripts/tooling/validate-flake-quarantine.ts");
});

test("workspace suites exclude quarantine and watch separately", () => {
  for (const [job, key, suffix] of [
    ["rust-tests", "root", ""],
    ["rust-ui", "ui", " --no-fail-fast"],
  ] as const) {
    const suite = steps(fields(jobs[job]));
    const main = suite.find((step) => step.env && fields(step.env).QUARANTINE_EXCLUDE);
    const watch = suite.find((step) => step.env && fields(step.env).QUARANTINE_INCLUDE);
    const command = `mbx nextest run --workspace --locked${suffix}`;
    expect(main?.if).toBe("needs.plan.outputs.mode != 'cache_warm'");
    expect(fields(main?.env).QUARANTINE_EXCLUDE).toBe(
      `\${{ needs.plan.outputs.quarantine_${key}_exclude }}`,
    );
    expect(main?.run).toContain(`${command} -E "$QUARANTINE_EXCLUDE"`);
    expect(main?.run).toContain(`${command}\n`);
    expect(watch?.if).toBe(
      `needs.plan.outputs.mode != 'cache_warm' && needs.plan.outputs.quarantine_${key}_include != ''`,
    );
    expect(fields(watch?.env).QUARANTINE_INCLUDE).toBe(
      `\${{ needs.plan.outputs.quarantine_${key}_include }}`,
    );
    expect(watch?.run).toContain(`${command} -E "$QUARANTINE_INCLUDE" || echo "::warning::`);
    expect(watch?.run).toContain(
      `::warning::Quarantined ${key === "ui" ? "UI" : "root"} test(s) failed or matched no tests`,
    );
    expect(watch).not.toHaveProperty("continue-on-error");
    if (key === "ui")
      for (const step of [main, watch]) expect(step?.["working-directory"]).toBe("ui-rs");
  }
});
