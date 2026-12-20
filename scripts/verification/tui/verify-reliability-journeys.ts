#!/usr/bin/env bun
/**
 * Drive compiled agstui in direct PTY terminals (@wterm 0.6.1) from the repository root.
 * bun scripts/verification/tui/verify-reliability-journeys.ts --mode all --output <new absolute dir>
 * Checks queued prompt order and witnesses, three saved approvals and eleven sequential attaches.
 * See --help for prerequisites, fixture and external targets, binary pins and evidence.
 * Exit zero requires all selected screen, trace, process and digest checks.
 */
import { mkdirSync, mkdtempSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  completeLines, must, startProcess, stopProcess, TerminalHarness, until, verifyDigest, verifySocket,
} from "./fixture-terminal.ts";
import { parseReliabilityArgs, type ReliabilityOptions } from "./reliability-journey-oracles.ts";
import { resolveOrBuildBinaries } from "./signed-binary-gate.ts";

const usage = `bun scripts/verification/tui/verify-reliability-journeys.ts [--mode j3|j5|j6|all]
  J3 scripted busy turn and queued reply, J5 fixture permissions and question,
  J6 sequential attaches (default 11, override --j6-attaches N). Default mode all.
  --output NEW_ABSOLUTE_DIRECTORY   keep private receipt.json, captures, traces and fixture logs
  --app ABSOLUTE_PATH --app-sha256 HEX
  --gateway ABSOLUTE_PATH --gateway-sha256 HEX
  --live-socket ABSOLUTE_PATH --session ID --endpoint-service-id ID --endpoint-id ID
      Use an existing private gateway for J6 only. Its process and logs remain external.
  --no-sign   UNQUALIFIED RUN for sandbox apparatus only. Never launch unsigned builds on macOS.
  --help      show usage
Requires Bun, lsof, vendor dependencies and Developer ID signing.
Missing required binaries are built locally (Cargo with cargo-gc for fixture gateway).
Omit --output to discard temporary evidence. PASS lines and exit 0 require every selected check.`;

async function run(options: ReliabilityOptions) {
  const output = options.output ?? mkdtempSync(join(tmpdir(), "reliability-"));
  if (options.output) mkdirSync(output, { mode: 0o700 });
  const passed: string[] = [];
  const failures: string[] = [];
  const results: Record<string, unknown> = {};
  let binaries: Awaited<ReturnType<typeof resolveOrBuildBinaries>> | undefined;
  let work: string | undefined;
  let failure: string | undefined;
  try {
    work = mkdtempSync(join(output, "build-"));
    if (options.noSign) console.warn("UNQUALIFIED RUN");
    const resolved = await resolveOrBuildBinaries(options, work);
    binaries = resolved;
    const { allocateRuntimeDir } = await import("./v12-compiled-schedules.ts");
    for (const mode of ["j3", "j5", "j6"] as const) {
      if (options.mode !== "all" && options.mode !== mode) continue;
      const evidence = join(output, mode);
      mkdirSync(evidence, { mode: 0o700 });
      const runtime = realpathSync(allocateRuntimeDir(evidence, mode + "-"));
      let terminal: TerminalHarness | undefined;
      try {
        terminal = new TerminalHarness(resolved.app, runtime, join(evidence, "terminal"));
        if (mode === "j3") {
          results.j3 = await (await import("./j3-queued-prompt-journey.ts")).runJ3(terminal, runtime);
        } else if (mode === "j6" && options.live) {
          verifySocket(options.live.socket);
          results.j6 = await (await import("./j6-multi-attach-journey.ts")).runJ6(
            terminal, { kind: "live", ...options.live }, options.attaches);
        } else {
          const gateway = resolved.gateway;
          must(!!gateway, "Fixture gateway required");
          const socket = join(runtime, "gw.sock");
          const log = join(evidence, "gateway.log");
          const args = ["--fixture-socket", socket, "--recorded-turns", "--endpoint-scope"];
          if (mode === "j5") args.push("--approvals-fixture");
          const child = startProcess(gateway, args, log);
          try {
            await until("gateway-ready", () => completeLines(log).find(line => line === "gateway-ready socket=" + socket));
            verifySocket(socket);
            terminal.verifyImage(child.pid, gateway);
            results[mode] = mode === "j5"
              ? await (await import("./j5-approvals-journey.ts")).runJ5(terminal, socket, log)
              : await (await import("./j6-multi-attach-journey.ts")).runJ6(
                terminal, { kind: "fixture", socket, log }, options.attaches);
          } finally {
            await stopProcess(child);
          }
        }
      } catch (error) {
        results[mode] = { failure: String(error) };
        failures.push(mode + " " + String(error));
        continue;
      } finally {
        try { terminal?.stop(); } finally { rmSync(runtime, { recursive: true, force: true }); }
      }
      passed.push(mode.toUpperCase());
    }
    await verifyDigest(resolved.app);
    if (resolved.gateway) await verifyDigest(resolved.gateway);
    for (const mode of passed) console.log("PASS " + mode + (options.noSign ? " UNQUALIFIED RUN" : ""));
    must(failures.length === 0, failures.join("\n"));
  } catch (error) {
    failure = String(error);
    throw error;
  } finally {
    try {
      writeFileSync(join(output, "receipt.json"), JSON.stringify({
        mode: options.mode, qualifiedSigned: binaries?.qualifiedSigned ?? false, binaries, passed, results,
        exit: failure === undefined ? 0 : 1, failure,
      }, null, 2), { mode: 0o600, flag: "wx" });
    } finally {
      if (work) rmSync(work, { recursive: true, force: true });
      if (!options.output) rmSync(output, { recursive: true, force: true });
    }
  }
}

try {
  const options = parseReliabilityArgs(process.argv.slice(2));
  if (options.help) console.log(usage);
  else await run(options);
} catch (error) {
  console.error(error);
  process.exitCode = 1;
}
