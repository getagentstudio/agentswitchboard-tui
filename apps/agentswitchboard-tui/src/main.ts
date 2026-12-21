import { closeSync, fstatSync, mkdirSync, openSync, writeFileSync, writeSync } from "node:fs";
import { isAbsolute, join } from "node:path";
import { parseArgs } from "node:util";
import { Effect, Schema } from "#gateway/effect-runtime";
import { createPortableGatewayClient, type GatewaySessionList } from "#gateway/transport/gateway-client-core";
import { createBunFd3Transport } from "#gateway/adapters/bun/bun-fd3-transport";
import { createBunUnixTransport } from "#gateway/adapters/bun/bun-unix-transport";
import { createSystemGatewayIdGenerator } from "#gateway/adapters/bun/bun-gateway-runtime";
import { createNodeTuiRuntime } from "#app/launch/node-tui-host";
import { createGatewayAttachment } from "#app/session/gateway-attachment";
import { launchEndpoint } from "#app/launch/launch-endpoint";
import { isolateLaunchProfile } from "#app/launch/launch-profile";
import type { CompositionTrace } from "#app/launch/launch-transport";
import { parseInitialApprovalState } from "#app/approvals/shim-approval-routes";

const absolutePath = Schema.String.check(Schema.makeFilter(isAbsolute));
const launchArguments = Schema.Struct({
  session: Schema.String.check(Schema.isMinLength(1)),
  "extra-session": Schema.optionalKey(Schema.Array(Schema.String.check(Schema.isMinLength(1)))),
  "gateway-socket": absolutePath,
  "endpoint-service-id": Schema.optionalKey(Schema.String.check(Schema.isMinLength(1))),
  "endpoint-id": Schema.optionalKey(Schema.String.check(Schema.isMinLength(1))),
  "fixture-ide-port": Schema.optionalKey(
    Schema.NumberFromString.check(Schema.isInt(), Schema.isGreaterThanOrEqualTo(1), Schema.isLessThanOrEqualTo(65535)),
  ),
  trace: Schema.optionalKey(absolutePath),
  "extra-plugin": Schema.optionalKey(absolutePath),
  "approval-status": Schema.optionalKey(Schema.Literals(["none", "unavailable", "waitingApproval", "waitingQuestion"])),
});

declare const __AGSTUI_FD3_ONLY__: boolean;

const runtime = createNodeTuiRuntime();
const idGenerator = createSystemGatewayIdGenerator();

async function launchFd3(): Promise<void> {
  const { values } = parseArgs({
    options: { session: { type: "string" }, workspace: { type: "string" }, trace: { type: "string" } },
  });
  const uuid = /^[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;
  for (const id of [values.session, values.workspace]) {
    if (id !== undefined && !uuid.test(id)) throw new Error("Expected canonical UUIDv7");
  }
  if (values.trace !== undefined && !isAbsolute(values.trace)) throw new Error("Expected absolute trace path");
  if (!fstatSync(3).isSocket()) throw new Error("FD 3 must be a relay socket");
  const descriptor = values.trace === undefined ? undefined : openSync(values.trace, "wx", 0o600);
  const trace: CompositionTrace = (event): void => {
    if (descriptor !== undefined) writeSync(descriptor, JSON.stringify({ pid: process.pid, ...event }) + "\n");
  };
  try {
    const profile = isolateLaunchProfile();
    try {
      trace({ kind: "profile", root: profile.root, cwd: process.cwd() });
      const client = createPortableGatewayClient({
        transport: createBunFd3Transport({ fd: 3 }),
        nextRequestId: idGenerator.nextRequestId,
        trace,
      });
      const query = values.workspace ? { workspaceId: values.workspace } : {};
      const listTimeout = runtime.clock.createTimeoutSignal(10_000);
      let listed: GatewaySessionList;
      try {
        listed = await Effect.runPromise(client.listSessions(query, listTimeout.signal));
      } finally {
        listTimeout.cancel();
      }
      const { prepareSessionPicker } = await import("#app/opencode/session-picker-launch");
      const picker = prepareSessionPicker(listed, values.session);
      const { renderAttachment } = await import("#app/opencode/render-attachment");
      await renderAttachment({
        runtime,
        picker,
        profile,
        trace,
        sessionId: values.session,
        port: createGatewayAttachment(client, picker.endpointFor, { timeoutClock: runtime.clock }),
      });
    } finally {
      profile.close();
    }
  } finally {
    if (descriptor !== undefined) closeSync(descriptor);
  }
}

async function main(): Promise<void> {
  if (typeof __AGSTUI_FD3_ONLY__ !== "undefined" && __AGSTUI_FD3_ONLY__) return launchFd3();
  const parsed = parseArgs({
    options: {
      session: { type: "string" },
      "extra-session": { type: "string", multiple: true },
      "gateway-socket": { type: "string" },
      "endpoint-service-id": { type: "string" },
      "endpoint-id": { type: "string" },
      "fixture-ide-port": { type: "string" },
      trace: { type: "string" },
      "extra-plugin": { type: "string" },
      "approval-status": { type: "string" },
      help: { type: "boolean" },
    },
  });
  if (parsed.values.help) {
    process.stdout.write(
      "Usage: agstui --gateway-socket <absolute socket> --session <id> [--endpoint-service-id <id> --endpoint-id <id>] [--trace <absolute file>] [--extra-plugin <absolute dir>] [--approval-status <none|unavailable|waitingApproval|waitingQuestion>]\n",
    );
    return;
  }
  const args = Schema.decodeUnknownSync(launchArguments)(parsed.values);
  const endpoint = launchEndpoint(args["endpoint-service-id"], args["endpoint-id"]);
  const descriptor = args.trace === undefined ? undefined : openSync(args.trace, "wx", 0o600);
  const trace: CompositionTrace = (event): void => {
    if (descriptor !== undefined)
      writeSync(descriptor, `${JSON.stringify({ at: runtime.clock.nowEpochMs(), pid: process.pid, ...event })}\n`);
  };

  try {
    const profile = isolateLaunchProfile();
    try {
      trace({ kind: "profile", root: profile.root, cwd: process.cwd() });
      const editorPort = args["fixture-ide-port"];
      if (editorPort !== undefined) {
        const locks = join(profile.home, ".claude", "ide");
        mkdirSync(locks, { recursive: true });
        writeFileSync(
          join(locks, `${editorPort}.lock`),
          JSON.stringify({ workspaceFolders: [process.cwd()], transport: "ws" }),
        );
      }
      const { renderAttachment } = await import("#app/opencode/render-attachment");
      await renderAttachment({
        runtime,
        sessionId: args.session,
        extraSessions: args["extra-session"],
        createPort: (platformFetch) =>
          createGatewayAttachment(
            createPortableGatewayClient({
              transport: createBunUnixTransport({ socketPath: args["gateway-socket"], platformFetch }),
              nextRequestId: idGenerator.nextRequestId,
              trace,
            }),
            endpoint,
            { timeoutClock: runtime.clock },
          ),
        profile,
        trace,
        extraPlugins: args["extra-plugin"] ? [{ id: "switchboard.extra", path: args["extra-plugin"] }] : undefined,
        initialApprovalState: parseInitialApprovalState(args["approval-status"]),
      });
    } finally {
      profile.close();
      trace({ kind: "profile-closed" });
    }
  } finally {
    if (descriptor !== undefined) closeSync(descriptor);
  }
}

async function flushRedirectedOutput(stream: NodeJS.WriteStream): Promise<void> {
  if (stream.isTTY || stream.writableEnded || stream.destroyed) return;
  await new Promise<void>((resolve) => stream.end(() => resolve()));
}

let exitCode = 0;
try {
  await main();
  if (typeof process.exitCode === "number") exitCode = process.exitCode;
} catch (error) {
  process.stderr.write(`${error instanceof Error ? error.message : String(error)}\n`);
  exitCode = 1;
}

// Renderer workers can outlive the profile. Drain pipe output before exiting the CLI.
await Promise.all([flushRedirectedOutput(process.stdout), flushRedirectedOutput(process.stderr)]);
process.exit(exitCode);
