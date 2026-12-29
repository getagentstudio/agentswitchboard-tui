import { expect, test } from "bun:test";
import { TemporaryGitRepository } from "../../review/src/test-support/temporary-git-repository.ts";
import policy from "./flake-quarantine.json";
import { join } from "node:path";
import {
  buildNextestExcludeFilter,
  buildNextestIncludeFilter,
  loadAndValidateFlakeQuarantine,
  validateFlakeQuarantine,
} from "./validate-flake-quarantine.ts";

const entry = {
  id: "root-01",
  workspace: "root",
  crate: "gateway",
  test: "link::connect",
  reason: "Reconnect sometimes loses the first frame",
  cause: "The view may render before the initial frame arrives",
  issueUrl: "https://github.com/getagentstudio/agentswitchboard-tui/issues/42",
  approvedByLead: "CI Lead",
  addedAt: "2026-02-15T00:00:00Z",
  expiresAt: "2026-03-01T00:00:00Z",
} as const;
const nowMs = Date.parse(entry.expiresAt);

function validateEntries(...entries: unknown[]): ReturnType<typeof validateFlakeQuarantine> {
  return validateFlakeQuarantine({ version: 1, entries }, nowMs);
}

test("the checked-in quarantine validates against the injected clock", () => {
  const starts = policy.entries.map(({ addedAt }: { addedAt: string }) => Date.parse(addedAt));
  const latestStart = starts.length ? Math.max(...starts) : 0;
  expect(loadAndValidateFlakeQuarantine(latestStart)).toEqual(policy.entries);
});

test("quarantine starts at addedAt and never a millisecond before", () => {
  const raw = { version: 1, entries: [entry] };
  const start = Date.parse(entry.addedAt);
  expect(validateFlakeQuarantine(raw, start)).toEqual([entry]);
  expect(() => validateFlakeQuarantine(raw, start - 1)).toThrow(
    "root-01: addedAt is in the future",
  );
});

test("14 days and the expiry instant are inclusive, one more millisecond fails", () => {
  expect(validateEntries(entry)).toEqual([entry]);
  expect(() => validateEntries({ ...entry, expiresAt: "2026-03-01T00:00:00.001Z" })).toThrow(/14/);
  expect(() => validateFlakeQuarantine({ version: 1, entries: [entry] }, nowMs + 1)).toThrow(
    /expired/,
  );
  for (const addedAt of [entry.expiresAt, "2026-03-02T00:00:00Z"]) {
    expect(() => validateEntries({ ...entry, addedAt })).toThrow(/expiresAt/);
  }
});

test("strict versioned root and entry fields", () => {
  for (const raw of [
    null,
    [],
    {},
    { version: 2, entries: [] },
    { version: 1, entries: {} },
    { version: 1, entries: [], typo: true },
  ]) {
    expect(() => validateFlakeQuarantine(raw, nowMs)).toThrow();
  }
  for (const key of Object.keys(entry)) {
    expect(() =>
      validateEntries(Object.fromEntries(Object.entries(entry).filter(([name]) => name !== key))),
    ).toThrow();
  }
  expect(() => validateEntries({ ...entry, typo: true })).toThrow();
  expect(() => validateEntries(null)).toThrow();
});

test("rejects unsafe identifiers, invalid approvals, dates and unrelated issues", () => {
  for (const [field, values] of Object.entries({
    id: ["xy", "Upper", "a".repeat(65)],
    workspace: ["other"],
    crate: ["-crate", "a.b", "a".repeat(65)],
    test: ["", "x)", 'x"', "x;", "x y", "x\n", "x".repeat(257)],
    reason: ["too short", " leading space", "x".repeat(301)],
    cause: ["", "too short", " leading space", "trailing space ", "x".repeat(301)],
    approvedByLead: ["ab", "who ", "x".repeat(121)],
    issueUrl: ["https://github.com/other/project/issues/3", "https://linear.app/org/issue/lower-2"],
    addedAt: ["2026-02-30T00:00:00Z", "2026-02-15T24:00:00Z", "2026-02-15T00:00:00+00:00"],
    expiresAt: ["2026-03-01", "2026-03-01T00:00:00"],
  })) {
    for (const value of [...values, 123]) {
      expect(() => validateEntries({ ...entry, [field]: value })).toThrow(new RegExp(field));
    }
  }
});

test("protected crates cannot quarantine even ordinary rendering tests", () => {
  for (const crate of [
    "agentstudio-link-quiche",
    "agentstudio-link-core",
    "agentstudio-gateway",
    "agentstudio-gateway-core",
    "workspace-architecture-check",
  ]) {
    expect(() => validateEntries({ ...entry, crate, test: "view::draw" })).toThrow(
      /protected crate/,
    );
  }
});

test("safety segments stay blocking across case and separator variations", () => {
  for (const name of [
    "lost_message_is_retried",
    "Message.Loss",
    "message-delivery",
    "message::settlement",
    "outbox",
    "mail",
    "receipt",
    "durable",
    "interrupt",
    "STOP",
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
    "Sign-In",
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
  ]) {
    expect(() => validateEntries({ ...entry, test: `tests::${name}_case` })).toThrow(
      /protected test/,
    );
  }
  expect(() => validateEntries({ ...entry, test: "auth" })).toThrow(/protected test/);
  expect(() => validateEntries({ ...entry, test: "store/migration" })).toThrow(/Invalid test/);
});

test("UI layout names remain eligible when only substrings resemble safety tokens", () => {
  for (const name of [
    "agstui-native-ui::shell_assembly::tests::home_lists::home_navigation::home_start_mode::refused_plan_returns_to_auto_with_the_draft",
    "agstui-native-ui::dialog_layout::tests::wrapping_keeps_words",
  ]) {
    const ui = {
      ...entry,
      workspace: "ui-rs",
      crate: "agstui-native-ui",
      test: name,
      cause: "cause unknown, being looked at",
    };
    expect(validateEntries(ui)).toEqual([ui]);
  }
});

test("IDs are global, test identity is scoped to workspace and crate", () => {
  expect(() => validateEntries(entry, { ...entry, workspace: "ui-rs" })).toThrow(/duplicate id/i);
  expect(() => validateEntries(entry, { ...entry, id: "other" })).toThrow(/duplicate test/i);
});

test("filters match exact pairs in crate then test order within one workspace", () => {
  const ui = {
    ...entry,
    id: "ui-01",
    workspace: "ui-rs",
    issueUrl: "https://linear.app/tui/issue/CI-42",
  };
  const earlier = { ...entry, id: "root-02", test: "dialog::start" };
  const single = "(package(=gateway) & test(=link::connect))";
  const pair = "(package(=gateway) & test(=dialog::start)) | " + single;
  for (const workspace of ["root", "ui-rs"] as const) {
    expect(buildNextestIncludeFilter([], workspace)).toBe("");
    expect(buildNextestExcludeFilter([], workspace)).toBe("");
  }
  const entries = validateEntries(entry, ui, earlier);
  expect(buildNextestIncludeFilter(entries, "root")).toBe(pair);
  expect(buildNextestExcludeFilter(entries, "root")).toBe(`not (${pair})`);
  expect(buildNextestIncludeFilter(entries, "ui-rs")).toBe(single);
  expect(buildNextestExcludeFilter(entries, "ui-rs")).toBe(`not (${single})`);
  const other = validateEntries(entry, { ...entry, id: "abc", crate: "adapter", test: "zzz" });
  expect(buildNextestIncludeFilter(other, "root")).toBe(
    `(package(=adapter) & test(=zzz)) | ${single}`,
  );
  expect(buildNextestExcludeFilter(other, "ui-rs")).toBe("");
});

test("CLI validates the selected file before emitting a single filter line", () => {
  const script = join(import.meta.dirname, "validate-flake-quarantine.ts");
  const repo = new TemporaryGitRepository();
  try {
    const file = join(repo.root, "policy.json");
    repo.write("policy.json", JSON.stringify({ version: 1, entries: [] }));
    for (const flag of ["--print-filter", "--print-include-filter"]) {
      const run = Bun.spawnSync([process.execPath, script, flag, "root", "--file", file]);
      expect(run.exitCode).toBe(0);
      expect(run.stdout.toString()).toBe("\n");
    }
  } finally {
    repo.remove();
  }
  for (const args of [
    ["--file", "package.json"],
    ["--print-filter", "unknown"],
    ["--file"],
    ["--typo"],
  ]) {
    const run = Bun.spawnSync([process.execPath, script, ...args]);
    expect(run.exitCode).toBe(1);
    expect(run.stdout.toString()).toBe("");
  }
});
