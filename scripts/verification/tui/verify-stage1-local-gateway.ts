#!/usr/bin/env bun
import { spawnSync } from "node:child_process";
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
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

const usage = [
  "Usage: bun scripts/verification/tui/verify-stage1-local-gateway.ts",
  "  [--app <absolute agstui> --app-sha256 <hex>]",
  "  [--gateway <absolute agentstudio-gateway> --gateway-sha256 <hex>]",
  "  [--output <new absolute receipt directory>]",
  "Compiles (when omitted), signs with Developer ID 974QD84WVC, and runs Stage 1 V1/V4/V10/V11/V12 checks.",
].join("\n");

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

function signBinary(path: string, identifier: string, identity: string | undefined): string {
  if (!identity) return "unsigned (974QD84WVC identity unavailable)";
  const signed = spawnSync(
    "codesign",
    ["--force", "--sign", identity, "--identifier", identifier, path],
    { encoding: "utf8" },
  );
  must(signed.status === 0, `codesign failed for ${path}: ${signed.stderr}`);
  const verify = spawnSync("codesign", ["--verify", "--strict", path], { encoding: "utf8" });
  must(verify.status === 0, `codesign verify failed for ${path}: ${verify.stderr}`);
  return `signed (${identity}, ${identifier})`;
}

async function resolveOrBuildBinaries(values: {
  readonly app?: string;
  readonly "app-sha256"?: string;
  readonly gateway?: string;
  readonly "gateway-sha256"?: string;
}, workDir: string): Promise<{
  readonly app: Executable;
  readonly gateway: Executable;
  readonly appSigning: string;
  readonly gatewaySigning: string;
}> {
  const identity = findDeveloperIdHash();
  let app: Executable;
  let appSigning = "pre-supplied";
  if (values.app && values["app-sha256"]) {
    app = executable(values.app, values["app-sha256"]);
    await verifyDigest(app);
  } else {
    const appPath = join(workDir, "agstui-stage1");
    const built = spawnSync("bun", ["apps/agentswitchboard-tui/build.ts", appPath], {
      cwd: repoRoot,
      encoding: "utf8",
    });
    must(built.status === 0, `Failed to compile agstui: ${built.stderr}`);
    appSigning = signBinary(appPath, "dev.shravansunder.agstui.debug", identity);
    app = executable(appPath, await sha256File(appPath));
  }

  let gateway: Executable;
  let gatewaySigning = "pre-supplied";
  if (values.gateway && values["gateway-sha256"]) {
    gateway = executable(values.gateway, values["gateway-sha256"]);
    await verifyDigest(gateway);
  } else {
    const built = spawnSync("cargo", ["gc", "build", "-p", "agentstudio-gateway"], {
      cwd: repoRoot,
      encoding: "utf8",
    });
    must(built.status === 0, `Failed to build agentstudio-gateway: ${built.stderr}`);
    const builtGwPath = join(repoRoot, "target/debug/agentstudio-gateway");
    const gwPath = join(workDir, "agentstudio-gateway");
    copyFileSync(builtGwPath, gwPath);
    gatewaySigning = signBinary(gwPath, "dev.shravansunder.agentstudio-gateway.debug", identity);
    gateway = executable(gwPath, await sha256File(gwPath));
  }

  return { app, gateway, appSigning, gatewaySigning };
}

async function runCompiledRecordedTurnsAndPlugins(
  app: Executable,
  gateway: Executable,
  outputDir: string,
): Promise<readonly string[]> {
  const outcomes: string[] = [];
  const temporary = mkdtempSync("/private/tmp/ag-stage1-pty-");
  const evidence = join(outputDir, "compiled-stage1");
  let terminal: TerminalHarness | undefined;
  let gwProcess: Bun.Subprocess | undefined;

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

    // V4: Verify byte-for-byte framing & mid-history cancellation directly on the same real gateway.
    const recordedRaw = readFileSync(
      join(
        repoRoot,
        "crates/agentstudio-gateway-contract/contract/router-read-contract/recorded-turns.json",
      ),
      "utf8",
    );
    const recorded = JSON.parse(recordedRaw) as { readonly turns: readonly { readonly item: unknown }[] };
    const gwClient = createGatewayClient({ socketPath: socket, platformFetch: fetch });
    const v4Abort = new AbortController();
    const v4Frames = await Effect.runPromise(gwClient.observe(target, v4Abort.signal));
    let v4Count = 0;
    try {
      for await (const frame of v4Frames) {
        if (frame.kind === "history" && frame.record.event.kind === "sessionItem") {
          const expectedCompact = JSON.stringify(recorded.turns[v4Count]?.item);
          must(
            isDeepStrictEqual(frame.record.event.item, recorded.turns[v4Count]?.item) &&
              frame.rawData.includes(expectedCompact),
            `V4 byte/value mismatch at frame ${v4Count}`,
          );
          v4Count += 1;
          if (v4Count === 3) break; // Close mid-history to prove immediate cancellation (R6/V4).
        }
      }
    } finally {
      v4Abort.abort();
    }
    await until("V4 mid-history observe close logged", (): true | undefined =>
      completeLines(gatewayLog).some((line) => line.startsWith("fixture-observe-close "))
        ? true
        : undefined,
    );
    outcomes.push("V4: 1-item-per-frame equality + mid-history cancellation retires gateway source");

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

    // Verify real local gateway served pages (R20 / V10: zero shim history store!).
    const gwLines = completeLines(gatewayLog);
    must(
      gwLines.some((line) => line.includes("gateway-dispatch tool=session_read_page")),
      "V10 failed: page request did not reach real local gateway",
    );
    const trace = appTrace(pane);
    must(
      trace.some((event) => event.kind === "plugin-rpc" && event.method === "status"),
      "V11 failed: compiled app did not invoke Switchboard plugin status RPC",
    );
    must(
      !screen.includes("Allow once") && !screen.includes("Always allow"),
      "R28/V11 failed: OpenCode interactive permission prompt must not appear in M3",
    );
    outcomes.push(
      "V1+V10: compiled agstui renders recorded turns via real local gateway session_read_page",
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

    // V11 Negative Control: Effect-importing mutant plugin MUST fail to load in compiled agstui!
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
    await until("mutant effect plugin failure logged in compiled app trace", (): true | undefined =>
      appTrace(mutantPane).some(
        (event) =>
          event.kind === "tui-error" &&
          typeof event.message === "string" &&
          event.message.includes("plugin operation failed"),
      )
        ? true
        : undefined,
    );
    // Stop gateway 2 while on the session screen and verify rendered rows stay visible beside Link: lost (R26/V11).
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
      "V11 negative + R26 retained rows: effect-importing mutant fails load, unavailable approvals distinct from none, and session rows stay visible with Link: lost",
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

  return outcomes;
}

async function main(): Promise<void> {
  const { values } = parseArgs({
    options: {
      app: { type: "string" },
      "app-sha256": { type: "string" },
      gateway: { type: "string" },
      "gateway-sha256": { type: "string" },
      output: { type: "string" },
      help: { type: "boolean" },
    },
  });
  if (values.help) {
    console.log(usage);
    return;
  }

  const workDir = mkdtempSync("/private/tmp/ag-stage1-verify-");
  const outputDir = values.output ?? join(workDir, "receipts");
  if (!isAbsolute(outputDir)) throw new Error("--output requires an absolute path");
  mkdirSync(outputDir, { recursive: true, mode: 0o700 });

  const outcomes: string[] = [];
  let completed = false;
  try {
    const built = await resolveOrBuildBinaries(values, workDir);
    const ptyOutcomes = await runCompiledRecordedTurnsAndPlugins(
      built.app,
      built.gateway,
      outputDir,
    );
    outcomes.push(...ptyOutcomes);

    // V12: Run declared scripted-gateway fault-schedule suite (promoted P21/P22/P25/P26/P27-29).
    const v12 = spawnSync(
      "bun",
      ["test", "./apps/agentswitchboard-tui/tests/integration/stage1-promoted-probes.test.ts"],
      { cwd: repoRoot, encoding: "utf8" },
    );
    must(v12.status === 0, `V12 promoted probe suite failed:\n${v12.stdout}\n${v12.stderr}`);
    outcomes.push("V12: scripted-gateway ACK/body/refresh/nonce/R53 fault schedules passed");

    await verifyDigest(built.app);
    await verifyDigest(built.gateway);
    completed = true;

    writeFileSync(
      join(outputDir, "receipt.json"),
      `${JSON.stringify(
        {
          app: built.app,
          appSigning: built.appSigning,
          gateway: built.gateway,
          gatewaySigning: built.gatewaySigning,
          outcomes,
          passed: outcomes.length,
          exit: 0,
        },
        null,
        2,
      )}\n`,
      { mode: 0o600 },
    );
    for (const outcome of outcomes) console.log(`PASS ${outcome}`);
  } finally {
    if (!completed && existsSync(outputDir)) {
      writeFileSync(
        join(outputDir, "receipt.json"),
        `${JSON.stringify({ outcomes, passed: outcomes.length, exit: 1 }, null, 2)}\n`,
        { mode: 0o600 },
      );
    }
    if (!values.output) {
      rmSync(workDir, { recursive: true, force: true });
    }
  }
}

if (import.meta.main) {
  await main();
}
