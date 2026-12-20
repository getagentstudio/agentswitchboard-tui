import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { stockDigest } from "./build-opentui-novideo";
import { inventory, opencodeCommit } from "./generate-release-notices";
import {
  checkArchive,
  checkAppleSystemLibs,
  checkSigningIdentity,
  checkInventory,
  checkLicense,
  checkOpenCode,
  checkPins,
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
  checkInventory(files, sums);
  for (const removed of ["LICENSE-LCMS2", "LICENSE-OPENCODE", "RUST-LIBRARY-NOTICES.html"]) {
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
test("L2 rejects unapproved GPL and AGPL dependencies", () => {
  checkLicense("self_cell", "1.3.0", "Apache-2.0 OR GPL-2.0-only");
  for (const license of ["GPL-3.0-only", "AGPL-3.0-only", "MIT OR GPL-2.0-only"])
    expect(() => checkLicense("other", "1", license)).toThrow("L2 unapproved");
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
