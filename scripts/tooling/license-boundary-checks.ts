import { createHash } from "node:crypto";
import { lstatSync, readFileSync } from "node:fs";
import { join } from "node:path";

// Canonical 201-line Apache-2.0 text from https://www.apache.org/licenses/LICENSE-2.0.txt (no leading blank line, byte-identical across Switchboard repos).
export const apacheSha512 =
  "dc6b68d13b8cf959644b935f1192b02c71aa7a5cf653bd43b4480fa89eec8d4d3f16a2278ec8c3b40ab1fdb233b3173a78fd83590d6f739e0c9e8ff56c282557";

export function checkApacheBytes(bytes: Buffer, file: string) {
  if (/FSL-1\.1|Licensor:|Change Date:|Future License:/i.test(bytes.toString("utf8")))
    throw new Error("L5 unexpected license terms in " + file);
  if (createHash("sha512").update(bytes).digest("hex") !== apacheSha512)
    throw new Error("L5 Apache-2.0 SHA-512 mismatch in " + file);
}

export function checkCanonicalApacheLicense(root: string) {
  if (!lstatSync(join(root, "LICENSES"), { throwIfNoEntry: false })?.isDirectory())
    throw new Error("L5 expected a regular LICENSES directory");
  for (const file of ["LICENSE", "LICENSES/Apache-2.0.txt"]) {
    const path = join(root, file);
    if (!lstatSync(path, { throwIfNoEntry: false })?.isFile())
      throw new Error("L5 expected a regular file at " + file);
    checkApacheBytes(readFileSync(path), file);
  }
}

const rootDirect = [
  "approval-request-protocol",
  "central-link-protocol",
  "collaboration-protocol",
  "fleet-identity-protocol",
  "fleet-rpc",
  "state-machine-core",
  "switchboard-session-calls",
  "switchboard-session-payloads",
  "workspace-capability-ticket",
  "workspace-ids",
];
const rootResolved = [
  "agent-automation",
  "approval-request-protocol",
  "central-link-protocol",
  "central-tool-port",
  "collaboration-mail-protocol",
  "collaboration-protocol",
  "fleet-identity-protocol",
  "fleet-rpc",
  "message-board",
  "session-event-model",
  "state-machine-core",
  "switchboard-coordination-ports",
  "switchboard-harness-contracts",
  "switchboard-session-calls",
  "switchboard-session-payloads",
  "switchboard-workspace-ports",
  "workspace-capability-ticket",
  "workspace-ids",
  "workspace-model",
];
const uiResolved = [
  "switchboard-session-calls",
  "switchboard-session-payloads",
  "workspace-capability-ticket",
  "workspace-ids",
];

function isTable(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function referencesCollaboration(source: unknown): boolean {
  return typeof source === "string" && /agent-collaboration/i.test(source);
}

export function directCollaborationCrates(manifest: string): string[] {
  const document = Bun.TOML.parse(manifest);
  const names: string[] = [];
  function collect(dependencies: unknown) {
    if (!isTable(dependencies)) return;
    for (const [alias, spec] of Object.entries(dependencies)) {
      if (!isTable(spec) || !referencesCollaboration(spec.git)) continue;
      const name = spec.package ?? alias;
      if (typeof name !== "string") throw new Error("L7 invalid package for " + alias);
      names.push(name);
    }
  }

  // Cargo accepts inline, dotted and expanded tables, including target-specific dependencies.
  function collectDependencies(scope: unknown) {
    if (!isTable(scope)) return;
    collect(scope.dependencies);
    collect(scope["dev-dependencies"]);
    collect(scope["build-dependencies"]);
  }
  if (!isTable(document)) throw new Error("L7 malformed Cargo manifest");
  collectDependencies(document);
  collectDependencies(document.workspace);
  if (isTable(document.target)) Object.values(document.target).forEach(collectDependencies);
  if (isTable(document.patch)) Object.values(document.patch).forEach(collect);
  collect(document.replace);
  return names;
}

export function resolvedCollaborationCrates(lock: string): string[] {
  const document = Bun.TOML.parse(lock);
  if (!("package" in document) || !Array.isArray(document.package))
    throw new Error("L7 malformed Cargo lockfile");
  const names: string[] = [];
  for (const pkg of document.package) {
    if (!isTable(pkg) || typeof pkg.name !== "string") throw new Error("L7 malformed Cargo package");
    if (referencesCollaboration(pkg.source)) names.push(pkg.name);
  }
  return names;
}

function checkCrateSet(scope: string, names: string[], allowed: string[]) {
  const actual = new Set(names);
  const unexpected = [...actual].filter((name) => !allowed.includes(name));
  const stale = allowed.filter((name) => !actual.has(name));
  if (unexpected.length || stale.length)
    throw new Error(
      `L7 agent-collaboration ${scope}: unexpected [${unexpected.sort()}], stale [${stale}]`,
    );
}

function checkLockCrateSet(scope: string, lock: string, allowed: string[]) {
  const names = resolvedCollaborationCrates(lock);
  const seen = new Set<string>();
  const duplicates = new Set<string>();
  for (const name of names) {
    if (seen.has(name)) duplicates.add(name);
    seen.add(name);
  }
  if (duplicates.size)
    throw new Error(`L7 agent-collaboration ${scope}: duplicate [${[...duplicates].sort()}]`);
  checkCrateSet(scope, names, allowed);
}

export function checkAgentCollaborationGitDeps(root: string) {
  for (const { workspace, direct, resolved } of [
    { workspace: ".", direct: rootDirect, resolved: rootResolved },
    { workspace: "ui-rs", direct: [], resolved: uiResolved },
  ]) {
    const cwd = join(root, workspace);
    const members = new Bun.Glob("crates/*/Cargo.toml").scanSync({ cwd, dot: true });
    const manifests = ["Cargo.toml", ...members];
    const names = manifests.flatMap((file) =>
      directCollaborationCrates(readFileSync(join(cwd, file), "utf8")),
    );
    checkCrateSet(workspace + " direct", names, direct);
    const lock = readFileSync(join(cwd, "Cargo.lock"), "utf8");
    checkLockCrateSet(join(workspace, "Cargo.lock"), lock, resolved);
  }
}
