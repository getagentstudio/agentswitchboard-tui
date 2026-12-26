// The near end of the two-Mac chain on this Mac: Central's session list as plain HTTP, the
// signed staged gateway dialling one far side over the link, and the untouched signed UI behind
// the FD 3 relay with its timing log on.
import assert from "node:assert/strict";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmdirSync } from "node:fs";
import { join } from "node:path";
import { readSystemToDriverMs } from "./driver-clock.ts";
import { startProcess, until, verifySocket } from "./fixture-terminal.ts";
import type { JsonObject } from "./gateway-tool-client.ts";
import { relayId } from "./launcher-artifacts.ts";
import { lastLineStarting } from "./link-telemetry-lines.ts";
import { launchNativeScreen, type NativeScreen } from "./native-journey-rig.ts";
import { ManagedProcessGroup } from "./native-tui-harness.ts";
import { parseRelayTimingLog, type RelayEvent } from "./relay-timing-log.ts";
import { TicketFile } from "./ticket-file.ts";
import type { TwoMacArtifacts } from "./two-mac-artifacts.ts";
import type { FarReady, FarSession, WorkspaceTicket } from "./two-mac-far-side.ts";

export const sessionTitles: Readonly<Record<FarSession, string>> = {
  "s-forty": "Forty messages",
  "s-quiet": "Quiet session",
  "s-deep": "Deep history",
};
const attachmentGenerations: Readonly<Record<FarSession, number>> = {
  "s-forty": 1,
  "s-quiet": 2,
  "s-deep": 3,
};

interface GatewayPlan {
  readonly socket: string;
  readonly ready: FarReady;
  readonly ticket: WorkspaceTicket;
  readonly relayHash: string;
  readonly sessionList: string;
}

/** Holds the ticket in clear, so it is written only to the run's private socket directory. */
export function gatewayConfiguration(plan: GatewayPlan): JsonObject {
  const { socket, ready, ticket, relayHash, sessionList } = plan;
  return {
    socket,
    endpoint: { service_id: "01900000-0000-7000-8000-000000000050", endpoint_id: "far-mac-0051" },
    staged_peer_policy: { identifier: relayId, allowed_cdhash_hex: relayHash },
    machine_id: ready.machineId,
    peer: ready.peerRecord,
    workspace_ticket: ticket.reveal(),
    central_session_list: sessionList,
    sessions: attachmentGenerations,
  };
}

export class NearSide {
  private readonly directory = mkdtempSync("/tmp/wterm-");
  private readonly socket = join(this.directory, "gateway.sock");
  private readonly configuration = join(this.directory, "gateway.json");
  private readonly log: string;
  private readonly timingLog: string;
  private readonly group = new ManagedProcessGroup(this.socket);
  private list?: Bun.Server<undefined>;
  private gateway?: Bun.Subprocess;
  private opened?: NativeScreen;
  private systemToDriverMs?: number;
  private ticketFile?: TicketFile;

  constructor(
    private readonly artifacts: TwoMacArtifacts,
    private readonly evidence: string,
  ) {
    mkdirSync(evidence, { recursive: true, mode: 0o700 });
    this.log = join(evidence, "gateway.log");
    this.timingLog = join(evidence, "fd3-timing.ndjson");
  }

  get screen(): NativeScreen {
    assert(this.opened, "no screen yet");
    return this.opened;
  }

  private readLog(): string {
    return existsSync(this.log) ? readFileSync(this.log, "utf8") : "";
  }

  private readonly gatewayRunning = (): void => {
    const running = this.gateway?.exitCode === null && this.gateway.signalCode === null;
    assert(running, `gateway exited: ${this.readLog().slice(-800)}`);
  };

  async start(ready: FarReady, ticket: WorkspaceTicket): Promise<void> {
    const sessions = Object.entries(sessionTitles).map(([sessionId, title]) => ({
      machineId: ready.machineId,
      sessionId,
      title,
    }));
    this.list = Bun.serve({
      hostname: "127.0.0.1",
      port: 0,
      fetch: (request) =>
        new URL(request.url).pathname === "/v1/sessions"
          ? Response.json({ sessions, partial: false })
          : new Response(null, { status: 404 }),
    });
    const { relay, gateway } = this.artifacts;
    const plan = {
      socket: this.socket,
      ready,
      ticket,
      relayHash: relay.hash,
      sessionList: `127.0.0.1:${this.list.port}`,
    };
    this.ticketFile = new TicketFile(this.configuration, JSON.stringify(gatewayConfiguration(plan)));
    this.gateway = this.group.track(
      startProcess(gateway, ["--remote-link", this.configuration], this.log),
    );
    await until("gateway ready", (): true | undefined => {
      this.gatewayRunning();
      return this.readLog().includes("gateway-ready socket=") ? true : undefined;
    });
    // A ready gateway has read its configuration, and only a SIGHUP would make it read it again.
    this.ticketFile.remove();
    verifySocket(this.socket);
    // Read right beside the relay's own anchor, so no clock adjustment falls between the two.
    this.systemToDriverMs = readSystemToDriverMs();
    this.opened = await launchNativeScreen({
      artifacts: this.artifacts,
      socket: this.socket,
      evidence: join(this.evidence, "ui"),
      grid: "120x36",
      alive: this.gatewayRunning,
      timingLog: this.timingLog,
    });
  }

  /** The relay's FD 3 traffic so far, on the driver's clock. */
  relayEvents(): readonly RelayEvent[] {
    assert(this.systemToDriverMs !== undefined, "the relay has not started");
    return parseRelayTimingLog(readFileSync(this.timingLog, "utf8"), this.systemToDriverMs);
  }

  /** The gateway reports on SIGUSR2 and goes on serving. */
  async liveStats(): Promise<string> {
    const offset = this.readLog().length;
    this.gateway?.kill("SIGUSR2");
    return until("live gateway-stats", () => lastLineStarting(this.readLog(), "gateway-stats ", offset));
  }

  /** Ends the UI, then the gateway with SIGTERM, and returns the gateway's last report. */
  async finish(): Promise<string> {
    await this.screen.exitCleanly();
    const offset = this.readLog().length;
    this.gateway?.kill("SIGTERM");
    const code = await this.gateway?.exited;
    assert.equal(code, 0, "gateway exit");
    const line = lastLineStarting(this.readLog(), "gateway-stats ", offset);
    assert(line, "no gateway-stats at shutdown");
    return line;
  }

  /** Safe after a failure at any point. */
  async close(): Promise<readonly string[]> {
    const errors: string[] = [];
    const attempt = async (work: () => Promise<void> | void): Promise<void> => {
      try {
        await work();
      } catch (error) {
        errors.push(String(error).slice(0, 500));
      }
    };
    // First, so nothing that fails below can leave the ticket behind.
    await attempt(() => this.ticketFile?.remove());
    await attempt(() => this.opened?.stop());
    await attempt(() => this.group.teardownAll());
    await attempt(async () => this.list?.stop(true));
    await attempt(() => rmdirSync(this.directory));
    const alive = [...this.group.survivingPids(), ...(this.opened?.survivors() ?? [])];
    if (alive.length) errors.push(`${alive.length} processes survived`);
    return errors;
  }
}
