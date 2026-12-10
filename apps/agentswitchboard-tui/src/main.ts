import { closeSync, mkdirSync, openSync, writeFileSync, writeSync } from "node:fs";
import { isAbsolute, join } from "node:path";
import { parseArgs } from "node:util";
import { Schema } from "#gateway/effect-runtime";
import { createGatewayClient } from "#gateway/transport/gateway-client";
import { createGatewayAttachment } from "#app/session/gateway-attachment";
import { launchEndpoint } from "#app/launch/launch-endpoint";
import { isolateLaunchProfile } from "#app/launch/launch-profile";
import type { CompositionTrace } from "#app/launch/launch-transport";
import type { PluginApprovalState } from "#app/plugins/generated-plugin-contract";

const absolutePath = Schema.String.check(Schema.makeFilter(isAbsolute));
const launchArguments = Schema.Struct({
  session: Schema.String.check(Schema.isMinLength(1)),
  "extra-session": Schema.optionalKey(
    Schema.Array(Schema.String.check(Schema.isMinLength(1))),
  ),
  "gateway-socket": absolutePath,
  "endpoint-service-id": Schema.optionalKey(Schema.String.check(Schema.isMinLength(1))),
  "endpoint-id": Schema.optionalKey(Schema.String.check(Schema.isMinLength(1))),
  "fixture-ide-port": Schema.optionalKey(
    Schema.NumberFromString.check(
      Schema.isInt(),
      Schema.isGreaterThanOrEqualTo(1),
      Schema.isLessThanOrEqualTo(65535),
    ),
  ),
  trace: Schema.optionalKey(absolutePath),
  "extra-plugin": Schema.optionalKey(absolutePath),
  "approval-status": Schema.optionalKey(
    Schema.Literals(["none", "unavailable", "waitingApproval", "waitingQuestion"]),
  ),
});

function parseInitialApprovalState(
  mode: "none" | "unavailable" | "waitingApproval" | "waitingQuestion" | undefined,
): PluginApprovalState {
  switch (mode) {
    case "unavailable":
      return { kind: "unavailable", reason: "Central authority unavailable in Stage 1" };
    case "waitingApproval":
      return {
        kind: "waitingApproval",
        count: 1,
        message: "waiting for an approval; answer it in Central",
      };
    case "waitingQuestion":
      return {
        kind: "waitingQuestion",
        count: 1,
        message: "waiting for a question; answer it in Central",
      };
    default:
      return { kind: "none" };
  }
}

async function main(): Promise<void> {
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
      writeSync(descriptor, `${JSON.stringify({ at: Date.now(), pid: process.pid, ...event })}\n`);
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
        sessionId: args.session,
        extraSessions: args["extra-session"],
        createPort: (platformFetch) =>
          createGatewayAttachment(
            createGatewayClient({ socketPath: args["gateway-socket"], platformFetch, trace }),
            endpoint,
          ),
        profile,
        trace,
        extraPlugins: args["extra-plugin"]
          ? [{ id: "switchboard.extra", path: args["extra-plugin"] }]
          : undefined,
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

try {
  await main();
} catch (error) {
  process.stderr.write(`${error instanceof Error ? error.message : String(error)}\n`);
  process.exitCode = 1;
}
