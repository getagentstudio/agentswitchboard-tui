#!/usr/bin/env bun
import { spawnSync } from "node:child_process";
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { isAbsolute, join } from "node:path";
import { isDeepStrictEqual, parseArgs } from "node:util";
import { Effect } from "#gateway/effect-runtime";
import { createGatewayClient } from "#gateway/transport/gateway-client";
import {
  appTrace,
  completeLines,
  executable,
  must,
  startProcess,
  stopProcess,
  TerminalHarness,
  until,
  verifyDigest,
  verifySocket,
  type Executable,
} from "./fixture-terminal.ts";
import { assertV4WatchCountAndClose } from "./fixture-receipts.ts";
import { isBlockedEffectMutantError } from "./mutant-error-oracle.ts";
import {
  expandAndVerifyRecordedToolRows,
  runCompiledV1UnsafeIntAndV4LimitChecks,
} from "./v1-v4-compiled-checks.ts";
import { runCompiledV10AndV11Schedules } from "./v10-v11-compiled-schedules.ts";
import {
  allocateRuntimeDir,
  runCompiledV12ScriptedFaultSchedules,
} from "./v12-compiled-schedules.ts";
import { runCompiledV12SilentAndOrderSchedule } from "./v12-silent-and-order-schedule.ts";
import { runCompiledV14Journey, runCompiledV7Journey } from "./v7-v14-compiled-journeys.ts";
import { runCompiledV14StaleOpen, runCompiledV7GroupedShortPage } from "./v7-v14-compiled-boundaries.ts";
import { runCompiledV14RefreshRace, runCompiledV7CancelAndReload } from "./v7-v14-compiled-cancellation.ts";
import { runCompiledWrongBuilds } from "./v7-v14-compiled-wrong-builds.ts";

const usage = [
  "Usage: bun scripts/verification/tui/verify-stage1-local-gateway.ts",
  "  [--app <absolute agstui> --app-sha256 <hex>]",
  "  [--gateway <absolute agentstudio-gateway> --gateway-sha256 <hex>]",
  "  [--output <absolute receipt directory>]",
  "  [--no-sign]",
  "  [--mode stage1|v7|v14|all]",
  "Compiles (when omitted), signs with Developer ID 974QD84WVC by default, and runs Stage 1 V1/V4/V10/V11/V12",
  "checks (mode stage1, the default), the Stage 2 V7 paging journey (v7), the V14 search journey (v14), or all.",
  "Without --no-sign the run is signed-binary qualified: it refuses to build without the 974QD84WVC identity",
  "and refuses pre-supplied binaries not validly signed by that team. --no-sign runs are labelled unqualified.",
].join("\n");

const developerIdTeam = "974QD84WVC";

const modes = ["stage1", "v7", "v14", "all"] as const;
type Mode = (typeof modes)[number];

function parseMode(value: string | undefined): Mode {
  const mode = modes.find((candidate) => candidate === (value ?? "stage1"));
  if (!mode) throw new Error(`--mode must be one of ${modes.join(", ")}`);
  return mode;
}

const repoRoot = join(import.meta.dirname, "../../..");

const target = {
  endpoint: { serviceId: "00000000-0000-4000-8000-000000000001", endpointId: "claude-local" },
  sessionId: "ses_fixture",
};

async function sha256File(path: string): Promise<string> {
  const hash = new Bun.CryptoHasher("sha256");
  for await (const chunk of Bun.file(path).stream()) hash.update(chunk);
  return hash.digest("hex");
}

function findDeveloperIdHash(): string | undefined {
  const result = spawnSync("security", ["find-identity", "-v", "-p", "codesigning"], {
    encoding: "utf8",
  });
  if (result.status !== 0) return undefined;
  const match = /\b([0-9A-F]{40})\s+"Developer ID Application:[^"]*974QD84WVC/.exec(result.stdout);
  return match?.[1];
}

/** How one executable in this run is signed; `qualifiedSigned` is true only for a verified team signature. */
interface SigningRecord {
  readonly qualifiedSigned: boolean;
  readonly summary: string;
  readonly identifier?: string;
  readonly teamIdentifier?: string;
  readonly codesignDetails: string;
}

/** Verify the executable's signature and require the Developer ID team (and identifier, when given). */
function requireQualifiedSignature(path: string, expectedIdentifier?: string): SigningRecord {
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

function unqualifiedRun(what: string): SigningRecord {
  return {
    qualifiedSigned: false,
    summary: `UNSIGNED ${what} (--no-sign: not a signed-binary qualification)`,
    codesignDetails: "skipped (--no-sign)",
  };
}

function signBinary(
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
  const plist = identifier === "dev.shravansunder.agstui.debug" ? `${path}.entitlements.plist` : undefined;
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

function presuppliedSigning(path: string, noSign: boolean): SigningRecord {
  return noSign ? unqualifiedRun("pre-supplied binary") : requireQualifiedSignature(path);
}

async function resolveOrBuildBinaries(
  values: {
    readonly app?: string;
    readonly "app-sha256"?: string;
    readonly gateway?: string;
    readonly "gateway-sha256"?: string;
    readonly "no-sign"?: boolean;
  },
  workDir: string,
): Promise<{
  readonly app: Executable;
  readonly gateway: Executable;
  readonly appSigning: SigningRecord;
  readonly gatewaySigning: SigningRecord;
}> {
  const noSign = Boolean(values["no-sign"]);
  const identity = noSign ? undefined : findDeveloperIdHash();
  let app: Executable;
  let appSigning: SigningRecord;
  if (values.app && values["app-sha256"]) {
    app = executable(values.app, values["app-sha256"]);
    await verifyDigest(app);
    appSigning = presuppliedSigning(app.path, noSign);
  } else {
    const appPath = join(workDir, "agstui-stage1");
    const args = ["apps/agentswitchboard-tui/build.ts", appPath];
    if (!noSign && identity !== undefined) args.push("--sign-dylib-identity", identity);
    const built = spawnSync("bun", args, {
      cwd: repoRoot,
      encoding: "utf8",
    });
    must(built.status === 0, `Failed to compile agstui: ${built.stderr}`);
    appSigning = signBinary(appPath, "dev.shravansunder.agstui.debug", identity, noSign);
    app = executable(appPath, await sha256File(appPath));
  }

  let gateway: Executable;
  let gatewaySigning: SigningRecord;
  if (values.gateway && values["gateway-sha256"]) {
    gateway = executable(values.gateway, values["gateway-sha256"]);
    await verifyDigest(gateway);
    gatewaySigning = presuppliedSigning(gateway.path, noSign);
  } else {
    const built = spawnSync("cargo", ["gc", "build", "-p", "agentstudio-gateway"], {
      cwd: repoRoot,
      encoding: "utf8",
    });
    must(built.status === 0, `Failed to build agentstudio-gateway: ${built.stderr}`);
    const builtGwPath = join(repoRoot, "target/debug/agentstudio-gateway");
    const gwPath = join(workDir, "agentstudio-gateway");
    copyFileSync(builtGwPath, gwPath);
    gatewaySigning = signBinary(
      gwPath,
      "dev.shravansunder.agentstudio-gateway.debug",
      identity,
      noSign,
    );
    gateway = executable(gwPath, await sha256File(gwPath));
  }

  return { app, gateway, appSigning, gatewaySigning };
}

async function runCompiledRecordedTurnsAndPlugins(
  app: Executable,
  gateway: Executable,
  outputDir: string,
): Promise<{ readonly outcomes: readonly string[]; readonly mutantErrorSample: Record<string, unknown> }> {
  const outcomes: string[] = [];
  const temporary = allocateRuntimeDir(outputDir, "s1p-");
  const evidence = join(outputDir, "compiled-stage1");
  let terminal: TerminalHarness | undefined;
  let gwProcess: Bun.Subprocess | undefined;
  let mutantErrorSample: Record<string, unknown> = {};

  try {
    terminal = new TerminalHarness(app, temporary, evidence);
    const socket = join(temporary, "gw.sock");
    const gatewayLog = join(evidence, "gateway.log");
    gwProcess = startProcess(
      gateway,
      ["--fixture-socket", socket, "--recorded-turns"],
      gatewayLog,
    );
    await until("Stage 1 local gateway ready", (): true | undefined =>
      completeLines(gatewayLog).includes(`gateway-ready socket=${socket}`) ? true : undefined,
    );
    verifySocket(socket);
    terminal.verifyImage(gwProcess.pid, gateway);

    // V4: Verify byte-for-byte framing & mid-history cancellation directly on the same real gateway (F6).
    const recordedRaw = readFileSync(
      join(
        repoRoot,
        "crates/agentstudio-gateway-contract/contract/router-read-contract/recorded-turns.json",
      ),
      "utf8",
    );
    const recordedParsed: unknown = JSON.parse(recordedRaw);
    const recordedTurns: readonly { readonly item: unknown }[] =
      typeof recordedParsed === "object" &&
      recordedParsed !== null &&
      "turns" in recordedParsed &&
      Array.isArray(recordedParsed.turns)
        ? recordedParsed.turns
        : [];
    const gwClient = createGatewayClient({ socketPath: socket, platformFetch: fetch });
    const closesBeforeV4 = completeLines(gatewayLog).filter((line) =>
      line.startsWith("fixture-observe-close "),
    );
    const v4Abort = new AbortController();
    const v4Frames = await Effect.runPromise(gwClient.observe(target, v4Abort.signal));
    let v4Count = 0;
    try {
      for await (const frame of v4Frames) {
        if (frame.kind === "history" && frame.record.event.kind === "sessionItem") {
          const expectedCompact = JSON.stringify(recordedTurns[v4Count]?.item);
          must(
            isDeepStrictEqual(frame.record.event.item, recordedTurns[v4Count]?.item) &&
              frame.rawData.includes(expectedCompact),
            `V4 byte/value mismatch at frame ${v4Count}`,
          );
          v4Count += 1;
          if (v4Count === 3) break;
        }
      }
    } finally {
      v4Abort.abort();
    }
    const closesAfterV4 = await until(
      "V4 mid-history observe close logged for this watch",
      (): readonly string[] | undefined => {
        const current = completeLines(gatewayLog).filter((line) =>
          line.startsWith("fixture-observe-close "),
        );
        return current.length > closesBeforeV4.length ? current : undefined;
      },
    );
    const v4CloseLine = assertV4WatchCountAndClose({
      observedItems: v4Count,
      expectedItems: 3,
      closeLinesBefore: closesBeforeV4,
      closeLinesAfter: closesAfterV4,
    });
    outcomes.push(
      `V4: 1-item-per-frame equality (3/3 items verified) + mid-history cancellation retired gateway source (${v4CloseLine})`,
    );

    // V1 + V10 + V11: Launch signed compiled agstui with unchanged config & waitingApproval status line.
    const pane = terminal.launch("stage1", socket, ["--approval-status", "waitingApproval"]);
    const screen = await terminal.visible(
      pane,
      "recorded-turns-and-plugin",
      "Claude finished running gateway tests.",
      "Cursor applied both file changes and updated the plan.",
      "[•] Confirm publication gate",
      "future_provider_card Fallback row for newer item kind",
      "Antigravity verified subagent and raw numeric payloads.",
      "Link: connected",
      "waiting for an approval;",
      "answer it in Central",
    );
    terminal.verifyRunning(pane);

    const gwLines = completeLines(gatewayLog);
    must(
      gwLines.some((line) => line.includes("gateway-dispatch tool=session_read_page")),
      "V10 failed: page request did not reach real local gateway",
    );
    const baselineTrace = appTrace(pane);
    must(
      baselineTrace.some((event) => event.kind === "plugin-rpc" && event.method === "status"),
      "V11 failed: compiled app did not invoke Switchboard plugin status RPC",
    );
    // F5 Clean Baseline Control: zero mutant or blocked-module-import errors during normal startup!
    must(
      !baselineTrace.some(
        (event) =>
          event.kind === "tui-error" &&
          (JSON.stringify(event).includes("Cannot find module") ||
            JSON.stringify(event).includes("mutant-effect-plugin")),
      ),
      `F5 baseline control failed: unexpected plugin import error in clean run: ${JSON.stringify(baselineTrace)}`,
    );
    must(
      !screen.includes("Allow once") && !screen.includes("Always allow"),
      "R28/V11 failed: OpenCode interactive permission prompt must not appear in M3",
    );
    // V1 (Opus F2): Expand tool rows on compiled screen and read shell command, output, exit code, and 2-file patch diffs!
    await expandAndVerifyRecordedToolRows(terminal, pane);
    outcomes.push(
      "V1+V10: compiled agstui renders recorded turns + expanded shell/patch/custom tool rows via real local gateway session_read_page",
    );

    // V11: Open global palette (Ctrl+P), search "Switchboard", open our M3 plugin status/search-shell page!
    terminal.sendKeys(pane, "C-p");
    await Bun.sleep(250);
    terminal.sendKeys(pane, "-l", "Switchboard");
    await terminal.visible(pane, "palette-switchboard", "Switchboard: Status & Search");
    terminal.sendKeys(pane, "Enter");
    await terminal.visible(
      pane,
      "plugin-page",
      "Switchboard Stage 1 Status & Search Shell",
      "Stage 2 Router search lands in gw/DEL-07",
    );
    outcomes.push(
      "V11: global palette opens real M3 plugin status/search-shell page in compiled app",
    );

    // Return to session & verify link drop keeps screen SSE alive and updates status line to lost.
    terminal.sendKeys(pane, "Escape");
    await Bun.sleep(150);
    await stopProcess(gwProcess);
    gwProcess = undefined;
    await terminal.visible(pane, "link-lost-banner", "Link: lost");
    outcomes.push(
      "V10+V11: link drop keeps compiled TUI alive with Link: lost status banner",
    );
    await terminal.detach(pane);
    // F5 Clean Baseline Control (startup through teardown): ZERO tui-error events in clean baseline!
    const fullBaselineTrace = appTrace(pane);
    const baselineErrors = fullBaselineTrace.filter((event) => event.kind === "tui-error");
    must(
      baselineErrors.length === 0,
      `F5 baseline control failed: unexpected tui-error(s) in clean baseline lifecycle: ${JSON.stringify(baselineErrors)}`,
    );

    // V11 Negative Control (F5): Effect-importing mutant plugin MUST fail with mutant-specific import error!
    const mutantDir = join(temporary, "mutant-effect-plugin");
    mkdirSync(mutantDir, { recursive: true, mode: 0o700 });
    writeFileSync(
      join(mutantDir, "tui.tsx"),
      'import { Effect } from "effect";\nexport default { id: "mutant.effect", setup() { void Effect; } };\n',
      { mode: 0o600 },
    );

    const socket2 = join(temporary, "gw2.sock");
    const gatewayLog2 = join(evidence, "gateway-mutant.log");
    gwProcess = startProcess(
      gateway,
      ["--fixture-socket", socket2, "--recorded-turns"],
      gatewayLog2,
    );
    await until("Stage 1 gateway 2 ready", (): true | undefined =>
      completeLines(gatewayLog2).includes(`gateway-ready socket=${socket2}`) ? true : undefined,
    );

    const mutantPane = terminal.launch("mutant", socket2, [
      "--extra-plugin",
      mutantDir,
      "--approval-status",
      "unavailable",
    ]);
    await terminal.visible(
      mutantPane,
      "mutant-check",
      "Claude finished running gateway tests.",
      "Antigravity verified subagent and raw numeric payloads.",
      "Link: connected",
      "Approvals: unavailable",
    );
    const matchedMutantError = await until(
      "specific blocked-effect mutant import failure logged in compiled app trace",
      (): Record<string, unknown> | undefined =>
        appTrace(mutantPane).find((event) => isBlockedEffectMutantError(event, mutantDir)),
    );
    mutantErrorSample = matchedMutantError;

    // Stop gateway 2 while on session screen and verify rendered rows stay visible beside Link: lost (R26/V11).
    await stopProcess(gwProcess);
    gwProcess = undefined;
    await terminal.visible(
      mutantPane,
      "session-rows-retained-on-link-loss",
      "Claude finished running gateway tests.",
      "Antigravity verified subagent and raw numeric payloads.",
      "Link: lost",
    );
    outcomes.push(
      "V11 negative (F5) + R26 retained rows: mutant effect import failed specifically while baseline clean, unavailable approvals distinct from none, and session rows stay visible with Link: lost",
    );
    await terminal.detach(mutantPane);
  } finally {
    try {
      terminal?.stop();
    } finally {
      try {
        if (gwProcess) await stopProcess(gwProcess);
      } finally {
        rmSync(temporary, { recursive: true, force: true });
      }
    }
  }

  return { outcomes, mutantErrorSample };
}

async function main(): Promise<void> {
  const { values } = parseArgs({
    options: {
      app: { type: "string" },
      "app-sha256": { type: "string" },
      gateway: { type: "string" },
      "gateway-sha256": { type: "string" },
      output: { type: "string" },
      "no-sign": { type: "boolean" },
      mode: { type: "string" },
      help: { type: "boolean" },
    },
  });
  if (values.help) {
    console.log(usage);
    return;
  }
  const mode = parseMode(values.mode);
  const runs = (part: "stage1" | "v7" | "v14"): boolean => mode === "all" || mode === part;

  const outputDir = values.output ?? mkdtempSync(join(tmpdir(), "ag-stage1-verify-"));
  if (!isAbsolute(outputDir)) throw new Error("--output requires an absolute path");
  mkdirSync(outputDir, { recursive: true, mode: 0o700 });
  const workDir = join(outputDir, "bin");
  mkdirSync(workDir, { recursive: true, mode: 0o700 });

  const outcomes: string[] = [];
  let completed = false;
  try {
    const built = await resolveOrBuildBinaries(values, workDir);
    const qualifiedSigned = built.appSigning.qualifiedSigned && built.gatewaySigning.qualifiedSigned;
    console.log(`BINARY agstui sha256=${built.app.sha256} signing=${built.appSigning.summary}`);
    console.log(
      `BINARY agentstudio-gateway sha256=${built.gateway.sha256} signing=${built.gatewaySigning.summary}`,
    );
    if (!qualifiedSigned) console.log("UNQUALIFIED RUN: binaries are not verified Developer ID builds");

    const journeyEvidence: Record<string, unknown> = {};
    if (runs("stage1")) {
      const ptyRes = await runCompiledRecordedTurnsAndPlugins(built.app, built.gateway, outputDir);
      outcomes.push(...ptyRes.outcomes);
      journeyEvidence.mutantErrorSample = ptyRes.mutantErrorSample;

      const v1v4Res = await runCompiledV1UnsafeIntAndV4LimitChecks(built.app, built.gateway, outputDir);
      outcomes.push(...v1v4Res.outcomes);
      journeyEvidence.v1v4Steps = v1v4Res.steps;

      const v12Res = await runCompiledV12ScriptedFaultSchedules(built.app, built.gateway, outputDir);
      outcomes.push(...v12Res.outcomes);

      const v12GRes = await runCompiledV12SilentAndOrderSchedule(built.app, outputDir);
      outcomes.push(...v12GRes.outcomes);
      journeyEvidence.v12Steps = [...v12Res.v12Steps, v12GRes.scheduleGStep];

      const v10v11Res = await runCompiledV10AndV11Schedules(built.app, outputDir);
      outcomes.push(...v10v11Res.outcomes);
      journeyEvidence.v10v11Steps = v10v11Res.v10v11Steps;
    }
    if (runs("v7")) {
      const v7Res = await runCompiledV7Journey(built.app, built.gateway, outputDir);
      outcomes.push(...v7Res.outcomes);
      journeyEvidence.v7Counters = v7Res.counters;
      const v7Grouped = await runCompiledV7GroupedShortPage(built.app, built.gateway, outputDir);
      outcomes.push(...v7Grouped.outcomes);
      const v7Cancel = await runCompiledV7CancelAndReload(built.app, built.gateway, outputDir);
      outcomes.push(...v7Cancel.outcomes);
      journeyEvidence.v7CancelCounters = v7Cancel.counters;
    }
    if (runs("v14")) {
      const v14Res = await runCompiledV14Journey(built.app, built.gateway, outputDir);
      outcomes.push(...v14Res.outcomes);
      const v14Stale = await runCompiledV14StaleOpen(built.app, built.gateway, outputDir);
      outcomes.push(...v14Stale.outcomes);
      const v14Race = await runCompiledV14RefreshRace(built.app, built.gateway, outputDir);
      outcomes.push(...v14Race.outcomes);
    }
    if (runs("v7") || runs("v14")) {
      // The wrong builds each force one V7 or V14 oracle red; they run once for either mode.
      const wrongBuilds = await runCompiledWrongBuilds(built.app, built.gateway, outputDir);
      outcomes.push(...wrongBuilds.outcomes);
      journeyEvidence.wrongBuildVerdicts = wrongBuilds.verdicts;
    }

    await verifyDigest(built.app);
    await verifyDigest(built.gateway);
    completed = true;

    writeFileSync(
      join(outputDir, "receipt.json"),
      `${JSON.stringify(
        {
          qualifiedSigned,
          app: built.app,
          appSigning: built.appSigning,
          gateway: built.gateway,
          gatewaySigning: built.gatewaySigning,
          mode,
          ...journeyEvidence,
          outcomes,
          passed: outcomes.length,
          exit: 0,
        },
        null,
        2,
      )}\n`,
      { mode: 0o600 },
    );
    const passLabel = qualifiedSigned ? "PASS" : "PASS (unqualified: unsigned)";
    for (const outcome of outcomes) console.log(`${passLabel} ${outcome}`);
  } finally {
    if (!completed && existsSync(outputDir)) {
      writeFileSync(
        join(outputDir, "receipt.json"),
        `${JSON.stringify({ outcomes, passed: outcomes.length, exit: 1 }, null, 2)}\n`,
        { mode: 0o600 },
      );
    }
    if (!values.output) {
      rmSync(outputDir, { recursive: true, force: true });
    }
  }
}

if (import.meta.main) {
  await main();
}
