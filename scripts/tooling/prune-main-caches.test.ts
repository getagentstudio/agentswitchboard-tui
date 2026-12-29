import { expect, test } from "bun:test";
import { mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  type CacheInventoryEntry,
  checkCacheBudget,
  classifyMainCacheKey,
  normalizeUtcTimestamp,
  planMainCachePruning,
  selectWriterStartedAt,
  WRITER_JOB_NAMES,
} from "./prune-main-caches.ts";

const main = "refs/heads/main";
const pull = "refs/pull/81/merge";
const before = "2026-12-29T11:59:59Z";
const started = "2026-12-29T12:00:00.5Z";
const saved = "2026-12-29T12:00:01Z";
const sha = "f".repeat(40);
const pages = "mbx-compiler-pages-v1-linux-x64-rust-0123456789ab-0123456789abcdef";

function target(job: string, generation: number, fingerprint = "deps-0123456789abcdef"): string {
  return `linux-x64-mbx-v${generation}-target-rust-0123456789ab-${fingerprint}-${job}`;
}

function legacy(job: string, version = 0): string {
  return `v${version}-rust-ci-${job}-Linux-x64-01234567-89abcdef`;
}

function cache(id: number, key: string, createdAt = before): CacheInventoryEntry {
  return { id, key, ref: main, createdAt, sizeInBytes: id * 100 };
}

const oldUi = target("rust-ui", 1);
const newUi = target("rust-ui", 2);
const oldChecks = target("rust-checks", 1);
const newChecks = target("rust-checks", 2);
const leftover = cache(8, `${oldUi}-incremental-${sha}`);
const oldLegacy = cache(4, legacy("rust-ui"));

test("migration deletes ten superseded main caches and preserves all eleven survivors", () => {
  const inventory = [
    cache(1, oldChecks),
    cache(2, oldChecks + "-source-times"),
    cache(3, oldUi),
    cache(4, oldUi + "-source-times"),
    cache(5, `${oldChecks}-incremental-${sha}`),
    cache(6, `${oldChecks}-incremental-${"a".repeat(40)}`),
    cache(7, `${oldUi}-incremental-${"b".repeat(40)}`),
    leftover,
    cache(9, legacy("rust-ui")),
    cache(10, legacy("rust-ui").replace("89abcdef", "12345678")),
    cache(11, "bun-1.4.4"),
    ...[12, 13, 14, 15, 16, 17].map((id) => ({
      ...cache(id, legacy("rust-ui").replace("89abcdef", String(id).padStart(8, "0"))),
      ref: pull,
    })),
    cache(18, newChecks, saved),
    cache(19, newChecks + "-source-times", saved),
    cache(20, newUi, saved),
    cache(21, newUi + "-source-times", saved),
  ];

  const plan = planMainCachePruning(inventory.toReversed(), started);
  const deleted = plan.flatMap((family) => family.delete.map(({ id }) => id));
  expect(plan.map(({ family }) => family)).toEqual([
    "bun-",
    "mbx-rust-checks-source-times",
    "mbx-rust-checks-target",
    "mbx-rust-ui-source-times",
    "mbx-rust-ui-target",
  ]);
  expect(deleted).toEqual([2, 1, 5, 6, 4, 3, 7, 8, 9, 10]);
  expect(inventory.filter(({ id }) => !deleted.includes(id)).map(({ id }) => id)).toEqual([
    11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21,
  ]);
});

test("a cache hit finishes interrupted retirement and keeps every copy of the active key", () => {
  const inventory = [leftover, cache(1, newUi), oldLegacy, cache(2, newUi)];
  expect(planMainCachePruning(inventory, started)).toEqual([
    {
      family: "mbx-rust-ui-target",
      keepKey: newUi,
      reason: "Active replacement already present",
      delete: [
        { id: 4, key: oldLegacy.key, sizeInBytes: 400 },
        { id: 8, key: leftover.key, sizeInBytes: 800 },
      ],
    },
  ]);
});

test("retired entries need an active replacement in the same family and ref", () => {
  const inventory = [
    oldLegacy,
    { ...leftover, createdAt: saved },
    { ...cache(2, newUi, saved), ref: pull },
    { ...cache(3, newUi, saved), ref: "refs/heads/topic" },
  ];
  expect(planMainCachePruning(inventory, started)).toEqual([
    {
      family: "mbx-rust-ui-target",
      keepKey: null,
      reason: "No active replacement available",
      delete: [],
    },
  ]);
});

test("a hit with two active targets keeps both and prunes only retired entries", () => {
  const active = [cache(1, oldUi), cache(2, newUi)];
  expect(planMainCachePruning([...active, leftover, oldLegacy], started)).toEqual([
    {
      family: "mbx-rust-ui-target",
      keepKey: null,
      reason: "Retired entries pruned while multiple active keys exist",
      delete: [
        { id: 4, key: oldLegacy.key, sizeInBytes: 400 },
        { id: 8, key: leftover.key, sizeInBytes: 800 },
      ],
    },
  ]);
  expect(planMainCachePruning(active, started)).toEqual([
    { family: "mbx-rust-ui-target", keepKey: null, reason: "No key saved in this run", delete: [] },
  ]);
});

test("a newly saved retired incremental cannot displace an older active target", () => {
  const inventory = [cache(1, oldUi, before), { ...leftover, createdAt: saved }];
  expect(planMainCachePruning(inventory, started)).toEqual([
    {
      family: "mbx-rust-ui-target",
      keepKey: oldUi,
      reason: "Active replacement already present",
      delete: [{ id: 8, key: leftover.key, sizeInBytes: 800 }],
    },
  ]);
});

test("v3 rolls over each target and source-times family independently", () => {
  for (const job of ["rust-checks", "rust-tests", "rust-ui"]) {
    const previous = target(job, 2);
    const next = target(job, 3, sha);
    for (const suffix of ["", "-source-times"]) {
      const inventory = [cache(1, previous + suffix), cache(2, next + suffix, saved)];
      const [plan] = planMainCachePruning(inventory, started);
      expect(plan?.family).toBe(`mbx-${job}${suffix || "-target"}`);
      expect(plan?.keepKey).toBe(next + suffix);
      expect(plan?.delete).toEqual([{ id: 1, key: previous + suffix, sizeInBytes: 100 }]);
    }
  }
});

test("a Bun rollover keeps both records of one saved key and ignores unmanaged keys", () => {
  const inventory = [
    cache(1, "bun-1.4.3"),
    cache(2, "bun-1.4.4", saved),
    cache(3, "bun-1.4.4", saved),
    cache(4, "bun-", saved),
    cache(5, "unmanaged", saved),
    { ...cache(6, "mbx-unknown"), ref: pull },
  ];
  const plan = planMainCachePruning(inventory, started);
  expect(plan).toHaveLength(1);
  expect(plan[0]?.keepKey).toBe("bun-1.4.4");
  expect(plan[0]?.delete).toEqual([{ id: 1, key: "bun-1.4.3", sizeInBytes: 100 }]);
});

test("compiler pages retire only when a main target exists", () => {
  const inventory = [
    cache(1, pages),
    cache(2, oldUi + "-source-times"),
    cache(3, oldUi + "-incremental"),
    { ...cache(4, newUi), ref: pull },
  ];
  expect(planMainCachePruning(inventory, started)[0]).toEqual({
    family: "mbx-compiler-pages",
    keepKey: null,
    reason: "No active mbx target available",
    delete: [],
  });
  expect(planMainCachePruning([...inventory, cache(5, newChecks)], started)[0]).toEqual({
    family: "mbx-compiler-pages",
    keepKey: null,
    reason: "Retired compiler-warm page map",
    delete: [{ id: 1, key: pages, sizeInBytes: 100 }],
  });
});

test("both legacy generations retire only against the corresponding Rust job", () => {
  for (const [old, job] of [
    ["rust", "rust-checks"],
    ["ts-gateway", "rust-checks"],
    ["rust-tests", "rust-tests"],
    ["rust-ui", "rust-ui"],
  ] as const) {
    for (const generation of [0, 1]) {
      const key = legacy(old, generation);
      expect(classifyMainCacheKey(key)).toEqual({ family: `mbx-${job}-target`, retired: true });
      const inventory = [cache(1, key), cache(2, target(job, 2))];
      expect(planMainCachePruning(inventory, started)[0]?.delete.map(({ id }) => id)).toEqual([1]);
    }
  }
});

test("writer cutoff includes equal nanoseconds but excludes one nanosecond earlier", () => {
  const equal = "2026-12-29T12:00:00.500000000Z";
  const earlier = "2026-12-29T12:00:00.499999999Z";
  expect(normalizeUtcTimestamp(started)).toBe(equal);
  const [plan] = planMainCachePruning([cache(1, oldUi, earlier), cache(2, newUi, equal)], started);
  expect(plan?.keepKey).toBe(newUi);
  expect(plan?.delete.map(({ id }) => id)).toEqual([1]);
});

test("two distinct active saves in one family fail closed", () => {
  const inventory = [cache(1, oldUi, started), cache(2, newUi, saved)];
  expect(() => planMainCachePruning(inventory, started)).toThrow("Multiple keys saved in this run");
});

test("reject malformed, duplicated and potentially truncated inventories across refs", () => {
  const entry = cache(1, oldUi);
  for (const fields of [
    { id: 0 },
    { id: 1.5 },
    { id: 2 ** 53 },
    { key: "" },
    { ref: "" },
    { createdAt: "2026-02-30T00:00:00Z" },
    { createdAt: null },
    { sizeInBytes: -1 },
    { sizeInBytes: 2 ** 53 },
    { sizeInBytes: "1" },
  ]) {
    expect(() => planMainCachePruning([{ ...entry, ref: pull, ...fields }], started)).toThrow();
  }
  expect(() => planMainCachePruning({}, started)).toThrow();
  expect(() => planMainCachePruning([entry, { ...entry, ref: pull }], started)).toThrow(
    "Duplicate",
  );
  const full = Array.from({ length: 1000 }, (_, index) => cache(index + 1, oldUi));
  expect(() => planMainCachePruning(full, started)).toThrow("truncated");
  for (const invalid of ["2026-02-30T00:00:00Z", "2026-01-01T00:00:00.1234567890Z", "noon"]) {
    expect(() => planMainCachePruning([], invalid)).toThrow();
  }
});

test("the first actual writer determines the cutoff, preserving its original precision", () => {
  const [checks, tests, ui] = WRITER_JOB_NAMES;
  const ignored = [
    ...["plan", "typescript", "ci-gate", "prune-caches"].map((name) => ({
      name,
      startedAt: before,
    })),
    { name: checks, conclusion: "skipped", startedAt: before },
    { name: tests, conclusion: "skipped", startedAt: null },
    { name: ui, conclusion: "success", startedAt: "0001-01-01T00:00:00Z" },
  ];
  expect(() => selectWriterStartedAt({ jobs: ignored })).toThrow();
  expect(() => selectWriterStartedAt({})).toThrow();
  const jobs = [
    ...ignored,
    { name: ui, conclusion: "success", startedAt: "2026-12-29T12:00:00.500000001Z" },
    { name: tests, conclusion: "success", startedAt: started },
  ];
  expect(selectWriterStartedAt({ jobs })).toBe(started);
});

test("the 10 GB limit includes PR caches and rejects incomplete or invalid totals", () => {
  const entries = [
    { ref: main, sizeInBytes: 9_000_000_000 },
    { ref: pull, sizeInBytes: 1_000_000_000 },
  ];
  expect(checkCacheBudget(entries)).toEqual({
    cacheBytes: 10_000_000_000,
    budgetBytes: 10_000_000_000,
  });
  expect(() => checkCacheBudget([...entries, { sizeInBytes: 1 }])).toThrow(
    "10 GB budget: 10000000001",
  );
  expect(() => checkCacheBudget(Array(1000).fill({ sizeInBytes: 0 }))).toThrow("truncated");
  for (const sizeInBytes of [-1, 0.5, 2 ** 53, null]) {
    expect(() => checkCacheBudget([{ sizeInBytes }])).toThrow();
  }
});

const runView = "run view 123 --repo example/project --attempt 2 --json jobs";
const mainList =
  "cache list --repo example/project --ref refs/heads/main --limit 1000 --json id,key,ref,createdAt,sizeInBytes";
const deleteFirst = "cache delete 1 --repo example/project";
const deleteSecond = "cache delete 2 --repo example/project";
const budgetList = "cache list --repo example/project --limit 1000 --json sizeInBytes";
const cliInventory = [cache(2, oldUi), cache(1, legacy("rust-ui")), cache(3, newUi, saved)];

interface CliFixture {
  readonly env?: Readonly<Record<string, string>>;
  readonly inventory?: readonly CacheInventoryEntry[];
  readonly failOn?: string;
  readonly extraBytes?: number;
}

interface CliResult {
  readonly exitCode: number;
  readonly stdout: string;
  readonly stderr: string;
  readonly calls: readonly string[];
}

function runPruner(args: string[], fixture: CliFixture = {}): CliResult {
  const root = mkdtempSync(join(tmpdir(), "prune-caches-"));
  try {
    const calls = join(root, "calls");
    writeFileSync(calls, "");
    symlinkSync(process.execPath, join(root, "bun"));
    writeFileSync(
      join(root, "gh"),
      `#!/usr/bin/env bun
import { appendFileSync } from "node:fs";
const call = process.argv.slice(2).join(" ");
appendFileSync(process.env.CALLS, call + "\\n");
if (call === process.env.FAIL_ON) process.exit(7);
const reply = JSON.parse(process.env.REPLIES)[call];
if (reply === undefined) process.exit(9);
console.log(JSON.stringify(reply));
`,
      { mode: 0o755 },
    );
    const inventory = fixture.inventory ?? cliInventory;
    const replies = {
      [runView]: {
        jobs: [{ name: WRITER_JOB_NAMES[2], conclusion: "success", startedAt: started }],
      },
      [mainList]: inventory,
      [deleteFirst]: null,
      [deleteSecond]: null,
      [budgetList]: [{ sizeInBytes: 10_000_000_000 }, { sizeInBytes: fixture.extraBytes ?? 0 }],
    };
    const result = Bun.spawnSync(["bun", "run", "scripts/tooling/prune-main-caches.ts", ...args], {
      stdin: Buffer.from(JSON.stringify(inventory)),
      env: {
        PATH: root,
        CALLS: calls,
        REPLIES: JSON.stringify(replies),
        FAIL_ON: fixture.failOn ?? "",
        GITHUB_REPOSITORY: "example/project",
        GITHUB_RUN_ID: "123",
        GITHUB_RUN_ATTEMPT: "2",
        GITHUB_EVENT_NAME: "push",
        GITHUB_REF: main,
        ...fixture.env,
      },
    });
    return {
      exitCode: result.exitCode,
      stdout: result.stdout.toString(),
      stderr: result.stderr.toString(),
      calls: readFileSync(calls, "utf8").split("\n").filter(Boolean),
    };
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
}

test("--plan reads inventory on stdin and never contacts GitHub", () => {
  const result = runPruner(["--plan", started]);
  expect(result.exitCode).toBe(0);
  expect(JSON.parse(result.stdout)).toMatchObject([
    { family: "mbx-rust-ui-target", keepKey: newUi, delete: [{ id: 1 }, { id: 2 }] },
  ]);
  expect(result.calls).toEqual([]);
});

test("bad arguments and unsafe apply contexts stop before the first gh call", () => {
  for (const args of [[], ["--plan"], ["--apply", "extra"], ["--other"]]) {
    const result = runPruner(args);
    expect(result.exitCode).toBe(2);
    expect(result.stderr).toContain("Usage:");
    expect(result.calls).toEqual([]);
  }
  const unsafeContexts = [
    { GITHUB_EVENT_NAME: "pull_request" },
    { GITHUB_REF: "refs/heads/topic" },
  ] as const;
  for (const env of unsafeContexts) {
    const result = runPruner(["--apply"], { env });
    expect(result.exitCode).toBe(2);
    expect(result.stderr).toContain("Cache deletion is allowed only on a push to main.");
    expect(result.calls).toEqual([]);
  }
  for (const key of ["GITHUB_REPOSITORY", "GITHUB_RUN_ID", "GITHUB_RUN_ATTEMPT"]) {
    const result = runPruner(["--apply"], { env: { [key]: "" } });
    expect(result.exitCode).toBe(1);
    expect(result.stderr).toContain(key);
    expect(result.calls).toEqual([]);
  }
}, 15_000);

test("--apply queries this attempt, deletes by ID, then checks usage across all refs", () => {
  const result = runPruner(["--apply"]);
  expect(result.exitCode).toBe(0);
  expect(result.calls).toEqual([runView, mainList, deleteFirst, deleteSecond, budgetList]);
  const endOfPlan = result.stdout.lastIndexOf("]") + 1;
  expect(JSON.parse(result.stdout.slice(0, endOfPlan))).toMatchObject([
    { keepKey: newUi, delete: [{ id: 1 }, { id: 2 }] },
  ]);
  expect(JSON.parse(result.stdout.slice(endOfPlan))).toEqual({
    cacheBytes: 10_000_000_000,
    budgetBytes: 10_000_000_000,
  });

  const over = runPruner(["--apply"], { extraBytes: 1 });
  expect(over.exitCode).toBe(1);
  expect(over.calls).toEqual(result.calls);
  expect(over.stderr).toContain("Repository cache usage exceeds the 10 GB budget: 10000000001");
}, 15_000);

for (const key of [
  "linux-x64-mbx-next",
  "mbx-next",
  "linux-arm64-mbx-v2-target-rust-0123456789ab-deps-0123456789abcdef-rust-ui",
  legacy("unknown"),
  legacy("rust", 2),
]) {
  test(`an unrecognized managed key after deletable entries prevents all deletes: ${key}`, () => {
    const result = runPruner(["--apply"], { inventory: [...cliInventory, cache(4, key)] });
    expect(result.exitCode).toBe(1);
    expect(result.stderr).toContain(
      key.startsWith("v") ? "Unexpected rust-cache" : "Unexpected mbx",
    );
    expect(result.calls).toEqual([runView, mainList]);
    expect(result.stdout).toBe("");
  }, 15_000);
}

test("the plan is visible even if the first deletion fails and later calls are cancelled", () => {
  const result = runPruner(["--apply"], { failOn: deleteFirst });
  expect(result.exitCode).toBe(1);
  expect(result.calls).toEqual([runView, mainList, deleteFirst]);
  expect(JSON.parse(result.stdout)).toMatchObject([{ delete: [{ id: 1 }, { id: 2 }] }]);
});
