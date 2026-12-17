import { spawnSync } from "node:child_process";
import { rmSync, writeFileSync } from "node:fs";
import { must } from "./fixture-terminal.ts";

const developerIdTeam = "974QD84WVC";

export function findDeveloperIdHash(): string | undefined {
  const result = spawnSync("security", ["find-identity", "-v", "-p", "codesigning"], {
    encoding: "utf8",
  });
  if (result.status !== 0) return undefined;
  const match = /\b([0-9A-F]{40})\s+"Developer ID Application:[^"]*974QD84WVC/.exec(result.stdout);
  return match?.[1];
}

/** How one executable in this run is signed; `qualifiedSigned` is true only for a verified team signature. */
export interface SigningRecord {
  readonly qualifiedSigned: boolean;
  readonly summary: string;
  readonly identifier?: string;
  readonly teamIdentifier?: string;
  readonly codesignDetails: string;
}

/** Verify the executable's signature and require the Developer ID team (and identifier, when given). */
export function requireQualifiedSignature(path: string, expectedIdentifier?: string): SigningRecord {
  const verify = spawnSync("codesign", ["--verify", "--strict", path], { encoding: "utf8" });
  must(verify.status === 0, `codesign verify failed for ${path}: ${verify.stderr}`);
  const shown = spawnSync("codesign", ["-dv", path], { encoding: "utf8" });
  const codesignDetails = `${shown.stdout}${shown.stderr}`.trim();
  must(
    shown.status === 0 && /flags=0x[0-9a-f]+\([^)]*\bruntime\b/.test(codesignDetails),
    "Hardened Runtime signature required",
  );
  const identifier = /^Identifier=(.+)$/m.exec(codesignDetails)?.[1];
  const teamIdentifier = /^TeamIdentifier=(.+)$/m.exec(codesignDetails)?.[1];
  must(
    teamIdentifier === developerIdTeam,
    `${path} is signed by team ${teamIdentifier ?? "none"}, not Developer ID ${developerIdTeam}`,
  );
  must(
    expectedIdentifier === undefined || identifier === expectedIdentifier,
    `${path} carries identifier ${identifier ?? "none"}, expected ${expectedIdentifier}`,
  );
  return {
    qualifiedSigned: true,
    summary: `signed (${teamIdentifier}, ${identifier ?? "no identifier"})`,
    identifier,
    teamIdentifier,
    codesignDetails,
  };
}

export function unqualifiedRun(what: string): SigningRecord {
  return {
    qualifiedSigned: false,
    summary: `UNSIGNED ${what} (--no-sign: not a signed-binary qualification)`,
    codesignDetails: "skipped (--no-sign)",
  };
}

export function signBinary(
  path: string,
  identifier: string,
  identity: string | undefined,
  noSign: boolean,
): SigningRecord {
  if (noSign) return unqualifiedRun("build");
  must(
    identity !== undefined,
    `Developer ID ${developerIdTeam} identity unavailable; refusing an unsigned run (pass --no-sign to run unqualified)`,
  );
  // Match the Cargo debug runner. Local fixture signing must work offline.
  const options = ["--options", "runtime", "--timestamp=none"];
  const plist = identifier === "dev.shravansunder.agstui-ui.debug" ? `${path}.entitlements.plist` : undefined;
  try {
    if (plist) {
      writeFileSync(
        plist,
        '<plist version="1.0"><dict><key>com.apple.security.cs.allow-jit</key><true/></dict></plist>',
        { mode: 0o600 },
      );
      options.push("--entitlements", plist);
    }
    const signed = spawnSync(
      "codesign",
      ["--force", "--sign", identity, "--identifier", identifier, ...options, path],
      { encoding: "utf8" },
    );
    must(signed.status === 0, `codesign failed for ${path}: ${signed.stderr}`);
  } finally {
    if (plist) rmSync(plist, { force: true });
  }
  return requireQualifiedSignature(path, identifier);
}
