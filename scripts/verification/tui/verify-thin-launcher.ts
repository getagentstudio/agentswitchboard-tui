/* oxlint-disable no-restricted-globals -- T-0368 */
import { cargoArgs } from "../cargo-command.ts";
import {
  buildSignedUi,
  buildSignedRelay,
  command,
  rootTarget,
  sign,
} from "./launcher-artifacts.ts";
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import {
  chmodSync,
  copyFileSync,
  mkdirSync,
  mkdtempSync,
  realpathSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { tmpdir, userInfo } from "node:os";
import { dirname, isAbsolute, join } from "node:path";

const team = "974QD84WVC";
const launcherId = "dev.shravansunder.agstui";
const uiId = launcherId + "-ui";
const session = "01905563-9acd-7123-a923-456789abcdef";
const machine = "01905563-9acd-7456-a923-0123456789ab";
const observed: string[] = [];
const evidence: Record<string, unknown> = { team, observed };
const stub = String.raw`
fn main(){
    let args:Vec<_>=std::env::args().skip(1).collect();
    println!("STUB cwd={}",std::env::current_dir().unwrap().display());
    println!("STUB home={}",std::env::var("HOME").unwrap());
    println!("STUB args={}",args.join(" "));
    println!("STUB token={}",std::env::var("OSC7577_TOKEN").unwrap_or_default());
    for (key,_) in std::env::vars_os(){println!("KEY {}",key.to_string_lossy());}
}
`;

// Linking local-peer-auth loads CoreFoundation, which can add environment
// keys before main. Keep the clean environment probe free of that runtime.
const invalidFrameStub = String.raw`
use std::io::{self,Write};
fn main(){
    if std::env::args().nth(1).as_deref() == Some("--workspace"){
        println!("STUB invalid {}",std::process::id());
        io::stdout().flush().unwrap();
        let mut socket=local_peer_auth::adopt_fd3_socket().unwrap();
        socket.write_all(&[1,0,0,0,255,0,0,0,0]).unwrap();
        loop{std::thread::park();}
    }
}
`;

async function checkBinary(file: string): Promise<void> {
  const plist = command("codesign", ["-d", "--entitlements", "-", "--xml", file]).stdout.trim();
  if (plist) {
    const json = command("plutil", ["-convert", "json", "-o", "-", "-"], { input: plist }).stdout;
    assert.deepEqual(JSON.parse(json), {});
  }
  const libraries = command("otool", ["-L", file])
    .stdout.trim()
    .split("\n")
    .slice(1)
    .map((line): string => line.trim().split(" ")[0] ?? "");
  assert(libraries.includes("/usr/lib/libSystem.B.dylib"));
  for (const lib of libraries) {
    assert(
      lib === "/usr/lib/libSystem.B.dylib" ||
        /^\/System\/Library\/Frameworks\/(Security|CoreFoundation)\.framework\/(?:Versions\/[A-Z]\/)?\1$/.test(
          lib,
        ),
      "unexpected library " + lib,
    );
  }
  const bytes = statSync(file).size;
  assert(bytes <= 1572864, "launcher exceeds 1.5 MiB");
  const sha512 = new Bun.CryptoHasher("sha512")
    .update(await Bun.file(file).arrayBuffer())
    .digest("hex");
  Object.assign(evidence, {
    bytes,
    libraries,
    sha512,
    identifier: launcherId,
    entitlements: [],
    runtime: true,
  });
  observed.push(
    "signature, hardened runtime, empty entitlements, system libraries and stripped size",
  );
}

interface TerminalRun {
  readonly code: number;
  readonly text: string;
}
async function terminal(
  file: string,
  args: string[],
  env: NodeJS.ProcessEnv,
  cwd: string = dirname(file),
): Promise<TerminalRun> {
  const chunks: Buffer[] = [];
  const eof = Promise.withResolvers<void>();
  const proc = Bun.spawn([file, ...args], {
    cwd,
    env,
    terminal: {
      data(_terminal, bytes): void {
        chunks.push(Buffer.from(bytes));
      },
      exit(): void {
        eof.resolve();
      },
    },
  });
  const bound = Promise.withResolvers<never>();
  const timer = setTimeout((): void => bound.reject(new Error("PTY did not close")), 8000);
  try {
    const [code] = await Promise.race([Promise.all([proc.exited, eof.promise]), bound.promise]);
    assert.equal(proc.signalCode, null);
    return { code, text: Buffer.concat(chunks).toString().replaceAll("\r", "") };
  } finally {
    clearTimeout(timer);
    if (proc.exitCode === null) proc.kill();
    proc.terminal?.close();
    await proc.exited;
  }
}

async function checkLaunch(file: string): Promise<void> {
  const clean = { TERM: "xterm", HOME: "/untrusted", NO_PROXY: "*" };
  const piped = spawnSync(file, [], { env: clean, encoding: "utf8", timeout: 8000 });
  assert.equal(piped.status, 1);
  assert.match(piped.stderr, /interactive terminal required/);
  observed.push("piped launch refused");
  for (const args of [
    ["--extra-plugin"],
    ["--gateway-socket"],
    ["--session", "not-a-uuid"],
    ["--workspace", session.replace("-7123", "-4123")],
    ["--machine", machine.replace("-7456", "-4456")],
    ["--machine", "not-a-uuid"],
    ["--machine", machine, "--machine", machine],
    ["--machine", machine, "--help"],
    ["--version", "--machine", machine],
    ["positional"],
  ]) {
    const result = await terminal(file, args, clean);
    assert.equal(result.code, 1);
    assert.match(result.text, /invalid argument|invalid UUIDv7/);
    assert(!result.text.includes("STUB"));
    observed.push("refused " + args.join(" "));
  }
  const hostile = {
    ...clean,
    BUN_BE_BUN: "1",
    BUN_OPTIONS: "--preload=/invalid",
    NODE_OPTIONS: "--require=/invalid",
    DYLD_INSERT_LIBRARIES: "/invalid.dylib",
    TMPDIR: "/untrusted",
    // Ordinary shell settings start the launcher and never reach the sibling.
    SSL_CERT_FILE: "/untrusted.pem",
    SSL_CERT_DIR: "/untrusted",
    SSLKEYLOGFILE: "/untrusted.log",
    HTTP_PROXY: "http://proxy.invalid",
    HTTPS_PROXY: "http://proxy.invalid",
    ALL_PROXY: "socks5://proxy.invalid",
    XDG_CONFIG_HOME: "/untrusted",
  };
  // The sibling runs where the launcher started, for its OSC 7577 resume report.
  const launchDir = realpathSync(mkdtempSync(join(tmpdir(), "agstui-launch-")));
  const childKeys = (text: string): string[] =>
    text
      .split("\n")
      .filter((line): boolean => line.startsWith("KEY "))
      .map((line): string => line.slice(4))
      .sort();
  const token = "synthetic-resume-token";
  const resumable = { ...hostile, OSC7577_TOKEN: token };
  const args = ["--machine", machine, "--session", session];
  const ok = await terminal(file, args, resumable, launchDir);
  assert.equal(ok.code, 0);
  assert.match(ok.text, /agstui-launcher build=production/);
  const lines = ok.text.split("\n");
  assert(lines.includes("STUB cwd=" + launchDir), ok.text);
  assert(lines.includes("STUB home=" + userInfo().homedir));
  assert(lines.includes("STUB args=" + args.join(" ")));
  assert(lines.includes("STUB token=" + token));
  const keys = childKeys(ok.text);
  assert.deepEqual(keys, ["HOME", "OSC7577_TOKEN", "TERM"]);
  observed.push("OSC7577_TOKEN, --machine and the launch directory reach the sibling");
  // Without a token nothing about resume reaches the sibling.
  const inline = await terminal(file, ["--machine=" + machine], hostile, launchDir);
  assert.equal(inline.code, 0);
  assert(inline.text.split("\n").includes("STUB args=--machine " + machine), inline.text);
  assert(inline.text.split("\n").includes("STUB token="));
  assert.deepEqual(childKeys(inline.text), ["HOME", "TERM"]);
  observed.push("inline --machine accepted; no token without OSC7577_TOKEN");
  Object.assign(evidence, { childKeys: keys, passwdHomeMatched: true, cwd: launchDir });
  observed.push("proxy, TLS and XDG settings accepted and scrubbed from the sibling");
  observed.push("signed sibling and clean environment");
}

async function checkInvalidFrame(file: string, ui: string): Promise<void> {
  const clean = { TERM: "xterm", HOME: "/untrusted", NO_PROXY: "*" };
  const malformed = await terminal(file, ["--workspace", session], clean);
  const pid = /^STUB invalid (\d+)$/m.exec(malformed.text)?.[1];
  assert(pid, "missing invalid frame marker");
  assert.equal(malformed.code, 1);
  assert.match(malformed.text, /launch or relay failed/);
  assert.throws(() => process.kill(Number(pid), 0), { code: "ESRCH" });
  observed.push("invalid frame terminated blocked sibling and launcher failed");
  command("codesign", ["--remove-signature", ui]);
  const refused = await terminal(file, [], clean);
  assert.equal(refused.code, 1);
  assert.match(refused.text, /launch or relay failed/);
  assert(!refused.text.includes("STUB"));
  observed.push("unsigned sibling refused");
}

async function run(output: string): Promise<void> {
  const bin = mkdtempSync(join(output, "fixture-"));
  const ui = join(bin, "agstui-ui");
  const file = join(bin, "agstui");
  const identities = command("security", ["find-identity", "-v", "-p", "codesigning"]).stdout;
  const identity = /\b([0-9A-F]{40})\s+"Developer ID Application:[^"]*974QD84WVC/.exec(
    identities,
  )?.[1];
  assert(identity, "Developer ID unavailable");
  const release = join(bin, "release");
  mkdirSync(release, { mode: 0o700 });
  const gateway = join(release, "agentstudio-gateway");
  command(
    "cargo",
    cargoArgs([
      "build",
      "--release",
      "--locked",
      "--no-default-features",
      "-p",
      "agentstudio-gateway",
      "--bin",
      "agentstudio-gateway",
      "--example",
      "launcher_policy",
    ]),
  );
  copyFileSync(join(rootTarget, "release/agentstudio-gateway"), gateway);
  const gatewayHash = sign(gateway, identity, "dev.shravansunder.agentstudio-gateway");
  const releaseUi = buildSignedUi(release, identity);
  const launcher = join(release, "agstui");
  const releaseEnv = {
    ...process.env,
    RUSTFLAGS: "-C link-arg=-Wl,-dead_strip_dylibs",
  };
  command("cargo", cargoArgs(["build", "-p", "agstui-launcher", "--release", "--locked"]), {
    env: releaseEnv,
  });
  copyFileSync(join(rootTarget, "release/agstui"), launcher);
  command("strip", ["-x", launcher]);
  const launcherHash = sign(launcher, identity, launcherId);
  await checkBinary(launcher);
  const relay = buildSignedRelay(release, identity);
  const policy = join(release, "launcher-policy");
  copyFileSync(join(rootTarget, "release/examples/launcher_policy"), policy);
  sign(policy, identity, "dev.shravansunder.test.launcher-policy");
  const result = command(policy, [launcher, relay.path, releaseUi.path]);
  assert.match(result.stdout, /release-launcher-accepted relay-and-ui-rejected/);
  evidence.release = {
    gatewayHash,
    uiHash: releaseUi.hash,
    launcherHash,
    relayHash: relay.hash,
    sha512: evidence.sha512,
  };
  observed.push("release LauncherOnly accepts signed agstui and rejects test relay and UI");

  // Keep the PTY controls on a separate launcher beside their instrumented sibling.
  command("cargo", cargoArgs(["build", "--locked", "-p", "local-peer-auth", "--release"]));
  const buildStub = (source: string): void => {
    command(
      "rustc",
      [
        "--edition=2024",
        "--crate-name",
        "fixture_ui",
        "-O",
        "--extern",
        "local_peer_auth=" + join(rootTarget, "release/liblocal_peer_auth.rlib"),
        "-L",
        "dependency=" + join(rootTarget, "release/deps"),
        "-o",
        ui,
        "-",
      ],
      { input: source },
    );
    chmodSync(ui, 0o700);
  };
  buildStub(stub);
  const uiHash = sign(ui, identity, uiId);
  evidence.uiHash = uiHash;
  const target = join(bin, "target");
  // Drop the unused libiconv load command before checking the Mach-O allowlist.
  const env: NodeJS.ProcessEnv = {
    ...process.env,
    CARGO_TARGET_DIR: target,
    RUSTFLAGS: "-C link-arg=-Wl,-dead_strip_dylibs",
  };
  // The launcher compiles in no sibling hash, so one build serves every control.
  command("cargo", cargoArgs(["build", "-p", "agstui-launcher", "--release", "--locked"]), {
    env,
  });
  copyFileSync(join(target, "release", "agstui"), file);
  command("strip", ["-x", file]);
  evidence.cdhash = sign(file, identity, launcherId);
  await checkBinary(file);
  const original = join(bin, "signed-ui");
  copyFileSync(ui, original);
  try {
    await checkLaunch(file);
    buildStub(invalidFrameStub);
    sign(ui, identity, uiId);
    await checkInvalidFrame(file, ui);
    copyFileSync(original, ui);
    // The identity matches for each control. Only its entitlements should deny launch.
    for (const [key, label] of [
      ["com.apple.security.cs.allow-jit", "allow-jit sibling refused before exec"],
      ["com.apple.security.get-task-allow", "get-task-allow sibling refused before exec"],
    ] as const) {
      sign(ui, identity, uiId, key);
      const plist = command("codesign", ["-d", "--entitlements", "-", "--xml", ui]).stdout;
      assert.deepEqual(
        JSON.parse(
          command("plutil", ["-convert", "json", "-o", "-", "-"], { input: plist }).stdout,
        ),
        { [key]: true },
      );
      const entitled = await terminal(file, [], { TERM: "xterm" });
      assert.equal(entitled.code, 1);
      assert.match(entitled.text, /launch or relay failed/);
      assert(!entitled.text.includes("STUB"));
      observed.push(label);
    }
    // A debug-identity sibling never stands in for the release UI.
    copyFileSync(original, ui);
    sign(ui, identity, uiId + ".debug");
    const debugIdentity = await terminal(file, [], { TERM: "xterm" });
    assert.equal(debugIdentity.code, 1);
    assert.match(debugIdentity.text, /launch or relay failed/);
    assert(!debugIdentity.text.includes("STUB"));
    observed.push("sibling signed under the debug identifier refused");
    // Option A: no CDHash pin. Another Team-signed build under the exact identifier,
    // with hardened runtime and no entitlements, is trusted.
    buildStub(stub.replace("STUB cwd", "STUB other"));
    const rebuiltHash = sign(ui, identity, uiId);
    assert.notEqual(rebuiltHash, uiHash);
    const rebuilt = await terminal(file, ["--session", session], { TERM: "xterm" });
    assert.equal(rebuilt.code, 0);
    assert.match(rebuilt.text, /STUB other=\//);
    observed.push("rebuilt Team-signed UI with the exact identifier accepted without a pin");
  } finally {
    copyFileSync(original, ui);
    command("codesign", ["--verify", "--strict", ui]);
  }
  const tests = command(
    "cargo",
    cargoArgs([
      "nextest",
      "run",
      "-p",
      "local-peer-auth",
      "-p",
      "agstui-launcher",
      "--locked",
      "--color",
      "never",
      "--no-tests",
      "fail",
    ]),
    { env: { ...process.env, NEXTEST_HIDE_PROGRESS_BAR: "1" } },
  );
  const log = tests.stdout + tests.stderr;
  writeFileSync(join(output, "signed-tests.log"), log, { mode: 0o600 });
  for (const test of [
    "token_layout_matches_lib_bsm_with_distinct_ids",
    "signed_peer_matches_disk_and_pin",
    "ad_hoc_peer_receives_no_bytes",
    "unlisted_entitlement_refused_on_disk_and_live",
    "both_uids_must_match_the_effective_user",
    "generated_relay_histories_match_the_stream_model",
    "released_ids_still_require_valid_lengths",
    "rust_fd3_client_survives_crossed_frames_then_rejects_future_id",
    "ninth_open_kills_child_and_closes_eight_sockets",
    "unverified_open_cannot_forward_queued_data",
  ]) {
    assert(
      log.split("\n").some((line): boolean => line.includes("PASS") && line.trim().endsWith(test)),
      test,
    );
    observed.push(test);
  }
  evidence.peerControl = "ad-hoc nc without Team identity on isolated UnixListener";
}

const [flag, output, ...extra] = process.argv.slice(2);
assert(
  (flag === "--output" || flag === "--out") && output && isAbsolute(output) && !extra.length,
  "usage: --out <new absolute directory>",
);
mkdirSync(output, { mode: 0o700 });
try {
  await run(output);
  evidence.passed = true;
} catch (error) {
  evidence.passed = false;
  evidence.error = error instanceof Error ? error.message : "verification failed";
  process.exitCode = 1;
} finally {
  writeFileSync(join(output, "receipt.json"), JSON.stringify(evidence, null, 2) + "\n", {
    mode: 0o600,
  });
  console.log(JSON.stringify(evidence));
}
