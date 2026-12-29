import { readFileSync } from "node:fs";

export const MAIN_REF = "refs/heads/main";
export const DEFAULT_BUDGET_BYTES = 10_000_000_000;
export const MAX_CACHE_INVENTORY = 1000;
export const WRITER_JOB_NAMES = [
  "Rust fmt, clippy, iOS, cycles and deny",
  "Rust workspace and feature-gated tests",
  "Rust desktop adapter",
] as const;

export interface PlannedDeletion {
  readonly id: number;
  readonly key: string;
  readonly sizeInBytes: number;
}

export interface CacheInventoryEntry extends PlannedDeletion {
  readonly ref: string;
  readonly createdAt: string;
}

export interface ClassifiedCacheKey {
  readonly family: string;
  readonly retired: boolean;
}

export interface FamilyPrunePlan {
  readonly family: string;
  readonly keepKey: string | null;
  readonly reason: string;
  readonly delete: readonly PlannedDeletion[];
}

export interface RunJobSummary {
  readonly name: string;
  readonly conclusion: string | null;
  readonly startedAt: string | null;
}

export interface BudgetCheckResult {
  readonly cacheBytes: number;
  readonly budgetBytes: number;
}

interface ManagedCache extends PlannedDeletion, ClassifiedCacheKey {
  readonly normalizedCreatedAt: string;
}

export function normalizeUtcTimestamp(raw: string): string {
  const match = /^(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2})(?:\.(\d{1,9}))?Z$/u.exec(raw);
  const whole = match?.[1];
  if (!whole) throw new Error("Invalid UTC timestamp");
  const date = new Date(whole + "Z");
  if (!Number.isFinite(date.getTime()) || date.toISOString().slice(0, 19) !== whole)
    throw new Error("Invalid UTC calendar date");
  return `${whole}.${(match[2] ?? "").padEnd(9, "0")}Z`;
}

const targetPattern =
  /^linux-x64-mbx-v[1-9][0-9]*-target-rust-[0-9a-f]{12}-(?:deps-[0-9a-f]{16}|[0-9a-f]{40})-(rust-checks|rust-tests|rust-ui)(?:-(source-times|incremental(?:-[0-9a-f]{40})?))?$/u;
const compilerPattern =
  /^mbx-compiler-pages-v[1-9][0-9]*-linux-x64-rust-[0-9a-f]{12}-[0-9a-f]{16}$/u;
const legacyPattern =
  /^v[01]-rust-(ci-rust-ui|ci-rust-tests|ci-rust|ci-ts-gateway)-Linux-x64-[0-9a-f]{8}-[0-9a-f]{8}$/u;

export function classifyMainCacheKey(key: string): ClassifiedCacheKey | null {
  const target = targetPattern.exec(key);
  if (target) {
    const [, job, payload] = target;
    const kind = payload === "source-times" ? "source-times" : "target";
    return { family: `mbx-${job}-${kind}`, retired: payload?.startsWith("incremental") ?? false };
  }
  if (compilerPattern.test(key)) return { family: "mbx-compiler-pages", retired: true };
  if (/(?:^|-)mbx-/u.test(key)) throw new Error(`Unexpected mbx cache key: ${key}`);

  const legacy = legacyPattern.exec(key);
  if (legacy) {
    const job = legacy[1];
    if (job === "ci-rust-ui") return { family: "mbx-rust-ui-target", retired: true };
    if (job === "ci-rust-tests") return { family: "mbx-rust-tests-target", retired: true };
    return { family: "mbx-rust-checks-target", retired: true };
  }
  if (/^v[0-9]+-rust-/u.test(key)) throw new Error(`Unexpected rust-cache key: ${key}`);
  if (key.startsWith("bun-") && key.length > 4) return { family: "bun-", retired: false };
  return null;
}

function readObject(raw: unknown): Record<string, unknown> {
  if (!raw || typeof raw !== "object" || Array.isArray(raw))
    throw new Error("Expected JSON object");
  return Object.fromEntries(Object.entries(raw));
}

function inventoryRows(raw: unknown): readonly unknown[] {
  if (!Array.isArray(raw)) throw new Error("Expected cache inventory array");
  if (raw.length >= MAX_CACHE_INVENTORY) throw new Error("Cache inventory may be truncated");
  return raw;
}

function cacheSize(value: unknown): number {
  if (typeof value !== "number" || !Number.isSafeInteger(value) || value < 0)
    throw new Error("Invalid sizeInBytes");
  return value;
}

function parseCacheEntry(raw: unknown): CacheInventoryEntry {
  const { id, ref, key, createdAt, sizeInBytes } = readObject(raw);
  if (typeof id !== "number" || !Number.isSafeInteger(id) || id <= 0)
    throw new Error("Invalid cache id");
  if (typeof ref !== "string" || !ref.trim()) throw new Error("Invalid cache ref");
  if (typeof key !== "string" || !key.trim()) throw new Error("Invalid cache key");
  if (typeof createdAt !== "string") throw new Error("Invalid createdAt");
  return { id, ref, key, createdAt, sizeInBytes: cacheSize(sizeInBytes) };
}

function plannedDeletion({ id, key, sizeInBytes }: ManagedCache): PlannedDeletion {
  return { id, key, sizeInBytes };
}

function planFamily(
  family: string,
  entries: readonly ManagedCache[],
  started: string,
): FamilyPrunePlan {
  const active = entries.filter((entry) => !entry.retired);
  const activeKeys = new Set(active.map(({ key }) => key));
  const saved = new Set(
    active.filter((entry) => entry.normalizedCreatedAt >= started).map(({ key }) => key),
  );
  if (saved.size > 1) throw new Error(`Multiple keys saved in this run for ${family}`);
  if (!active.length)
    return { family, keepKey: null, reason: "No active replacement available", delete: [] };

  if (!saved.size) {
    if (active.length === entries.length)
      return { family, keepKey: null, reason: "No key saved in this run", delete: [] };
    if (activeKeys.size > 1) {
      return {
        family,
        keepKey: null,
        reason: "Retired entries pruned while multiple active keys exist",
        delete: entries.filter((entry) => entry.retired).map(plannedDeletion),
      };
    }
  }

  const [keepKey] = saved.size ? saved : activeKeys;
  if (!keepKey) throw new Error(`Missing replacement key for ${family}`);
  return {
    family,
    keepKey,
    reason: saved.size ? "Key saved in this run" : "Active replacement already present",
    delete: entries.filter((entry) => entry.key !== keepKey).map(plannedDeletion),
  };
}

export function planMainCachePruning(
  rawInventory: unknown,
  writersStartedAt: string,
): FamilyPrunePlan[] {
  const started = normalizeUtcTimestamp(writersStartedAt);
  const ids = new Set<number>();
  const families = new Map<string, ManagedCache[]>();
  let hasActiveMbxTarget = false;
  for (const row of inventoryRows(rawInventory)) {
    const entry = parseCacheEntry(row);
    if (ids.has(entry.id)) throw new Error(`Duplicate cache id: ${entry.id}`);
    ids.add(entry.id);
    const normalizedCreatedAt = normalizeUtcTimestamp(entry.createdAt);
    if (entry.ref !== MAIN_REF) continue;
    const classified = classifyMainCacheKey(entry.key);
    if (!classified) continue;
    const { family, retired } = classified;
    if (!retired && family.startsWith("mbx-") && family.endsWith("-target"))
      hasActiveMbxTarget = true;
    const entries = families.get(family) ?? [];
    entries.push({ ...entry, ...classified, normalizedCreatedAt });
    families.set(family, entries);
  }

  const plans: FamilyPrunePlan[] = [];
  for (const family of [...families.keys()].sort()) {
    const entries = families.get(family);
    if (!entries) throw new Error(`Missing cache family: ${family}`);
    entries.sort((left, right) => left.id - right.id);
    if (family === "mbx-compiler-pages") {
      plans.push({
        family,
        keepKey: null,
        reason: hasActiveMbxTarget
          ? "Retired compiler-warm page map"
          : "No active mbx target available",
        delete: hasActiveMbxTarget ? entries.map(plannedDeletion) : [],
      });
    } else {
      plans.push(planFamily(family, entries, started));
    }
  }
  return plans;
}

function parseJob(raw: unknown): RunJobSummary {
  const { name, conclusion, startedAt } = readObject(raw);
  if (typeof name !== "string") throw new Error("Invalid job name");
  if (conclusion != null && typeof conclusion !== "string") throw new Error("Invalid conclusion");
  if (startedAt != null && typeof startedAt !== "string") throw new Error("Invalid job start");
  return { name, conclusion: conclusion ?? null, startedAt: startedAt ?? null };
}

export function selectWriterStartedAt(rawRun: unknown): string {
  const { jobs } = readObject(rawRun);
  if (!Array.isArray(jobs)) throw new Error("Expected workflow jobs");
  const writers: readonly string[] = WRITER_JOB_NAMES;
  let earliest: { readonly raw: string; readonly normalized: string } | undefined;
  for (const raw of jobs) {
    const { name, conclusion, startedAt } = parseJob(raw);
    if (!writers.includes(name) || conclusion === "skipped" || startedAt === null) continue;
    const normalized = normalizeUtcTimestamp(startedAt);
    if (normalized === "0001-01-01T00:00:00.000000000Z") continue;
    if (!earliest || normalized < earliest.normalized) earliest = { raw: startedAt, normalized };
  }
  if (!earliest) throw new Error("No cache writer start time found");
  return earliest.raw;
}

export function checkCacheBudget(
  rawEntries: unknown,
  budgetBytes = DEFAULT_BUDGET_BYTES,
): BudgetCheckResult {
  let cacheBytes = 0;
  for (const row of inventoryRows(rawEntries)) cacheBytes += cacheSize(readObject(row).sizeInBytes);
  if (cacheBytes > budgetBytes)
    throw new Error(`Repository cache usage exceeds the 10 GB budget: ${cacheBytes}`);
  return { cacheBytes, budgetBytes };
}

function runGh(...args: string[]): string {
  const result = Bun.spawnSync(["gh", ...args]);
  if (!result.success) {
    throw new Error(`gh ${args.slice(0, 2).join(" ")} failed: ${result.stderr.toString().trim()}`);
  }
  return result.stdout.toString();
}

function requiredVariable(name: string): string {
  const value = process.env[name];
  if (!value?.trim()) throw new Error(`${name} is required`);
  return value;
}

function applyPruning(): void {
  const repo = requiredVariable("GITHUB_REPOSITORY");
  const runId = requiredVariable("GITHUB_RUN_ID");
  const attempt = requiredVariable("GITHUB_RUN_ATTEMPT");
  const jobs = runGh("run", "view", runId, "--repo", repo, "--attempt", attempt, "--json", "jobs");
  const started = selectWriterStartedAt(JSON.parse(jobs));
  const list = ["cache", "list", "--repo", repo];
  const limit = ["--limit", String(MAX_CACHE_INVENTORY), "--json"];
  const inventory = runGh(...list, "--ref", MAIN_REF, ...limit, "id,key,ref,createdAt,sizeInBytes");
  const plan = planMainCachePruning(JSON.parse(inventory), started);
  console.log(JSON.stringify(plan, null, 2));
  for (const family of plan) {
    for (const { id } of family.delete) runGh("cache", "delete", String(id), "--repo", repo);
  }
  const usage = runGh(...list, ...limit, "sizeInBytes");
  console.log(JSON.stringify(checkCacheBudget(JSON.parse(usage)), null, 2));
}

function runCli(args: readonly string[]): number {
  const [mode, started] = args;
  if (mode === "--plan" && args.length === 2 && started !== undefined) {
    const inventory: unknown = JSON.parse(readFileSync(0, "utf8"));
    console.log(JSON.stringify(planMainCachePruning(inventory, started), null, 2));
    return 0;
  }
  if (mode !== "--apply" || args.length !== 1) {
    console.error("Usage: prune-main-caches.ts --plan <first-cache-writer-started-at> | --apply");
    return 2;
  }
  if (process.env.GITHUB_EVENT_NAME !== "push" || process.env.GITHUB_REF !== MAIN_REF) {
    console.error("Cache deletion is allowed only on a push to main.");
    return 2;
  }
  applyPruning();
  return 0;
}

if (import.meta.main) {
  try {
    process.exitCode = runCli(process.argv.slice(2));
  } catch (error) {
    console.error(error instanceof Error ? error.message : String(error));
    process.exitCode = 1;
  }
}
