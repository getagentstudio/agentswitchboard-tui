import { Schema } from "#gateway/effect-runtime";
import { parseWireJson } from "#gateway/contract/exact-u64";
import {
  PluginFocusRequest,
  PluginHitContextRequest,
  PluginInterruptRequest,
  PluginOpenHitRequest,
  PluginSearchRequest,
  PluginStatusRequest,
  PluginWitnessAckRequest,
  PluginWitnessAnswerRequest,
} from "#gateway/contract/generated-contract";
import type { CompositionTrace } from "#app/launch/launch-transport";
import type { SessionPublicationGate } from "#app/opencode/publication-gate";
import type { ShimSearchRoutes } from "#app/opencode/shim-search-routes";
import type { ShimStatusController } from "#app/opencode/shim-status-controller";
import type { PluginInterruptResponse } from "#app/plugins/generated-plugin-contract";

export interface PluginRpcRoutes {
  readonly status: ShimStatusController;
  readonly ensureSessionAttached?: (sessionId: string) => Promise<boolean>;
  readonly gatesById: ReadonlyMap<string, SessionPublicationGate>;
  readonly searchRoutes: ShimSearchRoutes;
  readonly trace: CompositionTrace;
  readonly onPluginRpcCall?: (method: string, payload: unknown) => void;
  readonly onWitnessConfirmed?: (sessionId: string) => void;
  /** Our plugin's stop for the turn it counted two presses against (R46). */
  readonly interrupt?: (sessionId: string, turnId: string) => Promise<PluginInterruptResponse>;
}

const strict = { onExcessProperty: "error" } as const;

/**
 * Answer one call of our plugin's typed `switchboard.stage1` RPC (`R25`, `R28`, `M13`): the only
 * writes the M3 shim takes. Each input is decoded strictly from OpenCode's `{ input }` envelope.
 */
export async function answerPluginRpc(routes: PluginRpcRoutes, method: string, request: Request): Promise<Response> {
  let parsed: unknown;
  try {
    parsed = parseWireJson(await request.text());
  } catch {
    return refuse(400, "BadRequest", "Invalid plugin RPC JSON payload");
  }
  // OpenCode's RPC channel wraps method inputs in `{ input: <payload> }` (protocol/src/groups/rpc.ts).
  if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed) || !("input" in parsed)) {
    return refuse(400, "BadRequest", "Expected OpenCode RpcInput envelope { input }");
  }
  const raw = parsed.input;
  const { status, gatesById, searchRoutes, trace } = routes;
  switch (method) {
    case "status": {
      const decoded = decodeOrUndefined(PluginStatusRequest, raw);
      if (!decoded) return refuse(400, "BadRequest", "Invalid plugin status request");
      routes.onPluginRpcCall?.("status", decoded);
      return Response.json({ output: status.getStatus() });
    }
    case "focus": {
      const decoded = decodeOrUndefined(PluginFocusRequest, raw);
      if (!decoded) return refuse(400, "BadRequest", "Invalid focus payload");
      if (!gatesById.has(decoded.sessionId) && !(await routes.ensureSessionAttached?.(decoded.sessionId))) {
        return refuse(404, "NotFound", "Session is outside this attachment");
      }
      routes.onPluginRpcCall?.("focus", decoded);
      return Response.json({ output: await status.focusSession(decoded.sessionId, request.signal) });
    }
    case "interrupt": {
      const decoded = decodeOrUndefined(PluginInterruptRequest, raw);
      if (!decoded) return refuse(400, "BadRequest", "Invalid interrupt payload");
      if (!gatesById.has(decoded.sessionId)) return refuse(404, "NotFound", "Session is outside this attachment");
      routes.onPluginRpcCall?.("interrupt", decoded);
      const output: PluginInterruptResponse = routes.interrupt
        ? await routes.interrupt(decoded.sessionId, decoded.turnId)
        : { kind: "refused", message: "Driving is off on this screen" };
      return Response.json({ output });
    }
    case "witnessAck": {
      const decoded = decodeOrUndefined(PluginWitnessAckRequest, raw);
      if (!decoded) return refuse(400, "BadRequest", "Invalid witnessAck payload");
      routes.onPluginRpcCall?.("witnessAck", decoded);
      const gate = gatesById.get(decoded.sessionId);
      const recorded = gate ? gate.receiveWitnessAck({ ...decoded, generation: Number(decoded.generation) }) : false;
      trace({
        kind: "witness-ack",
        sessionId: decoded.sessionId,
        groupId: decoded.groupId,
        accepted: decoded.accepted,
        recorded,
        generation: Number(decoded.generation),
      });
      return Response.json({ output: { recorded } });
    }
    case "witnessAnswer": {
      const decoded = decodeOrUndefined(PluginWitnessAnswerRequest, raw);
      if (!decoded) return refuse(400, "BadRequest", "Invalid witnessAnswer payload");
      routes.onPluginRpcCall?.("witnessAnswer", decoded);
      const gate = gatesById.get(decoded.sessionId);
      const accepted = gate ? gate.receiveWitnessAnswer({ ...decoded, generation: Number(decoded.generation) }) : false;
      const confirmed = accepted && decoded.matched && !(gate?.isPositionFrozen() ?? true);
      // The stale mark clears only once the reloaded page is witnessed on the screen (R39).
      if (confirmed) status.clearSessionStale(decoded.sessionId);
      trace({
        kind: "witness-answer",
        sessionId: decoded.sessionId,
        groupId: decoded.groupId ?? "",
        markerNonce: decoded.markerNonce,
        matched: decoded.matched,
        accepted,
        actualDigest: decoded.actualDigest,
        confirmedPosition: gate ? gate.getConfirmedPosition().toString() : "0",
        positionFrozen: gate ? gate.isPositionFrozen() : true,
        generation: gate ? gate.getGeneration() : 0,
      });
      if (confirmed) routes.onWitnessConfirmed?.(decoded.sessionId);
      return Response.json({ output: { accepted } });
    }
    case "search": {
      const decoded = decodeOrUndefined(PluginSearchRequest, raw);
      if (!decoded) return refuse(400, "BadRequest", "Invalid search payload");
      routes.onPluginRpcCall?.("search", decoded);
      return Response.json({ output: await searchRoutes.search(decoded) });
    }
    case "hitContext": {
      const decoded = decodeOrUndefined(PluginHitContextRequest, raw);
      if (!decoded) return refuse(400, "BadRequest", "Invalid hitContext payload");
      routes.onPluginRpcCall?.("hitContext", decoded);
      return Response.json({ output: await searchRoutes.hitContext(decoded, request.signal) });
    }
    case "openHit": {
      const decoded = decodeOrUndefined(PluginOpenHitRequest, raw);
      if (!decoded) return refuse(400, "BadRequest", "Invalid openHit payload");
      routes.onPluginRpcCall?.("openHit", decoded);
      return Response.json({ output: searchRoutes.openHit(decoded) });
    }
    default:
      return refuse(404, "NotFound", `Unknown plugin RPC method: ${method}`);
  }
}

function decodeOrUndefined<S extends Schema.ConstraintDecoder<unknown>>(
  schema: S,
  raw: unknown,
): S["Type"] | undefined {
  try {
    return Schema.decodeUnknownSync(schema, strict)(raw);
  } catch {
    return undefined;
  }
}

export function refuse(status: number, tag: string, message: string): Response {
  return Response.json({ _tag: tag, message }, { status });
}
