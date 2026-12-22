import { describe, expect, test } from "bun:test";
import { lstatSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { opencodeCommit } from "./generate-release-notices";
import { checkCanonicalApacheLicense } from "./license-boundary-checks";

const repoRoot = join(import.meta.dirname, "../..");
const cla = "CLA.md";
const template = ".github/PULL_REQUEST_TEMPLATE.md";
const contributing = "CONTRIBUTING.md";
const notices = "THIRD_PARTY_NOTICES.md";
const rubric = ".agents/skills/review-agentswitchboard-tui/references/di-and-cross-platform.md";
const manifests = ["package.json", "review/package.json"] as const;
const checkedFiles = [cla, template, contributing, notices, rubric, ...manifests] as const;

const author = "Shravan Sunder, doing business as AskLuna";
const copyrightGrant =
  "You grant to Shravan Sunder, doing business as AskLuna, and his successors and assigns, a perpetual, worldwide, non-exclusive, royalty-free, irrevocable copyright license to use, reproduce, modify, prepare derivative works of, publicly display, publicly perform, distribute, and sublicense your contributions — including the right to sublicense under any license, including proprietary or commercial licenses.";
const recipientLimit =
  "Recipients of software distributed by Shravan Sunder, doing business as AskLuna, receive rights to your contributions strictly under the license applicable to the relevant repository or package.";
const retainedOwnership = "You retain full copyright ownership of your contributions.";
const patentGrant =
  "You grant to Shravan Sunder, doing business as AskLuna, and to recipients of software distributed under the applicable repository license, a perpetual, worldwide, non-exclusive, royalty-free, irrevocable patent license to make, have made, use, offer to sell, sell, import, and otherwise transfer your contributions, where such license applies only to patents you own or have the right to license.";
const assent = `## Contributor License Agreement

By submitting this pull request, I confirm the following:

I have read and agree to the [Contributor License Agreement](/CLA.md). I understand that Shravan Sunder, doing business as AskLuna, needs certain rights from me in order to maintain, distribute, and license Switchboard TUI. As a contributor I retain all rights, title and interest in and to my contributions, and by keeping this boilerplate intact I grant those rights as described in the CLA.

<!-- Do not remove or modify the Contributor License Agreement section above.
     Keeping it intact constitutes your agreement. -->`;

const secCodeException = "The OS exception covers only the SHA-256 CDHash format SecCode supplies.";
const commercialLicense = /\bFSL[-\d]/i;
const privatePatterns = [
  /\/(?:Users|home)\//i,
  /[A-Za-z]:\\Users\\/i,
  /\b[a-z0-9-]+\.local\b/i,
  /\bhttps?:\/\/admin\.[a-z0-9-]+/i,
  /\b[\da-f]{8}-(?:[\da-f]{4}-){3}[\da-f]{12}\b/i,
];

// Check each component before descending. Only the submodule may end in a directory.
function validNoticePath(root: string, relativePath: string): boolean {
  if (/[\\:\0]/.test(relativePath)) return false;
  const parts = relativePath.split("/");
  let current = root;
  for (const [index, part] of parts.entries()) {
    if (!part || part === "." || part === "..") return false;
    current = join(current, part);
    const entry = lstatSync(current, { throwIfNoEntry: false });
    if (!entry || entry.isSymbolicLink()) return false;
    if (index === parts.length - 1) {
      return relativePath === "vendors/opencode" ? entry.isDirectory() : entry.isFile();
    }
    if (!entry.isDirectory()) return false;
  }
  return false;
}

function checkManifest(source: string): string[] {
  let manifest: unknown;
  try {
    manifest = JSON.parse(source);
  } catch {
    return ["invalid JSON"];
  }
  if (!manifest || typeof manifest !== "object" || Array.isArray(manifest))
    return ["expected object"];
  const issues: string[] = [];
  if (!("private" in manifest) || manifest.private !== true) issues.push("package must be private");
  if (!("author" in manifest) || manifest.author !== author) issues.push("incorrect author");
  if ("publishConfig" in manifest) issues.push("unexpected publishConfig");
  if (!("license" in manifest) || manifest.license !== "Apache-2.0")
    issues.push("expected Apache-2.0 license");
  if (commercialLicense.test(source)) issues.push("unexpected FSL license");
  return issues;
}

export function checkLicenseFile(root: string, path: string, source: string): string[] {
  const issues: string[] = [];
  if (
    [cla, template, contributing, notices].includes(path) &&
    privatePatterns.some((pattern) => pattern.test(source))
  ) {
    issues.push("private identifier");
  }
  switch (path) {
    case cla: {
      const grants = `**1. License Grant**

${copyrightGrant} ${recipientLimit}

${retainedOwnership}

**2. Patent Grant**

${patentGrant}

**3. Representations**`;
      if (!source.includes(grants)) issues.push("CLA grants changed");
      if (/and to recipients of software distributed as/i.test(source))
        issues.push("legacy recipient grant");
      break;
    }
    case template:
      if (!source.trimEnd().endsWith(`\n${assent}`)) issues.push("missing final CLA assent");
      break;
    case contributing:
      for (const target of [cla, notices]) {
        if (!source.includes(`](${target})`)) issues.push(`missing link to ${target}`);
      }
      if (commercialLicense.test(source)) issues.push("unexpected FSL license");
      break;
    case notices:
      if (!source.includes("## OpenCode")) issues.push("missing OpenCode");
      if (!source.includes(opencodeCommit)) issues.push("missing OpenCode commit");
      if (source.includes("521ceac004e5")) issues.push("stale OpenCode commit");
      for (const name of ["@wterm/core", "@wterm/dom", "@wterm/ghostty"]) {
        if (!source.includes(`**${name}**`)) issues.push(`missing ${name}`);
      }
      for (const match of source.matchAll(/`([^`]+)`/g)) {
        if (!validNoticePath(root, match[1] ?? "")) issues.push("invalid notice path");
      }
      break;
    case rubric:
      if (
        /Ed25519 and SHA-256 in .*cdhash_manifest\.rs.*debt pending replacement/i.test(
          source.replace(/\s+/g, " "),
        )
      ) {
        issues.push("obsolete manifest debt");
      }
      if (!source.includes(secCodeException)) issues.push("missing SecCode exception");
      break;
    case "package.json":
    case "review/package.json":
      issues.push(...checkManifest(source));
      break;
    default:
      issues.push("unknown file");
  }
  return issues.map((issue) => `${path}: ${issue}`);
}

export function checkLicenseHygiene(root: string): string[] {
  return checkedFiles.flatMap((path) =>
    checkLicenseFile(root, path, readFileSync(join(root, path), "utf8")),
  );
}

function rejectsChange(
  path: (typeof checkedFiles)[number],
  change: (source: string) => string,
  issue: string,
): void {
  const source = readFileSync(join(repoRoot, path), "utf8");
  const changed = change(source);
  expect(changed).not.toBe(source);
  expect(checkLicenseFile(repoRoot, path, changed)).toContain(`${path}: ${issue}`);
}

describe("contribution terms", () => {
  for (const phrase of [
    "or commercial licenses",
    "strictly under",
    "full copyright ownership",
    "or have the right to license",
  ]) {
    test(`rejects a grant missing "${phrase}"`, () => {
      rejectsChange(cla, (source) => source.replace(phrase, ""), "CLA grants changed");
    });
  }

  test("rejects a broader recipient grant even when the approved grants remain", () => {
    rejectsChange(
      cla,
      (source) => source + "and to recipients of software distributed as",
      "legacy recipient grant",
    );
  });

  for (const phrase of ["/CLA.md", author, "Switchboard TUI", "Keeping it intact"]) {
    test(`rejects assent missing "${phrase}"`, () => {
      rejectsChange(template, (source) => source.replace(phrase, ""), "missing final CLA assent");
    });
  }

  test("rejects text after the assent block", () => {
    rejectsChange(template, (source) => source + "## Appendix", "missing final CLA assent");
  });

  for (const target of [cla, notices]) {
    test(`requires a contributor link to ${target}`, () => {
      rejectsChange(
        contributing,
        (source) => source.replace(`(${target})`, "(missing.md)"),
        `missing link to ${target}`,
      );
    });
  }

  test("rejects an FSL license claim", () => {
    rejectsChange(contributing, (source) => source + "FSL-1.1-ALv2", "unexpected FSL license");
  });
});

describe("third-party notices", () => {
  for (const name of ["OpenCode", "@wterm/core", "@wterm/dom", "@wterm/ghostty"]) {
    test(`requires a notice for ${name}`, () => {
      const label = name === "OpenCode" ? "## OpenCode" : `**${name}**`;
      rejectsChange(notices, (source) => source.replace(label, "removed"), `missing ${name}`);
    });
  }

  test("requires the pinned OpenCode commit", () => {
    rejectsChange(
      notices,
      (source) => source.replaceAll(opencodeCommit, ""),
      "missing OpenCode commit",
    );
  });

  test("rejects a stale OpenCode reference even when the current pin remains", () => {
    rejectsChange(
      notices,
      (source) => source.replace(opencodeCommit, "521ceac004e5"),
      "stale OpenCode commit",
    );
  });

  for (const path of [
    "missing.md",
    "/package.json",
    "review/../package.json",
    "review",
    "package.json/child",
    ".claude/skills/review-agentswitchboard-tui",
    ".claude/skills/review-agentswitchboard-tui/SKILL.md",
  ]) {
    test(`rejects invalid or symlinked path ${path}`, () => {
      rejectsChange(notices, (source) => source + "\n`" + path + "`", "invalid notice path");
    });
  }
});

describe("public Markdown privacy", () => {
  for (const example of [
    "/Users/example/project",
    "/home/example/project",
    "C:\\Users\\example\\project",
    "workstation.local",
    "https://admin.example.invalid",
    "00000000-0000-0000-0000-000000000000",
  ]) {
    for (const path of [cla, template, contributing, notices] as const) {
      test(`${path} rejects private identifier like ${example}`, () => {
        rejectsChange(path, (source) => example + "\n" + source, "private identifier");
      });
    }
  }
});

for (const path of manifests) {
  describe(path, () => {
    for (const [field, value, issue] of [
      ["private", false, "package must be private"],
      ["author", "Example", "incorrect author"],
      ["publishConfig", {}, "unexpected publishConfig"],
      ["description", "FSL-1.1-ALv2", "unexpected FSL license"],
    ] as const) {
      test(`rejects a change to ${field}`, () => {
        rejectsChange(
          path,
          (source) => {
            const original: unknown = JSON.parse(source);
            if (!original || typeof original !== "object")
              throw new Error("Expected a package manifest");
            return JSON.stringify({ ...original, [field]: value }, null, 2) + "\n";
          },
          issue,
        );
      });
    }
    for (const license of [undefined, "MIT", "MIT OR Apache-2.0", "FSL-1.1-ALv2"]) {
      test(`rejects ${license ?? "a missing license"}`, () => {
        rejectsChange(
          path,
          (source) => JSON.stringify({ ...JSON.parse(source), license }, null, 2) + "\n",
          "expected Apache-2.0 license",
        );
      });
    }
    test("rejects malformed JSON", () => {
      rejectsChange(path, (source) => source + "{", "invalid JSON");
    });
    test("rejects a non-object manifest", () => {
      rejectsChange(path, () => "[]", "expected object");
    });
  });
}

describe("signing rubric", () => {
  test("rejects the stale manifest debt sentence", () => {
    const stale =
      "The Ed25519 and SHA-256 in `cdhash_manifest.rs` and `sign_cdhash_manifest.rs` are debt pending replacement.";
    rejectsChange(rubric, (source) => source + stale, "obsolete manifest debt");
  });

  test("keeps the OS CDHash exception", () => {
    rejectsChange(
      rubric,
      (source) => source.replace(secCodeException, ""),
      "missing SecCode exception",
    );
  });
});

test("repository license hygiene", () => {
  checkCanonicalApacheLicense(repoRoot);
  expect(checkLicenseHygiene(repoRoot)).toEqual([]);
});
