import { createHash } from "node:crypto";
import { lstatSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";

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

export const reviewedCollaborationRepoPrefix =
  "git+https://github.com/agentswitchboard/agent-collaboration";
export const reviewedCollaborationRevision = "a57f84a1a786bb4d6435e0c47300886de7616b3d";
export const reviewedCollaborationLicense = "MIT OR Apache-2.0";

export interface ResolvedCollaborationPackage {
  readonly name: string;
  readonly version: string;
  readonly source: string;
  readonly revision: string;
}

export interface MetadataPackageLicense {
  readonly name: string;
  readonly version: string;
  readonly source: string | null;
  readonly license: string | null;
  readonly license_file: string | null;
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
export const reviewedCollaborationLicenses: Readonly<Record<string, string>> = {
  "agent-automation": reviewedCollaborationLicense,
  "approval-request-protocol": reviewedCollaborationLicense,
  "central-link-protocol": reviewedCollaborationLicense,
  "central-tool-port": reviewedCollaborationLicense,
  "collaboration-mail-protocol": reviewedCollaborationLicense,
  "collaboration-protocol": reviewedCollaborationLicense,
  "fleet-identity-protocol": reviewedCollaborationLicense,
  "fleet-rpc": reviewedCollaborationLicense,
  "message-board": reviewedCollaborationLicense,
  "session-event-model": reviewedCollaborationLicense,
  "state-machine-core": reviewedCollaborationLicense,
  "switchboard-coordination-ports": reviewedCollaborationLicense,
  "switchboard-harness-contracts": reviewedCollaborationLicense,
  "switchboard-session-calls": reviewedCollaborationLicense,
  "switchboard-session-payloads": reviewedCollaborationLicense,
  "switchboard-workspace-ports": reviewedCollaborationLicense,
  "workspace-capability-ticket": reviewedCollaborationLicense,
  "workspace-ids": reviewedCollaborationLicense,
  "workspace-model": reviewedCollaborationLicense,
};
const rootResolved = Object.keys(reviewedCollaborationLicenses);
const uiDirect = ["state-machine-core"];
const uiResolved = [
  ...uiDirect,
  "switchboard-session-calls",
  "switchboard-session-payloads",
  "workspace-capability-ticket",
  "workspace-ids",
];

export function expectedCollaborationCratesForManifest(manifest: string): readonly string[] {
  if (manifest === "Cargo.toml") return rootResolved;
  if (manifest === "ui-rs/Cargo.toml") return uiResolved;
  throw new Error(`L7 unknown workspace manifest ${manifest}`);
}

function isTable(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function referencesCollaboration(source: unknown): source is string {
  return typeof source === "string" && /agent-collaboration/i.test(source);
}

interface CollaborationDependency {
  readonly name: string;
  readonly spec: Readonly<Record<string, unknown>>;
}

function collaborationDependencies(manifest: string): CollaborationDependency[] {
  const document = Bun.TOML.parse(manifest);
  const declarations: CollaborationDependency[] = [];
  function collect(dependencies: unknown): void {
    if (!isTable(dependencies)) return;
    for (const [alias, spec] of Object.entries(dependencies)) {
      if (!isTable(spec) || !referencesCollaboration(spec.git)) continue;
      const name = spec.package ?? alias;
      if (typeof name !== "string") throw new Error("L7 invalid package for " + alias);
      declarations.push({ name, spec });
    }
  }

  // Cargo accepts inline, dotted and expanded tables, including target-specific dependencies.
  function collectDependencies(scope: unknown): void {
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
  return declarations;
}

export function directCollaborationCrates(manifest: string): string[] {
  return collaborationDependencies(manifest).map(({ name }) => name);
}

function checkManifestCollaborationPins(scope: string, manifest: readonly CollaborationDependency[]): void {
  for (const { name, spec } of manifest) {
    if (spec.git !== reviewedCollaborationRepoPrefix.slice("git+".length))
      throw new Error(`L7 agent-collaboration ${scope}: unexpected source URL for ${name}`);
    if (spec.rev !== reviewedCollaborationRevision || "branch" in spec || "tag" in spec)
      throw new Error(`L7 agent-collaboration ${scope}: unreviewed manifest pin for ${name}`);
  }
}

function collaborationRevision(name: string, source: string): string {
  const [location, revision, extraFragment] = source.split("#");
  if (!revision || extraFragment !== undefined || !/^[a-f0-9]{40}$/.test(revision))
    throw new Error(`L7 agent-collaboration malformed revision for ${name}`);
  const [repository, query, extraQuery] = location.split("?");
  if (repository !== reviewedCollaborationRepoPrefix)
    throw new Error(`L7 agent-collaboration unexpected source URL for ${name}`);
  if (!query) throw new Error(`L7 agent-collaboration missing rev query for ${name}`);
  if (extraQuery !== undefined || query !== `rev=${revision}`)
    throw new Error(`L7 agent-collaboration mismatched revision for ${name}`);
  return revision;
}

export function resolvedCollaborationPackages(lock: string): ResolvedCollaborationPackage[] {
  const document = Bun.TOML.parse(lock);
  if (!("package" in document) || !Array.isArray(document.package))
    throw new Error("L7 malformed Cargo lockfile");
  const packages: ResolvedCollaborationPackage[] = [];
  for (const pkg of document.package) {
    if (!isTable(pkg) || typeof pkg.name !== "string") throw new Error("L7 malformed Cargo package");
    const { name, version, source } = pkg;
    if (source !== undefined && typeof source !== "string") throw new Error(`L7 invalid source for ${name}`);
    if (!referencesCollaboration(source)) continue;
    if (typeof version !== "string") throw new Error(`L7 invalid version for ${name}`);
    packages.push({ name, version, source, revision: collaborationRevision(name, source) });
  }
  return packages;
}

export function resolvedCollaborationCrates(lock: string): string[] {
  return resolvedCollaborationPackages(lock).map((pkg) => pkg.name);
}

function checkCrateSet(scope: string, names: readonly string[], allowed: readonly string[]): void {
  const actual = new Set(names);
  const unexpected = [...actual].filter((name) => !allowed.includes(name));
  const stale = allowed.filter((name) => !actual.has(name));
  if (unexpected.length || stale.length)
    throw new Error(
      `L7 agent-collaboration ${scope}: unexpected [${unexpected.sort().join(",")}], stale [${stale.join(",")}]`,
    );
}

function checkResolvedCrateSet(scope: string, names: readonly string[], allowed: readonly string[]): void {
  const seen = new Set<string>();
  const duplicates = new Set<string>();
  for (const name of names) {
    if (seen.has(name)) duplicates.add(name);
    seen.add(name);
  }
  if (duplicates.size)
    throw new Error(`L7 agent-collaboration ${scope}: duplicate [${[...duplicates].sort().join(",")}]`);
  checkCrateSet(scope, names, allowed);
}

function checkReviewedRevision(scope: string, name: string, revision: string): void {
  if (revision !== reviewedCollaborationRevision)
    throw new Error(
      `L7 agent-collaboration ${scope}: unreviewed revision ${revision} for ${name} (expected ${reviewedCollaborationRevision})`,
    );
}

export function checkCollaborationMetadataProvenance(
  scope: string,
  packages: readonly MetadataPackageLicense[],
  allowedNames: readonly string[],
): void {
  const dependencies = packages.filter((pkg): pkg is MetadataPackageLicense & { source: string } =>
    referencesCollaboration(pkg.source),
  );
  checkResolvedCrateSet(
    scope,
    dependencies.map((pkg) => pkg.name),
    allowedNames,
  );
  for (const { name, source, license, license_file } of dependencies) {
    checkReviewedRevision(scope, name, collaborationRevision(name, source));
    if (
      !Object.hasOwn(reviewedCollaborationLicenses, name) ||
      license !== reviewedCollaborationLicenses[name]
    )
      throw new Error(`L7 agent-collaboration ${scope}: unreviewed license ${license} for ${name}`);
    if (license_file !== null)
      throw new Error(`L7 agent-collaboration ${scope}: unexpected license_file for ${name}`);
  }
}

export function checkAgentCollaborationGitDeps(root: string): void {
  for (const manifest of ["Cargo.toml", "ui-rs/Cargo.toml"]) {
    const workspace = dirname(manifest);
    const cwd = join(root, workspace);
    const members = new Bun.Glob("crates/*/Cargo.toml").scanSync({ cwd, dot: true });
    const manifests = ["Cargo.toml", ...members].map((file) => ({
      scope: join(workspace, file),
      dependencies: collaborationDependencies(readFileSync(join(cwd, file), "utf8")),
    }));
    const names = manifests.flatMap(({ dependencies }) => dependencies.map(({ name }) => name));
    checkCrateSet(`${workspace} direct`, names, manifest === "Cargo.toml" ? rootDirect : uiDirect);
    for (const { scope, dependencies } of manifests) checkManifestCollaborationPins(scope, dependencies);

    const packages = resolvedCollaborationPackages(readFileSync(join(cwd, "Cargo.lock"), "utf8"));
    const lockScope = join(workspace, "Cargo.lock");
    checkResolvedCrateSet(
      lockScope,
      packages.map((pkg) => pkg.name),
      expectedCollaborationCratesForManifest(manifest),
    );
    for (const { name, revision } of packages) checkReviewedRevision(lockScope, name, revision);
  }
}
