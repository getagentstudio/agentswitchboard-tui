import { describe, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import {
  apacheSha512,
  checkAgentCollaborationGitDeps,
  checkApacheBytes,
  checkCanonicalApacheLicense,
  directCollaborationCrates,
  resolvedCollaborationCrates,
} from "./license-boundary-checks";

const root = join(import.meta.dirname, "../..");
const read = (file: string) => readFileSync(join(root, file), "utf8");
const canonical = readFileSync(join(root, "LICENSE"));
const copy = "LICENSES/Apache-2.0.txt";

describe("verbatim Apache-2.0 texts", () => {
  test("both texts have the pinned bytes, including the trailing newline", () => {
    expect(createHash("sha512").update(canonical).digest("hex")).toBe(apacheSha512);
    expect(readFileSync(join(root, copy))).toEqual(canonical);
    expect(canonical.toString().split("\n")).toHaveLength(202);
    expect(canonical.toString().endsWith("\n")).toBe(true);
  });

  for (const header of ["FSL-1.1-ALv2", "Licensor:", "Change Date:", "Future License:"]) {
    test(`rejects an injected ${header} header`, () => {
      const bytes = Buffer.concat([Buffer.from(header + "\n"), canonical]);
      expect(() => checkApacheBytes(bytes, "LICENSE")).toThrow("unexpected license terms");
    });
  }

  test("rejects a symlinked LICENSES directory even when both texts are canonical", () => {
    mkdirSync(join(root, "tmp"), { recursive: true });
    const fixture = mkdtempSync(join(root, "tmp/license-directory-"));
    try {
      const target = join(fixture, "actual-licenses");
      mkdirSync(target);
      writeFileSync(join(fixture, "LICENSE"), canonical);
      writeFileSync(join(target, "Apache-2.0.txt"), canonical);
      symlinkSync(target, join(fixture, "LICENSES"), "dir");
      expect(() => checkCanonicalApacheLicense(fixture)).toThrow("L5 expected a regular LICENSES directory");
    } finally {
      rmSync(fixture, { recursive: true, force: true });
    }
  });

  for (const file of ["LICENSE", copy]) {
    test(`rejects a missing, altered or symlinked ${file} even when the other file is intact`, () => {
      mkdirSync(join(root, "tmp"), { recursive: true });
      const fixture = mkdtempSync(join(root, "tmp/license-text-"));
      try {
        mkdirSync(join(fixture, "LICENSES"));
        const intact = join(fixture, file === copy ? "LICENSE" : copy);
        const changed = join(fixture, file);
        writeFileSync(intact, canonical);
        expect(() => checkCanonicalApacheLicense(fixture)).toThrow("regular file at " + file);

        const altered = Buffer.from(canonical);
        altered[0] = 0x21;
        writeFileSync(changed, altered);
        expect(() => checkCanonicalApacheLicense(fixture)).toThrow("SHA-512 mismatch in " + file);

        rmSync(changed);
        symlinkSync(intact, changed);
        expect(() => checkCanonicalApacheLicense(fixture)).toThrow("regular file at " + file);
      } finally {
        rmSync(fixture, { recursive: true, force: true });
      }
    });
  }
});

for (const [workspace, count, direct, resolved] of [
  [".", 14, 10, 19],
  ["ui-rs", 3, 0, 4],
] as const) {
  test(`${workspace} declares Apache-2.0 and all ${count} crates inherit it`, () => {
    const manifest = Bun.TOML.parse(read(join(workspace, "Cargo.toml"))) as {
      workspace: { members: string[]; package: Record<string, unknown> };
    };
    expect(manifest.workspace.package.license).toBe("Apache-2.0");
    expect(manifest.workspace.package).not.toHaveProperty("license-file");
    const members = manifest.workspace.members;
    expect(members).toHaveLength(count);
    const cwd = join(root, workspace);
    const paths = [...new Bun.Glob("crates/*/Cargo.toml").scanSync({ cwd, dot: true })];
    expect(paths.sort()).toEqual(members.map((member) => join(member, "Cargo.toml")).sort());
    for (const path of paths) {
      const member = Bun.TOML.parse(read(join(workspace, path))) as { package: Record<string, unknown> };
      expect(member.package.license).toEqual({ workspace: true });
      expect(member.package).not.toHaveProperty("license-file");
    }
  });

  test(`${workspace} has ${direct} direct and ${resolved} resolved agent-collaboration crates`, () => {
    const cwd = join(root, workspace);
    const manifests = ["Cargo.toml", ...new Bun.Glob("crates/*/Cargo.toml").scanSync({ cwd, dot: true })];
    const names = manifests.flatMap((file) => directCollaborationCrates(read(join(workspace, file))));
    expect(new Set(names).size).toBe(direct);
    expect(new Set(resolvedCollaborationCrates(read(join(workspace, "Cargo.lock")))).size).toBe(resolved);
  });
}

test("both workspaces match their independent direct and resolved allowlists", () => {
  checkAgentCollaborationGitDeps(root);
});

test("a target-specific build dependency is identified by its package, ignoring comments and aliases", () => {
  const manifest = `
# decoy = { git = "https://github.com/agent-collaboration/agent-collaboration" }
[target.'cfg(unix)'.build-dependencies.alias]
git = "https://github.com/agent-collaboration/agent-collaboration"
package = "fleet-signin"
`;
  expect(directCollaborationCrates(manifest)).toEqual(["fleet-signin"]);
});
