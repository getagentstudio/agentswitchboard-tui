#!/usr/bin/env bun
// Drive the Slice 3 daily commands and /btw on the signed native UI, one fresh gateway and
// UI per grid, and keep one PNG for each of the 14 states at each grid.
import assert from "node:assert/strict";
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  realpathSync,
  rmdirSync,
  writeFileSync,
} from "node:fs";
import { isAbsolute, join } from "node:path";
import { parseArgs } from "node:util";
import { startProcess, until, verifyDigest, verifySocket } from "./fixture-terminal.ts";
import { buildSignedRelay, buildSignedUi, command } from "./launcher-artifacts.ts";
import { chromePath } from "./native-journey-options.ts";
import {
  buildFixtureGateway,
  ManagedProcessGroup,
  pinArtifact,
  type SignedArtifact,
} from "./native-tui-harness.ts";
import { CommandDriver, commandStates, type StepFailure } from "./slice3-command-driver.ts";
import { buildCommandFixture, driveCommandJourneys } from "./slice3-command-journeys.ts";
import { findDeveloperIdHash } from "./stage1-signing.ts";
import { ManagedPty } from "./wterm-pty-session.ts";
import { installedWtermVersions, parseGridDimensions } from "./wterm-terminal-core.ts";

const commandGrids = ["120x36", "80x30", "76x30", "48x24"] as const;
type CommandGrid = (typeof commandGrids)[number];

// Ctrl+Y would otherwise replace the clipboard of whoever runs this.
const denyPasteboard =
  '(version 1)(allow default)(deny mach-lookup (global-name "com.apple.pasteboard.1"))';

const usage = `Usage: bun run scripts/verification/tui/verify-slice3-commands-wterm.ts --out <new-absolute-dir>
       [--grid ${commandGrids.join("|")}]...

Captures ${commandStates.length} states at each grid (default: all ${commandGrids.length} grids) as
captures/<sha12>-<state>-<cols>x<rows>.png and writes receipt.json. A failed step is recorded and
the run continues, then exits 1. Needs macOS, Chrome (or CHROME_BIN), Bun, @wterm 0.6.1, Rust, mbx
or cargo gc, a Developer ID Application identity for team 974QD84WVC and OPENTUI_LIB_DIR.
Uses a private fixture gateway and home. The UI cannot reach the macOS pasteboard.`;

interface Artifacts {
  readonly ui: SignedArtifact;
  readonly relay: SignedArtifact;
  readonly gateway: SignedArtifact;
}

interface DrivenGrid {
  readonly grid: CommandGrid;
  readonly driver?: CommandDriver;
  readonly errors: readonly string[];
}

interface GridResult {
  readonly grid: CommandGrid;
  readonly completed: readonly string[];
  readonly failures: readonly StepFailure[];
  readonly captures: readonly string[];
  readonly errors: readonly string[];
}

interface RunContext {
  readonly root: string;
  readonly sourceHead: string;
  readonly chrome: string;
  readonly fixture: string;
  readonly artifacts: Artifacts;
}

function saveJson(path: string, data: unknown): void {
  writeFileSync(path, JSON.stringify(data, null, 2) + "\n", { mode: 0o600, flag: "wx" });
}

function terminalFlags({ inputFlags, outputFlags, localFlags, controlFlags }: Bun.Terminal) {
  return [inputFlags, outputFlags, localFlags, controlFlags];
}

/** Product files must match HEAD, or the SHA in every file name is false. */
function assertProductClean(): void {
  const changed = command("git", [
    "status",
    "--porcelain",
    "--",
    "crates",
    "ui-rs",
    "vendors",
    "Cargo.toml",
    "Cargo.lock",
  ]).stdout.trim();
  assert.equal(changed, "", "product files differ from HEAD");
}

async function exitCleanly(driver: CommandDriver, flags: readonly number[]): Promise<void> {
  const { pty } = driver.context;
  driver.send("C-c");
  const started = performance.now();
  let repeated = false;
  await until("Ctrl+C exit", (): true | undefined => {
    if (pty.proc.exitCode !== null || pty.proc.signalCode !== null) return true;
    if (!repeated && performance.now() - started > 500) {
      repeated = true;
      driver.send("C-c");
    }
    return undefined;
  });
  assert.equal(await pty.exitReceipt, 0, "native UI exit");
  assert.equal(pty.core?.usingAltScreen(), false, "alternate screen not restored");
  assert.deepEqual(terminalFlags(pty.pty), flags, "terminal flags changed");
}

async function driveGrid(context: RunContext, grid: CommandGrid): Promise<DrivenGrid> {
  const { root, sourceHead, chrome, fixture, artifacts } = context;
  const evidence = join(root, grid);
  const home = join(evidence, "home");
  mkdirSync(home, { recursive: true, mode: 0o700 });
  const log = join(evidence, "gateway.log");
  // The evidence path can exceed Darwin's Unix socket path limit.
  const socketDirectory = mkdtempSync("/tmp/wterm-");
  const socket = join(socketDirectory, "gateway.sock");
  const group = new ManagedProcessGroup(socket);
  const errors: string[] = [];
  let pty: ManagedPty | undefined;
  let driver: CommandDriver | undefined;
  try {
    const gateway = group.track(
      startProcess(
        artifacts.gateway,
        [
          "--fixture-socket",
          socket,
          "--fixture-file",
          fixture,
          "--endpoint-scope",
          "--daily-use-fixture",
        ],
        log,
      ),
    );
    await until("fixture gateway ready", (): true | undefined => {
      assert(gateway.exitCode === null && gateway.signalCode === null, "gateway exited early");
      return readFileSync(log, "utf8").includes(`gateway-ready socket=${socket}`)
        ? true
        : undefined;
    });
    verifySocket(socket);
    const { ui, relay } = artifacts;
    pty = new ManagedPty({
      argv: ["/usr/bin/sandbox-exec", "-p", denyPasteboard, relay.path, socket, ui.path, home],
      env: { HOME: home, TMPDIR: home, PATH: "/usr/bin:/bin", TERM: "xterm-256color" },
      initial: parseGridDimensions(grid),
      exitFile: join(evidence, "relay.exit"),
    });
    const flags = terminalFlags(pty.pty);
    const proc = group.track(pty.proc);
    await until("native UI process", () => group.trackUi(proc));
    await pty.corePromise;
    driver = new CommandDriver({
      pty,
      grid: pty.initial,
      gateway,
      log,
      evidence,
      captures: join(root, "captures"),
      chrome,
      sourceHead,
      binarySha512: ui.sha512,
    });
    await driveCommandJourneys(driver);
    await exitCleanly(driver, flags);
  } catch (error) {
    errors.push(String(error));
  }
  if (pty) writeFileSync(join(evidence, "session.ansi"), pty.rawBytes(), { mode: 0o600 });
  try {
    await group.teardownAll();
    rmdirSync(socketDirectory);
  } catch (error) {
    errors.push(String(error));
  } finally {
    pty?.stop();
  }
  if (group.survivingPids().length || existsSync(socket))
    errors.push("process or socket survived teardown");
  if (existsSync(join(home, ".cache/agentswitchboard-tui"))) errors.push("profile created");
  return { grid, driver, errors };
}

async function renderGrid({ grid, driver, errors }: DrivenGrid): Promise<GridResult> {
  const renderErrors: string[] = [];
  try {
    await driver?.renderCaptures();
  } catch (error) {
    renderErrors.push(String(error));
  }
  return {
    grid,
    completed: driver?.completed ?? [],
    failures: driver?.failures ?? [],
    captures: driver?.captured ?? [],
    errors: [...errors, ...renderErrors],
  };
}

async function drive(root: string, grids: readonly CommandGrid[]): Promise<void> {
  assertProductClean();
  const sourceHead = command("git", ["rev-parse", "HEAD"]).stdout.trim();
  const chrome = chromePath({
    kind: "run",
    out: root,
    mode: "grids",
    idleSeconds: 0,
    screenshots: "required",
  });
  assert(chrome, "Chrome required");
  const versions = installedWtermVersions();
  const identity = findDeveloperIdHash();
  assert(identity, "Developer ID Application 974QD84WVC required");
  const artifacts: Artifacts = {
    ui: pinArtifact(buildSignedUi(root, identity)),
    relay: pinArtifact(buildSignedRelay(root, identity)),
    gateway: buildFixtureGateway(root, identity),
  };
  const fixture = join(root, "command-fixture.json");
  saveJson(fixture, buildCommandFixture());
  const context = { root, sourceHead, chrome, fixture, artifacts };
  // Rendering replays whole sessions, so it waits until no grid is being timed.
  const driven = await Promise.all(grids.map((grid) => driveGrid(context, grid)));
  const results = await Promise.all(driven.map(renderGrid));
  for (const { grid, captures } of results)
    console.log(`${grid}: ${captures.length}/${commandStates.length} cells`);
  const errors: string[] = [];
  for (const binary of Object.values(artifacts)) {
    try {
      await verifyDigest(binary);
    } catch (error) {
      errors.push(`${binary.path} ${String(error)}`);
    }
  }
  if (command("git", ["rev-parse", "HEAD"]).stdout.trim() !== sourceHead)
    errors.push("HEAD changed");
  const captured = new Set(results.flatMap(({ captures }) => captures));
  const missing = grids.flatMap((grid) =>
    commandStates
      .map((state) => `${sourceHead.slice(0, 12)}-${state}-${grid}.png`)
      .filter((cell) => !captured.has(cell)),
  );
  const failed =
    errors.length + missing.length > 0 ||
    results.some((result) => result.failures.length + result.errors.length > 0);
  saveJson(join(root, "receipt.json"), {
    verdict: failed ? "FAIL" : "PASS",
    scope: grids.length === commandGrids.length ? "all grids" : "subset",
    sourceHead,
    versions,
    artifacts,
    pasteboard: "denied to the UI, copied text read from OSC 52",
    cells: { captured: captured.size, expected: grids.length * commandStates.length, missing },
    results,
    errors,
  });
  for (const { grid, failures, errors: gridErrors } of results) {
    for (const { step, states, error } of failures)
      console.error(`FAIL ${grid} ${step} [${states.join(", ")}] ${error}`);
    for (const error of gridErrors) console.error(`FAIL ${grid} ${error}`);
  }
  for (const error of errors) console.error(`FAIL ${error}`);
  console.log(`${failed ? "FAIL" : "PASS"} Slice 3 command journeys`, root);
  if (failed) process.exitCode = 1;
}

if (import.meta.main) {
  const { values } = parseArgs({
    options: {
      help: { type: "boolean" },
      out: { type: "string" },
      grid: { type: "string", multiple: true },
    },
  });
  if (values.help) console.log(usage);
  else {
    const { out } = values;
    assert(out && isAbsolute(out), "provide one absolute --out directory");
    const grids = commandGrids.filter((grid) => !values.grid || values.grid.includes(grid));
    assert(
      (values.grid ?? []).every((name) => commandGrids.some((grid) => grid === name)),
      "unknown --grid",
    );
    mkdirSync(out, { mode: 0o700 });
    await drive(realpathSync(out), grids);
  }
}
