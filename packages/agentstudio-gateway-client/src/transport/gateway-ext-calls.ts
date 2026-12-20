import { Effect, Schema } from "#gateway/effect-runtime";
import {
  SessionCreateArguments,
  SessionCreateReply,
  SessionCapabilitiesArguments,
  SessionCapabilitiesReply,
  SessionFsFindArguments,
  SessionFsFindReply,
  SessionRef,
} from "#gateway/contract/generated-contract";
import type { GatewayCallError } from "#gateway/transport/gateway-client-core";
import { decodeToolResult, type GatewayTarget } from "#gateway/transport/gateway-frames";

export interface GatewayExtCalls {
  createSession(
    args: typeof SessionCreateArguments.Type,
    signal: AbortSignal,
  ): Effect.Effect<typeof SessionCreateReply.Type, GatewayCallError>;
  sessionCapabilities(
    target: GatewayTarget,
    signal: AbortSignal,
  ): Effect.Effect<typeof SessionCapabilitiesReply.Type, GatewayCallError>;
  findSessionFiles(
    args: typeof SessionFsFindArguments.Type,
    signal: AbortSignal,
  ): Effect.Effect<typeof SessionFsFindReply.Type, GatewayCallError>;
}
type Send = (
  tool: "session_create" | "session_capabilities" | "session_fs_find",
  args: unknown,
  signal: AbortSignal,
) => Promise<{ wire: unknown; requestId: string }>;
const strict = { onExcessProperty: "error" } as const;
const targetOf = Schema.decodeUnknownSync(SessionRef, strict);
function uuidV7(value: string): void {
  if (!/^[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(value))
    throw new Error("Expected a canonical lowercase UUIDv7");
}
function checkDestination(
  args: Pick<typeof SessionCreateArguments.Type, "targetMachineId" | "workspaceId" | "endpoint">,
): void {
  uuidV7(args.targetMachineId);
  if (args.workspaceId != null) uuidV7(args.workspaceId);
  targetOf({ endpoint: args.endpoint, sessionId: "session" });
}
export function gatewayExtCalls(send: Send, fail: (error: unknown) => GatewayCallError): GatewayExtCalls {
  return {
    createSession(input, signal) {
      return Effect.tryPromise({
        catch: fail,
        try: async () => {
          const args = Schema.decodeUnknownSync(SessionCreateArguments, strict)(input);
          uuidV7(args.operationId);
          checkDestination(args);
          if (args.delegate) throw new Error("Remote creation cannot delegate");
          const { wire, requestId } = await send("session_create", args, signal);
          const reply = decodeToolResult(wire, requestId, SessionCreateReply);
          if (reply.status === "created") {
            targetOf(reply.target);
            uuidV7(reply.centralSessionId);
            for (const endpoint of [reply.target.endpoint, reply.providerEndpoint]) {
              if (endpoint.serviceId !== args.endpoint.serviceId || endpoint.endpointId !== args.endpoint.endpointId)
                throw new Error("Unexpected session endpoint");
            }
          }
          return reply;
        },
      });
    },
    sessionCapabilities(target, signal) {
      return Effect.tryPromise({
        catch: fail,
        try: async () => {
          const args = Schema.decodeUnknownSync(SessionCapabilitiesArguments, strict)({ target: targetOf(target) });
          const { wire, requestId } = await send("session_capabilities", args, signal);
          const reply = decodeToolResult(wire, requestId, SessionCapabilitiesReply);
          if (reply.status === "ready" && reply.capabilities.createTarget)
            checkDestination(reply.capabilities.createTarget);
          return reply;
        },
      });
    },
    findSessionFiles(input, signal) {
      return Effect.tryPromise({
        catch: fail,
        try: async () => {
          const args = Schema.decodeUnknownSync(SessionFsFindArguments, strict)(input);
          targetOf(args.target);
          const { wire, requestId } = await send("session_fs_find", args, signal);
          return decodeToolResult(wire, requestId, SessionFsFindReply);
        },
      });
    },
  };
}
