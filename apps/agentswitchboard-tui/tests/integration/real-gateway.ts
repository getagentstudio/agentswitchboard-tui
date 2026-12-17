import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { Effect } from "#gateway/effect-runtime";
import {
  createGatewayClient,
  type GatewayClient,
  type GatewayCounterSnapshot,
} from "#gateway/transport/gateway-client";
import type { GatewayTarget } from "#gateway/transport/gateway-frames";
import { cargoBuildCommand } from "./cargo-build-command.ts";

export const repoRoot = join(import.meta.dirname, "../../../..");
/** The platform fetch, captured before any test installs the TUI's scoped fetch. */
const platformFetch = globalThis.fetch;
export const gatewayTarget: GatewayTarget = {
  endpoint: { serviceId: "00000000-0000-4000-8000-000000000001", endpointId: "claude-local" },
  sessionId: "ses_fixture",
};

let built = false;

/**
 * Build the real Gateway binary once per test process, and sign it: these tests start it directly,
 * which bypasses Cargo's signing runner (AGENTS.md, Signed Debug Builds).
 */
export function buildGateway(): string {
  const binary = join(repoRoot, "target/debug/agentstudio-gateway");
  if (!built) {
    const build = Bun.spawnSync(
      [...cargoBuildCommand("agentstudio-gateway"), "--locked", "--bin", "agentstudio-gateway"],
      { cwd: repoRoot },
    );
    if (build.exitCode !== 0) throw new Error(`Gateway build failed: ${build.stderr.toString()}`);
    if (process.platform === "darwin") {
      const signing = Bun.spawnSync(
        [join(repoRoot, "scripts/tooling/cargo_debug_signing_runner.sh"), "--sign-only", binary],
        {
          cwd: repoRoot,
        },
      );
      if (signing.exitCode !== 0) throw new Error(`Gateway signing failed: ${signing.stderr.toString()}`);
    }
    built = true;
  }
  return binary;
}

/** A Router item JSON object for fixture files. */
export type FixtureItem = Record<string, unknown>;

export function userItem(id: string, place: number, text: string): FixtureItem {
  return {
    id,
    turn: `t_${id}`,
    order: String(place),
    firstSeenAtMs: 1_700_000_000_000 + place,
    body: { kind: "user", body: { kind: "message", sender: "", text: { cut: false, text } } },
  };
}

export function assistantItem(
  id: string,
  place: number,
  groupId: string,
  groupPlace: number,
  text: string,
): FixtureItem {
  return {
    id,
    turn: `t_${groupId}`,
    order: String(place),
    firstSeenAtMs: 1_700_000_000_000 + place,
    body: {
      kind: "assistant",
      group: { id: groupId, order: String(groupPlace) },
      body: { kind: "message", text: { cut: false, text } },
    },
  };
}

export interface FixtureSpec {
  readonly items: readonly FixtureItem[];
  readonly liveScript?: readonly (readonly FixtureItem[])[];
  readonly timing?: { readonly pageReadDelayMs?: number; readonly searchDelayMs?: Readonly<Record<string, number>> };
}

export interface RunningGateway {
  readonly socket: string;
  readonly client: GatewayClient;
  readonly process: Bun.Subprocess;
  stats(): Promise<GatewayCounterSnapshot>;
  log(): Promise<string>;
  /** Publish the next scripted live batch (SIGUSR1). */
  publish(): void;
  stop(): Promise<void>;
}

/** Start the real Gateway on a fresh owner-private socket with `spec` as its fixture file. */
export async function startGateway(spec: FixtureSpec, extraArgs: readonly string[] = []): Promise<RunningGateway> {
  const binary = buildGateway();
  const directory = mkdtempSync(join(tmpdir(), "ag-del07-"));
  const socket = join(directory, "gw.sock");
  const logPath = join(directory, "gateway.log");
  const fixturePath = join(directory, "fixture.json");
  writeFileSync(
    fixturePath,
    JSON.stringify({
      turns: spec.items.map((item, index) => ({ sequence: index + 1, item })),
      liveScript: spec.liveScript ?? [],
      timing: spec.timing ?? {},
    }),
  );
  const child = Bun.spawn([binary, "--fixture-socket", socket, "--fixture-file", fixturePath, ...extraArgs], {
    stdin: "ignore",
    stdout: Bun.file(logPath),
    stderr: Bun.file(logPath),
  });
  const deadline = performance.now() + 10_000;
  while (performance.now() < deadline) {
    if (
      (await Bun.file(logPath).exists()) &&
      (await Bun.file(logPath).text()).includes(`gateway-ready socket=${socket}`)
    )
      break;
    await Bun.sleep(20);
  }
  const client = createGatewayClient({ kind: "unixSocket", socketPath: socket, platformFetch });
  return {
    socket,
    client,
    process: child,
    stats: () => Effect.runPromise(client.stats(AbortSignal.timeout(5_000))),
    log: () => Bun.file(logPath).text(),
    publish: () => child.kill("SIGUSR1"),
    stop: async () => {
      child.kill("SIGTERM");
      await child.exited;
      rmSync(directory, { recursive: true, force: true });
    },
  };
}

/** Wait until `check` holds, polling every 10 ms. */
export async function until<T>(
  label: string,
  check: () => Promise<T | undefined> | T | undefined,
  timeoutMs = 5_000,
): Promise<T> {
  const deadline = performance.now() + timeoutMs;
  while (performance.now() < deadline) {
    const value = await check();
    if (value !== undefined) return value;
    await Bun.sleep(10);
  }
  throw new Error(`Timed out waiting for ${label}`);
}

/** Count the lines of `log` that contain `needle`. */
export function countLines(log: string, needle: string): number {
  return log.split("\n").filter((line) => line.includes(needle)).length;
}
