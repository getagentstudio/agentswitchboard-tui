import { expect, test } from "bun:test";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { stockDigest } from "./build-opentui-novideo";
import { inventory, opencodeCommit } from "./generate-release-notices";
import { checkAgentCollaborationGitDeps } from "./license-boundary-checks";
import {
  checkArchive,
  checkAppleSystemLibs,
  checkCloud,
  checkFirstPartyLicense,
  checkSigningIdentity,
  checkInventory,
  checkLicense,
  checkOpenCode,
  checkPins,
  checkWorkspaceCloudFiles,
} from "./verify-release-licenses";

const sums = [...inventory, "licenses/distribution-manifest.json"];
const files = [...sums, "SHA512SUMS"];
test("L3 and L4 reject the stock digest, FFmpeg objects and symbols independently", () => {
  const members = "libwebp-vp8.o\nvideo-shim.o";
  checkArchive("a".repeat(64), members, "_otv_open");
  expect(() => checkArchive(stockDigest, members, "_otv_open")).toThrow("L3 stock");
  expect(() => checkArchive("a".repeat(64), members + "\navcodec.o", "_otv_open")).toThrow(
    "L4 forbidden member",
  );
  expect(() => checkArchive("a".repeat(64), members, "_avcodec_send_packet")).toThrow("L4 forbidden symbol");
});
test("L5 detects removed license texts even with a matching digest list", () => {
  expect(inventory).toContain("licenses/LICENSE-AGENTSWITCHBOARD-TUI");
  checkInventory(files, sums);
  for (const removed of [
    "LICENSE-AGENTSWITCHBOARD-TUI",
    "LICENSE-LCMS2",
    "LICENSE-OPENCODE",
    "RUST-LIBRARY-NOTICES.html",
  ]) {
    const keep = (path: string) => !path.endsWith(removed);
    expect(() => checkInventory(files.filter(keep), sums.filter(keep))).toThrow("L5 missing");
  }
});
test("L2 refuses HCL revision drift", () => {
  const lock = readFileSync("ui-rs/Cargo.lock", "utf8");
  checkPins(lock);
  expect(() =>
    checkPins(lock.replaceAll("fad991865fee927dd1de5e172fb3f08ac674d914", "0".repeat(40))),
  ).toThrow("L2 HCL");
});
test("L2 rejects unapproved GPL, AGPL and FSL dependencies", () => {
  checkLicense("self_cell", "1.3.0", "Apache-2.0 OR GPL-2.0-only");
  for (const license of [
    "GPL-3.0-only",
    "AGPL-3.0-only",
    "MIT OR GPL-2.0-only",
    "FSL-1.1-ALv2",
    "FSL-1.1-MIT",
    "MIT OR fsl-1.1-MIT",
  ])
    expect(() => checkLicense("other", "1", license)).toThrow("L2 unapproved");
});
test("L5 requires Apache-2.0 alone for first-party packages", () => {
  checkFirstPartyLicense("member", "Apache-2.0", null);
  for (const [license, file] of [
    [null, null],
    ["MIT OR Apache-2.0", null],
    ["FSL-1.1-ALv2", null],
    [null, "LICENSE"],
    ["Apache-2.0", "LICENSE"],
  ] as const)
    expect(() => checkFirstPartyLicense("member", license, file)).toThrow("L5 first-party license");
});
test("L5 rejects stale OpenCode references", () => {
  checkOpenCode(opencodeCommit);
  expect(() => checkOpenCode("OpenCode 521ceac004e5")).toThrow("L5 stale");
  expect(() => checkOpenCode(opencodeCommit + " and 521ceac004e5")).toThrow("L5 stale");
});
test("L6 requires every distributed notice and checksum", () => {
  checkInventory(files, sums);
  expect(() =>
    checkInventory(
      files.filter((p) => !p.startsWith("licenses/")),
      sums,
    ),
  ).toThrow("L5 missing");
  expect(() =>
    checkInventory(
      files,
      sums.filter((p) => !p.endsWith("LICENSE-ZIG")),
    ),
  ).toThrow("L6 SHA512SUMS");
});

test("L6 checks every linked library and refuses incomplete otool output", () => {
  const entry = (path: string) => "\n\t" + path + " (compatibility version 1.0.0, current version 1.2.3)";
  const valid =
    "ui:" +
    entry("/usr/lib/libSystem.B.dylib") +
    entry("/System/Library/Frameworks/AppKit.framework/Versions/C/AppKit");
  checkAppleSystemLibs("ui", valid);
  for (const path of [
    "/opt/homebrew/lib/x.dylib",
    "@rpath/x",
    "/usr/lib/../../opt/x",
    "/usr/libexec/x",
    "/System/Library/PrivateFrameworks/X",
  ])
    expect(() => checkAppleSystemLibs("ui", valid + entry(path))).toThrow("L6 unexpected");
  for (const output of ["", "ui:", "other:" + entry("/usr/lib/x"), valid + "\nunparsed"])
    expect(() => checkAppleSystemLibs("ui", output)).toThrow("L6");
});

test("L6 requires the expected team and all three CodeDirectory flags", () => {
  const signed =
    "CodeDirectory v=20500 size=100 flags=0x10300(hard,kill,runtime) hashes=1\nTeamIdentifier=974QD84WVC\n";
  checkSigningIdentity(signed);
  for (const team of ["", "OTHER", "974QD84WVC1"])
    expect(() => checkSigningIdentity(signed.replace("974QD84WVC", team))).toThrow("L6 signing team");
  for (const flag of ["hard", "kill", "runtime"])
    expect(() => checkSigningIdentity(signed.replace(flag, "no" + flag))).toThrow("L6 signing flags");
  expect(() => checkSigningIdentity(signed.replace("CodeDirectory", "Other"))).toThrow("L6 signing flags");
});

for (const literal of [
  "FSL-1.1-MIT",
  "FSL-1.1-ALv2",
  "switchboard-cloud",
  "switchboard-server",
  "org-vault",
]) {
  test(`L7 rejects ${literal} in source text`, () => {
    expect(() => checkCloud(literal, "source.rs")).toThrow("L7 commercial boundary source.rs");
  });
}

const architectureTests = "crates/workspace-architecture-check/tests/integration";
for (const [file, literal] of [
  ["crates/example/src/license_policy.rs", "FSL-1.1-MIT"],
  ["ui-rs/crates/example/src/license_policy_test.rs", "FSL-1.1-MIT"],
  [architectureTests + "/other.rs", "FSL-1.1-ALv2"],
  ["crates/example/Cargo.toml", "switchboard-server"],
  ["ui-rs/crates/example/Cargo.toml", "org-vault"],
  ["Cargo.lock", "switchboard-cloud"],
  ["Cargo.toml", "switchboard-cloud"],
  ["ui-rs/Cargo.lock", "switchboard-cloud"],
  ["ui-rs/Cargo.toml", "switchboard-cloud"],
] as const) {
  test(`L7 allows the manifest_standards.rs negative case and rejects ${literal} in ${file}`, () => {
    const scratch = join(import.meta.dirname, "../../tmp");
    mkdirSync(scratch, { recursive: true });
    const fixture = mkdtempSync(join(scratch, "license-cloud-"));
    try {
      for (const workspace of [".", "ui-rs"]) {
        mkdirSync(join(fixture, workspace, "crates"), { recursive: true });
        writeFileSync(join(fixture, workspace, "Cargo.toml"), "[workspace]\n");
        writeFileSync(join(fixture, workspace, "Cargo.lock"), "version = 4\n");
      }
      mkdirSync(join(fixture, architectureTests), { recursive: true });
      writeFileSync(join(fixture, architectureTests, "manifest_standards.rs"), 'Some("FSL-1.1-ALv2")');
      checkWorkspaceCloudFiles(fixture);

      const path = join(fixture, file);
      mkdirSync(dirname(path), { recursive: true });
      writeFileSync(path, `"${literal}"\n`);
      expect(() => checkWorkspaceCloudFiles(fixture)).toThrow("L7 commercial boundary " + file);
    } finally {
      rmSync(fixture, { recursive: true, force: true });
    }
  });
}

const collaborationRepo = "https://github.com/agent-collaboration/agent-collaboration";
const reviewedRevision = "9f6111c1c085bd87b8afd4535fe37011008f3d9c";
const otherRevision = "0".repeat(40);
const reviewedSource = `git+${collaborationRepo}?rev=${reviewedRevision}#${reviewedRevision}`;
const gatewayManifest = "crates/agentstudio-gateway/Cargo.toml";

function rejectsCargoChange(file: string, change: (source: string) => string, issue: string) {
  const root = join(import.meta.dirname, "../..");
  mkdirSync(join(root, "tmp"), { recursive: true });
  const fixture = mkdtempSync(join(root, "tmp/license-deps-"));
  try {
    for (const workspace of [".", "ui-rs"]) {
      const cwd = join(root, workspace);
      const members = new Bun.Glob("crates/*/Cargo.toml").scanSync({ cwd, dot: true });
      for (const path of ["Cargo.toml", "Cargo.lock", ...members]) {
        const destination = join(fixture, workspace, path);
        mkdirSync(dirname(destination), { recursive: true });
        writeFileSync(destination, readFileSync(join(cwd, path)));
      }
    }
    checkAgentCollaborationGitDeps(fixture);
    const path = join(fixture, file);
    const original = readFileSync(path, "utf8");
    const altered = change(original);
    expect(altered).not.toBe(original);
    writeFileSync(path, altered);
    expect(() => checkAgentCollaborationGitDeps(fixture)).toThrow(issue);
  } finally {
    rmSync(fixture, { recursive: true, force: true });
  }
}

for (const [file, section, declaration] of [
  ["Cargo.toml", "[workspace.dependencies]", "fleet-signin = {"],
  [gatewayManifest, "[dev-dependencies]", "fleet-signin = {"],
  [gatewayManifest, "[dependencies]", 'alias = { package = "fleet-signin",'],
  ["ui-rs/Cargo.toml", "[workspace.dependencies]", "fleet-signin = {"],
  ["ui-rs/crates/agstui-native-ui/Cargo.toml", "[dependencies]", "fleet-signin = {"],
] as const) {
  test(`L7 rejects ${declaration} in ${file} ${section}`, () => {
    rejectsCargoChange(
      file,
      (source) => source.replace(section, `${section}\n${declaration} git = "${collaborationRepo}" }`),
      "unexpected [fleet-signin]",
    );
  });
}

test("L7 rejects a stale direct entry even when the package is still locked", () => {
  rejectsCargoChange(
    gatewayManifest,
    (source) => source.replace(/^collaboration-protocol = .*$/m, ""),
    "stale [collaboration-protocol]",
  );
});

for (const selector of ["", 'branch = "main"', 'tag = "v1"', `rev = "${otherRevision}"`]) {
  test(`L7 rejects a member git dependency with ${selector || "no revision"}`, () => {
    rejectsCargoChange(
      gatewayManifest,
      (source) => source.replace(`, rev = "${reviewedRevision}"`, selector ? `, ${selector}` : ""),
      "unreviewed manifest pin for collaboration-protocol",
    );
  });
}

test("L7 rejects a workspace dependency from a fork even with the reviewed pin", () => {
  rejectsCargoChange(
    "Cargo.toml",
    (source) => source.replace(collaborationRepo, "https://github.com/evil/agent-collaboration"),
    "unexpected source URL",
  );
});

test("L7 rejects a split revision among the 19 root packages", () => {
  rejectsCargoChange(
    "Cargo.lock",
    (source) => source.replace(reviewedSource, reviewedSource.replaceAll(reviewedRevision, otherRevision)),
    `unreviewed revision ${otherRevision} for agent-automation`,
  );
});

for (const file of ["Cargo.lock", "ui-rs/Cargo.lock"]) {
  test(`L7 rejects a uniform but unreviewed revision in ${file}`, () => {
    rejectsCargoChange(
      file,
      (source) => source.replaceAll(reviewedRevision, otherRevision),
      `L7 agent-collaboration ${file}: unreviewed revision ${otherRevision}`,
    );
  });

  test(`L7 rejects a second revision of workspace-ids in ${file}`, () => {
    const revision = "a".repeat(40);
    const secondPackage = `
[[package]]
name = "workspace-ids"
version = "0.1.233"
source = "git+${collaborationRepo}?rev=${revision}#${revision}"
`;
    rejectsCargoChange(
      file,
      (source) => source + secondPackage,
      `L7 agent-collaboration ${file}: duplicate [workspace-ids]`,
    );
  });

  test(`L7 rejects an additional resolved fleet-signin in ${file}`, () => {
    rejectsCargoChange(
      file,
      (source) =>
        source + `\n[[package]]\nname = "fleet-signin"\nversion = "1.0.0"\nsource = "${reviewedSource}"\n`,
      "unexpected [fleet-signin]",
    );
  });
  test(`L7 rejects a stale resolved workspace-ids entry in ${file}`, () => {
    rejectsCargoChange(
      file,
      (source) =>
        source
          .split("[[package]]")
          .filter((entry) => !entry.includes('name = "workspace-ids"'))
          .join("[[package]]"),
      "stale [workspace-ids]",
    );
  });
}
