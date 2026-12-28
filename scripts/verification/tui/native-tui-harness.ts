import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { chmodSync, copyFileSync, existsSync, lstatSync, unlinkSync } from "node:fs";
import { isAbsolute, join } from "node:path";
import { parseArgs } from "node:util";
import { digest } from "../../tooling/build-opentui-novideo.ts";
import { until, type Executable } from "./fixture-terminal.ts";
import { assertEmptyEntitlements, buildNative, rootTarget, sign } from "./launcher-artifacts.ts";

export const searchNeedle = "wterm-needle-beta-77";
export const trimLabel = "Reload live tail";
export const postIdleScripted = (turnCount: number = 520): string =>
  `Post-idle live SSE update #${turnCount + 2} confirming quiet stream survival.`;

interface MessageText {
  readonly kind: "message";
  readonly text: { readonly cut: false; readonly text: string };
}

interface RecordedItem {
  readonly id: string;
  readonly turn: string;
  readonly order: string;
  readonly firstSeenAtMs: number;
  readonly body:
    | { readonly kind: "user"; readonly body: MessageText & { readonly sender: "" } }
    | {
        readonly kind: "assistant";
        readonly group: { readonly id: string; readonly order: string };
        readonly body: MessageText;
      };
}

interface FixtureFile {
  readonly turns: readonly { readonly sequence: number; readonly item: RecordedItem }[];
  readonly liveScript: readonly (readonly RecordedItem[])[];
  readonly timing: { readonly pageReadDelayMs: number; readonly searchDelayMs: Record<string, number> };
}

function messageItem(position: number, text: string, assistant: boolean): RecordedItem {
  const order = String(position);
  const message: MessageText = { kind: "message", text: { cut: false, text } };
  return {
    id: `item_wterm_${order}`,
    turn: `turn_wterm_${Math.ceil(position / 2)}`,
    order,
    firstSeenAtMs: 1_700_000_000_000 + position,
    body: assistant
      ? { kind: "assistant", group: { id: `grp_wterm_${order}`, order }, body: message }
      : { kind: "user", body: { ...message, sender: "" } },
  };
}

export function buildMultipageFixture(turnCount: number = 520): FixtureFile {
  assert(Number.isSafeInteger(turnCount) && turnCount > 0, "positive turn count required");
  const turns = Array.from(
    { length: turnCount },
    (_: unknown, index: number): FixtureFile["turns"][number] => {
      const sequence = index + 1;
      const assistant = sequence % 2 === 0;
      const text =
        sequence === 120
          ? `Historical checkpoint #120 containing ${searchNeedle} for /search search jump verification.`
          : assistant
            ? `Wterm assistant reply #${sequence} confirming multi-page transcript integrity.`
            : `Wterm user prompt #${sequence} verifying native TUI pagination.`;
      return { sequence, item: messageItem(sequence, text, assistant) };
    },
  );
  // Order N+1 belongs to the submitted user message. Reusing it loses a record on replay.
  const update = messageItem(
    turnCount + 2,
    `Scripted live SSE update #${turnCount + 1} arriving cleanly.`,
    true,
  );
  const afterIdle = messageItem(turnCount + 3, postIdleScripted(turnCount), true);
  return { turns, liveScript: [[update], [afterIdle]], timing: { pageReadDelayMs: 0, searchDelayMs: {} } };
}

export function assertNoTransportErrors(screen: string, label: string): void {
  const failure =
    /(?<!#)\b409\b|UnexpectedStatus|endpoint\s+unavailable|Sessions?\s+unavailable|Refresh\s*·\s*Reconnect/i.exec(
      screen,
    );
  assert(!failure, `${label} transport failure ${failure?.[0]}`);
}

export function assertChronologicalOrder(
  screen: string,
  label: string,
  minTurns: number = 2,
): readonly number[] {
  const numbers = Array.from(screen.matchAll(/#(\d+)/g), (match: RegExpExecArray): number =>
    Number(match[1]),
  );
  assert(numbers.length >= minTurns, `${label} expected at least ${minTurns} turns`);
  let previous = -1;
  for (const number of numbers) {
    assert(
      Number.isSafeInteger(number) && number > previous,
      `${label} replayed turns ${numbers.join(", ")}`,
    );
    previous = number;
  }
  return numbers;
}

export function assertTrimmedWindowBar(screen: string, label: string): void {
  assertNoTransportErrors(screen, label);
  assert(screen.includes(trimLabel), `${label} missing ${trimLabel}`);
}

export function assertTailRestored(screen: string, tailNumber: number, label: string): void {
  assertNoTransportErrors(screen, label);
  const turns = assertChronologicalOrder(screen, label);
  assert.equal(turns.at(-1), tailNumber, `${label} missing live tail #${tailNumber}`);
  assert(!screen.includes(trimLabel), `${label} stale ${trimLabel}`);
}

export function assertSearchJumpAnchored(
  screen: string,
  needle: string,
  hitNumber: number,
  label: string,
): void {
  assertNoTransportErrors(screen, label);
  assert(!screen.includes("Search sessions"), `${label} search overlay still open`);
  const lines = screen.split("\n");
  const topRows = Math.max(12, Math.ceil(lines.length / 2));
  const top = lines.slice(0, topRows).join("\n");
  assert(
    top.includes(needle) && new RegExp(`#${hitNumber}\\b`).test(top),
    `${label} expected hit and needle in top half (rows 1–${topRows})`,
  );
}

export interface SignedArtifact extends Executable {
  readonly hash: string;
}

export function pinArtifact(binary: { readonly path: string; readonly hash: string }): SignedArtifact {
  return { ...binary, sha512: digest(binary.path, "sha512") };
}

export function buildFixtureGateway(dir: string, identity: string): SignedArtifact {
  const name = "agentstudio-gateway";
  buildNative(["--locked", "-p", name, "--features", "fixture-gateway", "--bin", name]);
  const path = join(dir, name);
  copyFileSync(join(rootTarget, "debug", name), path);
  chmodSync(path, 0o700);
  const hash = sign(path, identity, "dev.shravansunder.agentstudio-gateway.debug");
  assertEmptyEntitlements(path);
  return pinArtifact({ path, hash });
}

function running(child: Bun.Subprocess): boolean {
  return child.exitCode === null && child.signalCode === null;
}

async function terminateChild(child: Bun.Subprocess): Promise<void> {
  if (!running(child)) return;
  child.kill("SIGTERM");
  try {
    await until(`TERM ${child.pid}`, (): true | undefined => (running(child) ? undefined : true), 3000);
  } catch {
    if (running(child)) child.kill("SIGKILL");
    await until(`KILL ${child.pid}`, (): true | undefined => (running(child) ? undefined : true), 3000);
  }
  await child.exited;
}

export class ManagedProcessGroup {
  private readonly children: Bun.Subprocess[] = [];
  private readonly pids = new Set<number>();
  private ui?: { readonly relay: Bun.Subprocess; readonly pid: number };

  constructor(private readonly socket: string) {}

  track(child: Bun.Subprocess): Bun.Subprocess {
    this.children.push(child);
    this.pids.add(child.pid);
    return child;
  }

  trackUi(relay: Bun.Subprocess): number | undefined {
    assert(this.children.includes(relay), "untracked relay");
    if (!running(relay)) return undefined;
    const result = spawnSync("pgrep", ["-P", String(relay.pid), "-x", "agstui-ui"], {
      encoding: "utf8",
      timeout: 2000,
    });
    if (result.status === 1) return undefined;
    assert.equal(result.status, 0, "cannot inspect relay children");
    const pid = Number(result.stdout.trim());
    assert(Number.isSafeInteger(pid) && pid > 1, "expected one native UI child");
    if (this.ui) assert.equal(pid, this.ui.pid, "UI child replaced");
    this.ui = { relay, pid };
    this.pids.add(pid);
    return pid;
  }

  // On a failed journey let the relay reap its own UI before shutting down the relay.
  private async stopUi(): Promise<void> {
    if (!this.ui) return;
    const { relay, pid } = this.ui;
    if (this.trackUi(relay) !== pid) return;
    const send = (signal: NodeJS.Signals): void => {
      try {
        process.kill(pid, signal);
      } catch (error) {
        if (!(error instanceof Error && "code" in error && error.code === "ESRCH")) throw error;
      }
    };
    send("SIGTERM");
    try {
      await until("relay reaped UI", (): true | undefined => (running(relay) ? undefined : true), 2000);
    } catch {
      if (this.trackUi(relay) === pid) send("SIGKILL");
    }
  }

  trackedPids(): readonly number[] {
    return [...this.pids];
  }

  survivingPids(): readonly number[] {
    return this.trackedPids().filter((pid: number): boolean => {
      try {
        process.kill(pid, 0);
        return true;
      } catch (error) {
        if (error instanceof Error && "code" in error && error.code === "ESRCH") return false;
        throw error;
      }
    });
  }

  async teardownAll(): Promise<void> {
    const errors: unknown[] = [];
    try {
      await this.stopUi();
    } catch (error) {
      errors.push(error);
    }
    for (const child of this.children.toReversed()) {
      try {
        await terminateChild(child);
      } catch (error) {
        errors.push(error);
      }
    }
    if (errors.length) throw new AggregateError(errors, "child teardown failed");
    await until(
      "all tracked children gone",
      (): true | undefined => (this.survivingPids().length === 0 ? true : undefined),
      3000,
    );
    if (existsSync(this.socket)) {
      assert(lstatSync(this.socket).isSocket(), "refusing to unlink a non-socket");
      unlinkSync(this.socket);
    }
  }
}

type JourneyMode = "all" | "core" | "idle" | "grids";
export interface JourneyOptions {
  readonly kind: "run";
  readonly out: string;
  readonly mode: JourneyMode;
  readonly idleSeconds: number;
  readonly screenshots: "required" | "automatic" | "off";
}

export function parseJourneyArgs(args: readonly string[]): JourneyOptions | { readonly kind: "help" } {
  const { values } = parseArgs({
    args: [...args],
    options: {
      help: { type: "boolean" },
      out: { type: "string", multiple: true },
      mode: { type: "string" },
      "idle-seconds": { type: "string" },
      screenshots: { type: "boolean" },
      "no-screenshots": { type: "boolean" },
    },
  });
  if (values.help) return { kind: "help" };
  const out = values.out?.[0];
  assert(out && isAbsolute(out) && values.out?.length === 1, "provide one absolute --out directory");
  const mode = values.mode ?? "all";
  assert(mode === "all" || mode === "core" || mode === "idle" || mode === "grids", "invalid --mode");
  const idle = mode === "all" || mode === "idle";
  const duration = values["idle-seconds"] ?? (idle ? "50" : "0");
  const idleSeconds = Number(duration);
  assert(/^\d+$/.test(duration) && Number.isSafeInteger(idleSeconds * 1000), "invalid --idle-seconds");
  assert(!idle || idleSeconds > 0, "all and idle require a positive --idle-seconds");
  assert(!(values.screenshots && values["no-screenshots"]), "conflicting screenshot options");
  const automatic = !values["no-screenshots"] && (mode === "all" || mode === "grids");
  return {
    kind: "run",
    out,
    mode,
    idleSeconds,
    screenshots: values.screenshots ? "required" : automatic ? "automatic" : "off",
  };
}

export function assertQuietStream(before: string, after: string): void {
  assert(after.startsWith(before), "gateway log truncated during idle");
  const observations = new Set<string>();
  for (const match of before.matchAll(/^fixture-observe-(open|close) id=(\d+)/gm)) {
    if (match[1] === "open") observations.add(match[2]);
    else observations.delete(match[2]);
  }
  assert(observations.size > 0, "no active fixture observation before idle");
  assert.doesNotMatch(
    after.slice(before.length),
    /fixture-observe-(open|close)|reconnect|\b409\b/i,
    "gateway observation changed during idle",
  );
}
