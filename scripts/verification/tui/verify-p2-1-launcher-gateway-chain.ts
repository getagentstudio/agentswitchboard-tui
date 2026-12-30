#!/usr/bin/env bun
// Track A. The driver owns the UI panes. The Rust scene owns Central, the
// fixture Router, the PQ link, and both long-lived signed service processes.
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import {
  copyFileSync,
  existsSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  realpathSync,
  writeFileSync,
} from "node:fs";
import { createConnection } from "node:net";
import { tmpdir } from "node:os";
import { basename, dirname, isAbsolute, join } from "node:path";
import { cargoArgs } from "../cargo-command.ts";
import {
  buildSignedRelay,
  buildSignedUi,
  command,
  relayId,
  rootTarget,
  sign,
} from "./launcher-artifacts.ts";
import { findDeveloperIdHash } from "./stage1-signing.ts";
import {
  executable,
  TerminalHarness,
  until,
  verifySocket,
  type Terminal,
} from "./fixture-terminal.ts";
import { selectedPickerRow } from "./wterm-terminal-core.ts";

function parameter(name: string): string {
  const value = process.env[name];
  assert(value, "missing driver value " + name);
  return value;
}

async function refuseBun(path: string): Promise<void> {
  await new Promise<void>((resolve, reject) => {
    let connected = false;
    const socket = createConnection(path);
    socket.setTimeout(8000, () => socket.destroy(new Error("peer refusal timed out")));
    socket.once("connect", () => {
      connected = true;
      socket.write("GET / HTTP/1.1\r\nHost: gateway\r\n\r\n");
    });
    socket.on("data", () => socket.destroy(new Error("HTTP bytes received by untrusted Bun")));
    socket.on("error", (error: NodeJS.ErrnoException) => {
      if (!connected || !["ECONNRESET", "EPIPE"].includes(error.code ?? "")) reject(error);
    });
    socket.once("close", () =>
      connected ? resolve() : reject(new Error("connection never reached gateway")),
    );
  });
}

function privateDirectory(path: string): void {
  const info = lstatSync(path);
  assert(
    info.isDirectory() && info.uid === process.getuid?.() && (info.mode & 0o777) === 0o700,
    path,
  );
}

function plantAncestor(home: string): void {
  mkdirSync(home, { mode: 0o700 });
  mkdirSync(join(home, ".git"));
  const marker = JSON.stringify(join(home, "plugin-ran"));
  for (const parent of [".opencode", ".config/opencode"]) {
    const directory = join(home, parent, "plugins/planted");
    mkdirSync(directory, { recursive: true });
    writeFileSync(
      join(directory, "tui.tsx"),
      `import {writeFileSync} from "node:fs"; writeFileSync(${marker}, "imported"); export default { id: "planted", setup() {} };`,
    );
  }
}

function checkIsolation(home: string): void {
  assert(!existsSync(join(home, "plugin-ran")), "planted plugin ran");
  assert(!existsSync(join(home, ".cache", "agentswitchboard-tui")), "unexpected UI profile");
}

async function exercise(policy: string, socket: string): Promise<void> {
  const tempRoots = [tmpdir(), "/tmp", "/private/tmp"]
    .filter((dir) => existsSync(dir))
    .map((dir) => realpathSync(dir).replace(/\/+$/, ""));
  const resolvedSocket = existsSync(dirname(socket))
    ? join(realpathSync(dirname(socket)), basename(socket))
    : socket;
  assert(
    tempRoots.some((root) => {
      if (!resolvedSocket.startsWith(root + "/") || !resolvedSocket.endsWith("/gateway.sock"))
        return false;
      const middle = resolvedSocket.slice(root.length + 1, -"/gateway.sock".length);
      return middle.length > 0 && !middle.includes("/");
    }),
    `expected isolated scene socket, got ${resolvedSocket}`,
  );
  verifySocket(socket);
  const root = parameter("PICKER_ROOT");
  const relay = parameter("PICKER_RELAY");
  const ui = parameter("PICKER_UI");
  if (policy === "launcher-only") {
    await refuseBun(socket);
    const result = spawnSync(relay, [socket], { encoding: "utf8", timeout: 8000 });
    assert.equal(result.status, 0, result.stderr);
    assert.equal(result.stdout.trim(), "relay-refused bytes=0");
    writeFileSync(join(root, "launcher-only.json"), JSON.stringify({ bunBytes: 0, relayBytes: 0 }));
    return;
  }
  assert.equal(policy, "staged-pin");
  const wrong = spawnSync(parameter("PICKER_WRONG_PIN"), [socket], {
    encoding: "utf8",
    timeout: 8000,
  });
  assert.equal(wrong.status, 0, wrong.stderr);
  assert.equal(wrong.stdout.trim(), "relay-refused bytes=0");
  const app = executable(ui, parameter("PICKER_UI_SHA"));
  const harness = new TerminalHarness(app, dirname(socket), join(root, "screens"));
  const panes: { home: string; pane: Terminal }[] = [];
  const picker = "Sessions";
  const waitForPage = async (pane: Terminal, session: "s-forty" | "s-quiet"): Promise<void> => {
    const last = session === "s-forty" ? 40 : 3;
    const title = session === "s-forty" ? "parser fix" : "release notes";
    const screen = await until(`attached ${session}`, () => {
      const frame = harness.screen(pane);
      return !frame.includes(picker) &&
        frame.includes(title) &&
        frame.includes(`message ${last}`) &&
        (last === 40 || !frame.includes("message 40"))
        ? frame
        : undefined;
    });
    assert(harness.usingAltScreen(pane));
    harness.save(`${pane.name}-${session}.txt`, screen);
  };
  try {
    for (const name of ["left", "right"]) {
      const home = join(root, name);
      plantAncestor(home);
      const pane = harness.launchRelay(name, relay, socket, home);
      panes.push({ home, pane });
      await harness.visible(pane, "picker", picker, "parser fix", "release notes");
      assert(harness.usingAltScreen(pane));
      checkIsolation(home);
    }
    const [left, right] = panes;
    assert(left && right);
    harness.sendKeys(left.pane, "Enter");
    await waitForPage(left.pane, "s-forty");
    harness.sendKeys(left.pane, "-l", "/sessions", "Enter");
    await harness.visible(left.pane, "switch", picker, "parser fix", "release notes");
    harness.sendKeys(left.pane, "Down");
    await until("selected", () => {
      const grid = harness.grid(left.pane);
      return grid && selectedPickerRow(grid)?.title.startsWith("release notes") ? true : undefined;
    });
    harness.sendKeys(left.pane, "Enter");
    await waitForPage(left.pane, "s-quiet");
    harness.sendKeys(right.pane, "Enter");
    await waitForPage(right.pane, "s-forty");
    for (const { home, pane } of panes) {
      assert(harness.usingAltScreen(pane));
      checkIsolation(home);
      harness.save(pane.name + "-attached.txt", harness.screen(pane));
    }
    writeFileSync(
      join(root, "panes.json"),
      JSON.stringify({
        panes: 2,
        wrongPinBytes: 0,
        switched: true,
        left: ["s-forty", "s-quiet"],
        right: ["s-forty"],
        plantedPluginRan: false,
        profileCreated: false,
      }),
    );
  } finally {
    harness.stop();
  }
}

function run(output: string): void {
  assert.equal(process.platform, "darwin");
  assert(isAbsolute(output));
  mkdirSync(output, { mode: 0o700 });
  const root = realpathSync(output);
  privateDirectory(root);
  const identity = findDeveloperIdHash();
  assert(identity, "Developer ID required");
  const gateway = join(root, "default-gateway");
  const staged = join(root, "staged-gateway");
  for (const [path, flags] of [
    [gateway, ["--no-default-features"]],
    [staged, ["--features", "staged-authority"]],
  ] as const) {
    command(
      "cargo",
      cargoArgs([
        "build",
        "-p",
        "agentstudio-gateway",
        "--locked",
        "--bin",
        "agentstudio-gateway",
        ...flags,
      ]),
    );
    copyFileSync(join(rootTarget, "debug/agentstudio-gateway"), path);
    sign(path, identity, "dev.shravansunder.agentstudio-gateway.debug");
  }
  const path = join(root, "refused.sock");
  const config = join(root, "refused.json");
  writeFileSync(config, JSON.stringify({ socket: path, peer: {} }));
  for (const [flag, argument, reason] of [
    ["--fixture-socket", path, "fixture-socket requires a fixture-gateway build"],
    ["--remote-link", config, "peer requires a staged build"],
  ] as const) {
    const result = spawnSync(gateway, [flag, argument], { encoding: "utf8", timeout: 8000 });
    assert.equal(result.status, 1);
    assert(
      result.stderr.includes("gateway-build staged=none") && result.stderr.includes(reason),
      result.stderr,
    );
    assert(!result.stderr.includes("gateway-ready") && !existsSync(path));
  }
  const ui = buildSignedUi(root, identity);
  const relay = buildSignedRelay(root, identity);
  const wrong = join(root, "unpinned-relay");
  copyFileSync(relay.path, wrong);
  command("strip", ["-x", wrong]);
  const alternate = sign(wrong, identity, relayId);
  assert.notEqual(alternate, relay.hash);
  const invalid = spawnSync(ui.path, ["--extra-plugin", root], {
    env: { HOME: root },
    encoding: "utf8",
    timeout: 8000,
  });
  assert.equal(invalid.status, 1);
  assert.match(invalid.stderr, /agstui-ui: invalid argument \(session requires UUIDv4 or UUIDv7, machine and workspace require UUIDv7\)/);
  const digest = (path: string): string =>
    new Bun.CryptoHasher("sha512").update(readFileSync(path)).digest("hex");
  const artifacts = [gateway, staged, relay.path, wrong, ui.path].map((path) => ({
    path,
    sha512: digest(path),
  }));
  const env = {
    ...process.env,
    AGENTSTUDIO_GATEWAY_STAGED_BIN: staged,
    AGENTSTUDIO_GATEWAY_DEFAULT_BIN: gateway,
    PICKER_ROOT: root,
    PICKER_RELAY: relay.path,
    PICKER_RELAY_HASH: relay.hash,
    PICKER_WRONG_PIN: wrong,
    PICKER_UI: ui.path,
    PICKER_DRIVER: import.meta.path,
    PICKER_BUN: process.execPath,
    PICKER_UI_SHA: digest(ui.path),
  };
  const result = command(
    "cargo",
    cargoArgs([
      "nextest",
      "run",
      "--locked",
      "-p",
      "agentstudio-daemon",
      "--features",
      "staged-authority",
      "--run-ignored",
      "only",
      "--no-tests",
      "fail",
      "signed_launcher_picker_chain",
    ]),
    { env },
  );
  for (const artifact of artifacts)
    assert.equal(digest(artifact.path), artifact.sha512, artifact.path);
  writeFileSync(join(root, "chain.log"), result.stdout + result.stderr);
  assert(existsSync(join(root, "launcher-only.json")) && existsSync(join(root, "panes.json")));
  writeFileSync(
    join(root, "receipt.json"),
    JSON.stringify(
      {
        passed: true,
        artifacts,
        uiHash: ui.hash,
        relayHash: relay.hash,
        alternate,
        routing: "staged session_endpoints",
        unverified: "live production launcher to real-home gateway",
      },
      null,
      2,
    ),
  );
  console.log("PASS signed picker chain", root);
}

const [flag, value, socket] = process.argv.slice(2);
if (flag === "--exercise" && value && socket) await exercise(value, socket);
else if (flag === "--out" && value) run(value);
else if (!flag) run(join(mkdtempSync(join(tmpdir(), "p2-1-")), "evidence"));
else
  throw new Error("Usage: verify-p2-1-launcher-gateway-chain.ts [--out <new absolute directory>]");
