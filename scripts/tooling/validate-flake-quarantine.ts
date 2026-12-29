import { readFileSync } from "node:fs";
import { parseArgs } from "node:util";

type Workspace = "root" | "ui-rs";
const maxDurationMs = 14 * 24 * 60 * 60 * 1000;
const issuePattern =
  /^https:\/\/(?:github\.com\/getagentstudio\/agentswitchboard-tui\/issues\/\d+|linear\.app\/[a-z0-9-]+\/issue\/[A-Z][A-Z0-9]*-\d+)$/u;

function strictObject(raw: unknown, keys: readonly string[]): Record<string, unknown> {
  if (!raw || typeof raw !== "object" || Array.isArray(raw))
    throw new Error("Expected quarantine object");
  for (const key of Object.keys(raw)) {
    if (!keys.includes(key)) throw new Error(`Unknown quarantine key: ${key}`);
  }
  for (const key of keys) {
    if (!Object.hasOwn(raw, key)) throw new Error(`Missing quarantine key: ${key}`);
  }
  return Object.fromEntries(Object.entries(raw));
}

function checkedString(value: unknown, field: string, pattern: RegExp): string {
  if (typeof value !== "string" || value.trim() !== value || !pattern.test(value))
    throw new Error(`Invalid ${field}`);
  return value;
}

function parseWorkspace(value: unknown): Workspace {
  if (value !== "root" && value !== "ui-rs") throw new Error("Invalid workspace");
  return value;
}

function parseTimestamp(value: unknown, field: string): string {
  const timestamp = checkedString(value, field, /^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?Z$/u);
  const date = new Date(timestamp);
  if (
    !Number.isFinite(date.getTime()) ||
    date.toISOString().slice(0, 19) !== timestamp.slice(0, 19)
  )
    throw new Error(`Invalid calendar date in ${field}`);
  return timestamp;
}

const entryKeys = [
  "id",
  "workspace",
  "crate",
  "test",
  "reason",
  "cause",
  "issueUrl",
  "approvedByLead",
  "addedAt",
  "expiresAt",
] as const;
export type QuarantineEntry = Readonly<
  Record<(typeof entryKeys)[number], string> & { workspace: Workspace }
>;

function parseEntry(raw: unknown): QuarantineEntry {
  const fields = strictObject(raw, entryKeys);
  return {
    id: checkedString(fields.id, "id", /^[a-z0-9][a-z0-9._-]{2,63}$/u),
    workspace: parseWorkspace(fields.workspace),
    crate: checkedString(fields.crate, "crate", /^[a-z0-9][a-z0-9_-]{0,63}$/u),
    test: checkedString(fields.test, "test", /^[A-Za-z0-9_:.-]{1,256}$/u),
    reason: checkedString(fields.reason, "reason", /^.{10,300}$/su),
    cause: checkedString(fields.cause, "cause", /^.{10,300}$/su),
    issueUrl: checkedString(fields.issueUrl, "issueUrl", issuePattern),
    approvedByLead: checkedString(fields.approvedByLead, "approvedByLead", /^.{3,120}$/su),
    addedAt: parseTimestamp(fields.addedAt, "addedAt"),
    expiresAt: parseTimestamp(fields.expiresAt, "expiresAt"),
  };
}

const protectedCrates = new Set([
  "agentstudio-link-quiche",
  "agentstudio-link-core",
  "agentstudio-gateway",
  "agentstudio-gateway-core",
  "workspace-architecture-check",
]);

const protectedTestTokens = [
  "lost_message",
  "message_loss",
  "message_delivery",
  "message_settlement",
  "outbox",
  "mail",
  "receipt",
  "durable",
  "interrupt",
  "stop",
  "cancel",
  "abort",
  "revoke",
  "revocation",
  "approval",
  "approvals",
  "auth",
  "authorize",
  "authorization",
  "signin",
  "sign_in",
  "passkey",
  "webauthn",
  "dpop",
  "keychain",
  "secret",
  "custody",
  "mldsa",
  "ml_dsa",
  "pq2",
  "tls",
  "pin",
  "refusal",
  "security",
  "permission",
  "boundary",
  "boundaries",
  "migration",
  "migrations",
  "upgrade",
  "upgrades",
  "rollback",
  "schema",
  "corrupt",
  "recovery",
  "reopen",
  "persist",
];

function rejectProtectedTests({ id, crate, test }: QuarantineEntry): void {
  if (protectedCrates.has(crate))
    throw new Error(`${id}: protected crate ${crate} cannot be quarantined`);
  // Pad both ends so a token must span whole segments, including at the edges.
  const segments = `_${test.toLowerCase().replace(/[:_./-]+/gu, "_")}_`;
  const token = protectedTestTokens.find((value) => segments.includes(`_${value}_`));
  if (token) throw new Error(`${id}: protected test segment ${token} cannot be quarantined`);
}

export function validateFlakeQuarantine(raw: unknown, nowMs: number): QuarantineEntry[] {
  const root = strictObject(raw, ["version", "entries"]);
  if (root.version !== 1 || !Array.isArray(root.entries))
    throw new Error("Expected quarantine version 1 with entries array");
  if (!Number.isFinite(nowMs)) throw new Error("Invalid clock");
  const ids = new Set<string>();
  const tests = new Set<string>();
  return root.entries.map((rawEntry: unknown): QuarantineEntry => {
    const entry = parseEntry(rawEntry);
    rejectProtectedTests(entry);
    const { id, workspace, crate, test, addedAt, expiresAt } = entry;
    const expiry = Date.parse(expiresAt);
    const addedAtMs = Date.parse(addedAt);
    const duration = expiry - addedAtMs;
    if (duration <= 0) throw new Error(`${id}: expiresAt must follow addedAt`);
    if (duration > maxDurationMs) throw new Error(`${id}: exceeds 14 days`);
    if (nowMs < addedAtMs) throw new Error(`${id}: addedAt is in the future`);
    if (nowMs > expiry) throw new Error(`${id}: quarantine expired`);
    if (ids.has(id)) throw new Error(`Duplicate id: ${id}`);
    const key = `${workspace}/${crate}/${test}`;
    if (tests.has(key)) throw new Error(`Duplicate test: ${key}`);
    ids.add(id);
    tests.add(key);
    return entry;
  });
}

export function readFlakeQuarantine(file = "scripts/tooling/flake-quarantine.json"): unknown {
  return JSON.parse(readFileSync(file, "utf8"));
}

export function loadAndValidateFlakeQuarantine(nowMs: number, file?: string): QuarantineEntry[] {
  return validateFlakeQuarantine(readFlakeQuarantine(file), nowMs);
}

export function buildNextestIncludeFilter(
  entries: readonly QuarantineEntry[],
  workspace: Workspace,
): string {
  return entries
    .filter((entry) => entry.workspace === workspace)
    .map(({ crate, test }) => `(package(=${crate}) & test(=${test}))`)
    .sort()
    .join(" | ");
}

export function buildNextestExcludeFilter(
  entries: readonly QuarantineEntry[],
  workspace: Workspace,
): string {
  const include = buildNextestIncludeFilter(entries, workspace);
  return include ? `not (${include})` : "";
}

if (import.meta.main) {
  const nowMs = Date.now();
  try {
    const { values } = parseArgs({
      args: process.argv.slice(2),
      options: {
        file: { type: "string" },
        "print-filter": { type: "string" },
        "print-include-filter": { type: "string" },
      },
    });
    const include = values["print-include-filter"];
    const exclude = values["print-filter"];
    if (include !== undefined && exclude !== undefined) throw new Error("Choose one filter");
    const entries = loadAndValidateFlakeQuarantine(nowMs, values.file);
    if (include !== undefined)
      console.log(buildNextestIncludeFilter(entries, parseWorkspace(include)));
    if (exclude !== undefined)
      console.log(buildNextestExcludeFilter(entries, parseWorkspace(exclude)));
  } catch (error) {
    console.error(error instanceof Error ? error.message : String(error));
    process.exitCode = 1;
  }
}
