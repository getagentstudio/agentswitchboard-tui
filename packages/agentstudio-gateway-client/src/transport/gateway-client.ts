import { gatewayExtCalls, type GatewayExtCalls } from "#gateway/transport/gateway-ext-calls";
import { createFd3PlatformFetch } from "#gateway/transport/fd3-relay-fetch";
import { Effect, Schema } from "#gateway/effect-runtime";
import { parseWireJson } from "#gateway/contract/exact-u64";
import {
  ApprovalDecideReply,
  BoundedObservation,
  EnvelopeRefusal,
  GatewayApprovalAnswer,
  SessionApprovalsReply,
  GatewayCounters,
  InspectSession,
  PageSelector,
  ReadPageReply,
  SearchReply,
  SessionCommandResult,
  SessionFocusResult,
  SessionListReply,
  SessionListArguments,
  SessionRef,
} from "#gateway/contract/generated-contract";
import {
  decodeToolResult,
  receiveGatewayFrames,
  type GatewayFrame,
  type GatewayTarget,
} from "#gateway/transport/gateway-frames";

const maxResponseBytes = 4 * 1024 * 1024;
// `COMMAND_RESPONSE_BYTES` in `local_gateway_wire.rs`: a driving answer may give back a prompt of
// up to the submit request bound (4 MiB + 64 KiB) and carry one 512 KiB Router reply, each as
// structured content and again, escaped, in the content text.
const maxDrivingResponseBytes = 3 * (4 * 1024 * 1024 + 64 * 1024 + 512 * 1024) + 64 * 1024;
const origin = "http://agentstudio-gateway.invalid/mcp";

export class GatewayCallError extends Error {
  constructor(readonly detail: unknown) {
    super(detail instanceof Error ? detail.message : String(detail));
  }
}

export type PageSelectorQuery = typeof PageSelector.Type;

/** One screen page request in whole messages (`R35`): at most 200, or 600 for a search open. */
export interface ReadPageQuery {
  readonly selector: PageSelectorQuery;
  readonly messageLimit: number;
  readonly maxBytes: number;
}

export type GatewayPageReply = typeof ReadPageReply.Type;
export type GatewaySearchReply = typeof SearchReply.Type;
export type GatewayCounterSnapshot = typeof GatewayCounters.Type;
export type GatewayFocusResult = typeof SessionFocusResult.Type;
export type GatewayApprovalsReply = typeof SessionApprovalsReply.Type;
export type GatewayApprovalAnswerValue = typeof GatewayApprovalAnswer.Type;
export type GatewayDecideReply = typeof ApprovalDecideReply.Type;

/** One answer to one waiting request (`R51`): the operation id is minted per decision and kept on a retry. */
export interface ApprovalDecisionQuery {
  readonly requestId: string;
  readonly operationId: string;
  readonly answer: GatewayApprovalAnswerValue;
}

export type GatewayCommandResult = typeof SessionCommandResult.Type;

/**
 * One Router command request without the `address` and `readVersion` the daemon owns (M4). Its
 * `requestId` is a UUID the screen made once, before sending: the command's lasting id, so a
 * repeat of the same request is harmless and never acts twice (`R42`).
 */
export type RouterCommandRequest = Readonly<Record<string, unknown>> & {
  readonly requestId: string;
};

export interface SearchQuery {
  readonly words: string;
  readonly limit: number;
}

/** The most item bytes the screen asks a page to hold; the Gateway applies its own lower bound. */
export const PAGE_MAX_BYTES = 4 * 1024 * 1024;

export type GatewaySessionList = typeof SessionListReply.Type;
export interface GatewayClient extends Partial<GatewayExtCalls> {
  listSessions(
    query: { readonly workspaceId?: string; readonly titleFilter?: string },
    signal: AbortSignal,
  ): Effect.Effect<GatewaySessionList, GatewayCallError>;
  inspect(target: GatewayTarget, signal: AbortSignal): Effect.Effect<typeof InspectSession.Type, GatewayCallError>;
  observe(target: GatewayTarget, signal: AbortSignal): Effect.Effect<AsyncGenerator<GatewayFrame>, GatewayCallError>;
  /** Aborting `signal` closes the request, which cancels the Gateway's source read. */
  readPage(
    target: GatewayTarget,
    query: ReadPageQuery,
    signal: AbortSignal,
  ): Effect.Effect<GatewayPageReply, GatewayCallError>;
  /** Search every session of the target's endpoint; aborting cancels the source search. */
  search(
    target: GatewayTarget,
    query: SearchQuery,
    signal: AbortSignal,
  ): Effect.Effect<GatewaySearchReply, GatewayCallError>;
  stats(signal: AbortSignal): Effect.Effect<GatewayCounterSnapshot, GatewayCallError>;
  /**
   * Tell the Gateway the screen now shows `target` (`R10`). `switchNumber` is the screen's own
   * switch count: 1 or more, rising with every switch. A late or repeated switch is answered
   * with `accepted: false` and changes nothing.
   */
  focusSession(
    target: GatewayTarget,
    switchNumber: number,
    signal: AbortSignal,
  ): Effect.Effect<GatewayFocusResult, GatewayCallError>;
  /** Central's waiting approvals and questions for `target`, or why they cannot be read (never an empty list for that). */
  listWaitingApprovals(
    target: GatewayTarget,
    signal: AbortSignal,
  ): Effect.Effect<GatewayApprovalsReply, GatewayCallError>;
  /** Sends one answer to Central as the signed-in person; never over the link. */
  decideApproval(
    target: GatewayTarget,
    decision: ApprovalDecisionQuery,
    signal: AbortSignal,
  ): Effect.Effect<GatewayDecideReply, GatewayCallError>;
  /**
   * Send a prompt (start, steer, queue), a queue change, rename or fork (`R42`–`R44`, `R50`).
   * Answers within the call bound with where the command stands; a prompt too large for one
   * call is sent in pieces by the Gateway.
   */
  submitCommand(
    target: GatewayTarget,
    request: RouterCommandRequest,
    signal: AbortSignal,
  ): Effect.Effect<GatewayCommandResult, GatewayCallError>;
  /** Stop the named turn: it goes first and cancels prompts still being sent in pieces (`R49`). */
  interruptCommand(
    target: GatewayTarget,
    request: RouterCommandRequest,
    signal: AbortSignal,
  ): Effect.Effect<GatewayCommandResult, GatewayCallError>;
  /** Ask what happened to a command whose fate is unknown (`R43`): a question, never a send. */
  commandStatus(
    target: GatewayTarget,
    commandId: string,
    signal: AbortSignal,
  ): Effect.Effect<GatewayCommandResult, GatewayCallError>;
  /** Read a bounded range of a large message body; `commandId` is a fresh UUID for this read. */
  readBodyRange(
    target: GatewayTarget,
    commandId: string,
    request: Readonly<Record<string, unknown>>,
    signal: AbortSignal,
  ): Effect.Effect<GatewayCommandResult, GatewayCallError>;
}

export type GatewayTool =
  | "provider_session_inspect"
  | "events_observe"
  | "session_read_page"
  | "session_search"
  | "session_create"
  | "session_capabilities"
  | "session_fs_find"
  | "session_list"
  | "session_focus"
  | "gateway_stats"
  | "session_command_submit"
  | "session_command_interrupt"
  | "session_command_status"
  | "session_command_body_range"
  | "session_approvals_list"
  | "approval_decide";

export type GatewayTraceEvent =
  | {
      readonly kind: "gateway-request";
      readonly tool: GatewayTool;
      readonly requestId: string;
    }
  | {
      readonly kind: "gateway-response";
      readonly tool: GatewayTool;
      readonly requestId: string;
      readonly status: number;
    }
  | {
      readonly kind: "gateway-frame-consumed";
      readonly requestId: string;
      readonly frame: "history" | "snapshotEnd";
      readonly epoch: string;
      readonly sequence: string;
    };

export type GatewayTransport =
  | { readonly kind: "unixSocket"; readonly socketPath: string; readonly platformFetch?: typeof fetch }
  | {
      readonly kind: "fd3Relay";
      readonly fd?: number;
      readonly maxStreamBufferBytes?: number;
      readonly platformFetch?: never;
      readonly socketPath?: never;
    };

export type GatewayClientOptions = (
  | GatewayTransport
  | {
      readonly kind?: never;
      readonly socketPath: string;
      readonly platformFetch: typeof fetch;
    }
) & { readonly trace?: (event: GatewayTraceEvent) => void };

export function createGatewayClient(options: GatewayClientOptions): GatewayClient & GatewayExtCalls {
  const platformFetch =
    options.kind === "fd3Relay"
      ? createFd3PlatformFetch(options.fd, options.maxStreamBufferBytes)
      : (options.platformFetch ?? globalThis.fetch);

  function toolArguments(tool: GatewayTool, target: GatewayTarget | undefined, extra: unknown): unknown {
    switch (tool) {
      case "events_observe":
        return { target, timeoutSeconds: 86_400, maxEvents: 4096, maxBytes: 1_048_576 };
      case "provider_session_inspect":
        return { target };
      case "session_read_page":
      case "session_search":
      case "session_create":
      case "session_capabilities":
      case "session_fs_find":
      case "session_list":
      case "session_focus":
      case "gateway_stats":
      case "session_command_submit":
      case "session_command_interrupt":
      case "session_command_status":
      case "session_command_body_range":
      case "approval_decide":
        return extra;
      case "session_approvals_list":
        return { target };
    }
  }

  async function send(
    tool: GatewayTool,
    target: GatewayTarget | undefined,
    signal: AbortSignal,
    extra?: unknown,
  ): Promise<{ readonly response: Response; readonly requestId: string }> {
    if (target !== undefined) {
      Schema.decodeUnknownSync(SessionRef, { onExcessProperty: "error" })(target);
    }
    const requestId = crypto.randomUUID();
    const observe = tool === "events_observe";
    const body = JSON.stringify({
      jsonrpc: "2.0",
      id: requestId,
      method: "tools/call",
      params: { name: tool, arguments: toolArguments(tool, target, extra) },
    });
    options.trace?.({ kind: "gateway-request", tool, requestId });
    let response: Response;
    try {
      response = await platformFetch(origin, {
        ...(options.kind === "fd3Relay" ? {} : { unix: options.socketPath }),
        method: "POST",
        headers: {
          "agentstudio-wire-version": "1",
          "content-type": "application/json",
          accept: observe ? "text/event-stream" : "application/json",
        },
        body,
        timeout: false,
        redirect: "error",
        signal,
      });
    } catch (error) {
      throw new Error(
        `Unable to attach through the local Gateway socket: ${error instanceof Error ? error.message : String(error)}`,
      );
    }
    options.trace?.({ kind: "gateway-response", tool, requestId, status: response.status });
    if (response.status !== 200) {
      await requireContentType(response, "application/json");
      const refusal = Schema.decodeUnknownSync(EnvelopeRefusal, { onExcessProperty: "error" })(
        await readJson(response),
      );
      throw new Error(`Gateway refused (${refusal.envelopeError.code}): ${refusal.envelopeError.message}`);
    }
    if (observe && contentType(response) === "application/json") {
      decodeToolResult(await readJson(response), requestId, BoundedObservation);
      throw new Error("Gateway observation returned JSON without an SSE stream");
    }
    await requireContentType(response, observe ? "text/event-stream" : "application/json");
    return { response, requestId };
  }

  /** One driving call: refused before it is sent when its ids are not UUIDs or it names a field
   * the daemon owns; its answer must name the same command. */
  function drive(
    tool:
      | "session_command_submit"
      | "session_command_interrupt"
      | "session_command_status"
      | "session_command_body_range",
    target: GatewayTarget,
    commandId: string,
    toolArguments: unknown,
    routerRequest: Readonly<Record<string, unknown>> | undefined,
    signal: AbortSignal,
  ): Effect.Effect<GatewayCommandResult, GatewayCallError> {
    return Effect.tryPromise({
      try: async (): Promise<GatewayCommandResult> => {
        if (!uuidPattern.test(commandId)) {
          throw new Error("A command id is a lowercase UUID");
        }
        for (const owned of ["address", "readVersion"]) {
          if (routerRequest !== undefined && Object.hasOwn(routerRequest, owned)) {
            throw new Error(`A command request never names ${owned}: the daemon owns it`);
          }
        }
        const { response, requestId } = await send(tool, target, signal, toolArguments);
        const result = decodeToolResult(
          await readJson(response, maxDrivingResponseBytes),
          requestId,
          SessionCommandResult,
        );
        if (result.commandId !== commandId) {
          throw new Error("Gateway answered for a different command");
        }
        return result;
      },
      catch: (error): GatewayCallError => new GatewayCallError(error),
    });
  }

  return {
    ...gatewayExtCalls(
      async (tool, args, signal) => {
        const { response, requestId } = await send(tool, undefined, signal, args);
        return { wire: await readJson(response), requestId };
      },
      (error) => new GatewayCallError(error),
    ),
    listSessions(query, signal): Effect.Effect<GatewaySessionList, GatewayCallError> {
      return Effect.tryPromise({
        try: async (): Promise<GatewaySessionList> => {
          const args = Schema.decodeUnknownSync(SessionListArguments, { onExcessProperty: "error" })(query);
          const { response, requestId } = await send("session_list", undefined, signal, args);
          return decodeToolResult(await readJson(response), requestId, SessionListReply);
        },
        catch: (error): GatewayCallError => new GatewayCallError(error),
      });
    },
    inspect(target, signal): Effect.Effect<typeof InspectSession.Type, GatewayCallError> {
      return Effect.tryPromise({
        try: async (): Promise<typeof InspectSession.Type> => {
          const { response, requestId } = await send("provider_session_inspect", target, signal);
          const result = decodeToolResult(await readJson(response), requestId, InspectSession);
          if (
            result.target.sessionId !== target.sessionId ||
            result.target.endpoint.serviceId !== target.endpoint.serviceId ||
            result.target.endpoint.endpointId !== target.endpoint.endpointId
          ) {
            throw new Error("Gateway inspection returned a different session");
          }
          return result;
        },
        catch: (error): GatewayCallError => new GatewayCallError(error),
      });
    },
    observe(target, signal): Effect.Effect<AsyncGenerator<GatewayFrame>, GatewayCallError> {
      return Effect.tryPromise({
        try: async (): Promise<AsyncGenerator<GatewayFrame>> => {
          const { response, requestId } = await send("events_observe", target, signal);
          if (!response.body) throw new Error("Gateway observation has no body");
          const frames = receiveGatewayFrames(response.body, requestId, target);
          return options.trace ? traceDecodedFrames(frames, requestId, options.trace) : frames;
        },
        catch: (error): GatewayCallError => new GatewayCallError(error),
      });
    },
    readPage(target, query, signal): Effect.Effect<GatewayPageReply, GatewayCallError> {
      return Effect.tryPromise({
        try: async (): Promise<GatewayPageReply> => {
          const { response, requestId } = await send("session_read_page", target, signal, {
            target,
            selector: query.selector,
            messageLimit: Math.trunc(query.messageLimit),
            maxBytes: Math.trunc(query.maxBytes),
          });
          const reply = decodeToolResult(await readJson(response), requestId, ReadPageReply);
          if (
            reply.target.sessionId !== target.sessionId ||
            reply.target.endpoint.serviceId !== target.endpoint.serviceId ||
            reply.target.endpoint.endpointId !== target.endpoint.endpointId
          ) {
            throw new Error("Gateway page read returned a different session");
          }
          return reply;
        },
        catch: (error): GatewayCallError => new GatewayCallError(error),
      });
    },
    search(target, query, signal): Effect.Effect<GatewaySearchReply, GatewayCallError> {
      return Effect.tryPromise({
        try: async (): Promise<GatewaySearchReply> => {
          const { response, requestId } = await send("session_search", target, signal, {
            scope: { kind: "workspace", endpoint: target.endpoint },
            words: query.words,
            limit: Math.trunc(query.limit),
          });
          return decodeToolResult(await readJson(response), requestId, SearchReply);
        },
        catch: (error): GatewayCallError => new GatewayCallError(error),
      });
    },
    stats(signal): Effect.Effect<GatewayCounterSnapshot, GatewayCallError> {
      return Effect.tryPromise({
        try: async (): Promise<GatewayCounterSnapshot> => {
          const { response, requestId } = await send("gateway_stats", undefined, signal, {});
          return decodeToolResult(await readJson(response), requestId, GatewayCounters);
        },
        catch: (error): GatewayCallError => new GatewayCallError(error),
      });
    },
    focusSession(target, switchNumber, signal): Effect.Effect<GatewayFocusResult, GatewayCallError> {
      return Effect.tryPromise({
        try: async (): Promise<GatewayFocusResult> => {
          if (!Number.isSafeInteger(switchNumber) || switchNumber < 1) {
            throw new Error("A switch number is a whole number of 1 or more");
          }
          const { response, requestId } = await send("session_focus", target, signal, {
            target,
            switchNumber,
          });
          return decodeToolResult(await readJson(response), requestId, SessionFocusResult);
        },
        catch: (error): GatewayCallError => new GatewayCallError(error),
      });
    },
    listWaitingApprovals(target, signal): Effect.Effect<GatewayApprovalsReply, GatewayCallError> {
      return Effect.tryPromise({
        try: async (): Promise<GatewayApprovalsReply> => {
          const { response, requestId } = await send("session_approvals_list", target, signal);
          return decodeToolResult(await readJson(response), requestId, SessionApprovalsReply);
        },
        catch: (error): GatewayCallError => new GatewayCallError(error),
      });
    },
    decideApproval(target, decision, signal): Effect.Effect<GatewayDecideReply, GatewayCallError> {
      return Effect.tryPromise({
        try: async (): Promise<GatewayDecideReply> => {
          const { response, requestId } = await send("approval_decide", target, signal, {
            target,
            requestId: decision.requestId,
            operationId: decision.operationId,
            answer: decision.answer,
          });
          return decodeToolResult(await readJson(response), requestId, ApprovalDecideReply);
        },
        catch: (error): GatewayCallError => new GatewayCallError(error),
      });
    },
    submitCommand(target, request, signal): Effect.Effect<GatewayCommandResult, GatewayCallError> {
      const toolArguments = { target, request };
      return drive("session_command_submit", target, request.requestId, toolArguments, request, signal);
    },
    interruptCommand(target, request, signal): Effect.Effect<GatewayCommandResult, GatewayCallError> {
      const toolArguments = { target, request };
      return drive("session_command_interrupt", target, request.requestId, toolArguments, request, signal);
    },
    commandStatus(target, commandId, signal): Effect.Effect<GatewayCommandResult, GatewayCallError> {
      const toolArguments = { target, commandId };
      return drive("session_command_status", target, commandId, toolArguments, undefined, signal);
    },
    readBodyRange(target, commandId, request, signal): Effect.Effect<GatewayCommandResult, GatewayCallError> {
      const toolArguments = { target, commandId, request };
      return drive("session_command_body_range", target, commandId, toolArguments, request, signal);
    },
  };
}

const uuidPattern = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;

async function* traceDecodedFrames(
  frames: AsyncGenerator<GatewayFrame>,
  requestId: string,
  trace: (event: GatewayTraceEvent) => void,
): AsyncGenerator<GatewayFrame> {
  for await (const frame of frames) {
    if (frame.kind === "history" || frame.kind === "snapshotEnd") {
      trace({
        kind: "gateway-frame-consumed",
        requestId,
        frame: frame.kind,
        epoch: frame.cursor.epoch.toString(),
        sequence: frame.cursor.sequence.toString(),
      });
    }
    yield frame;
  }
}

function contentType(response: Response): string | undefined {
  return response.headers.get("content-type")?.split(";", 1)[0]?.trim().toLowerCase();
}

async function requireContentType(response: Response, expected: string): Promise<void> {
  if (contentType(response) === expected) return;
  await response.body?.cancel();
  throw new Error(`Gateway response did not supply ${expected}`);
}

async function readJson(response: Response, maxBytes = maxResponseBytes): Promise<unknown> {
  if (!response.body) throw new Error("Gateway JSON response has no body");
  const reader = response.body.getReader();
  const decoder = new TextDecoder("utf-8", { fatal: true });
  const text: string[] = [];
  let size = 0;
  try {
    while (true) {
      const next = await reader.read();
      if (next.done) break;
      size += next.value.length;
      if (size > maxBytes) throw new Error("Gateway JSON response too large");
      text.push(decoder.decode(next.value, { stream: true }));
    }
    text.push(decoder.decode());
    return parseWireJson(text.join(""));
  } finally {
    try {
      await reader.cancel();
    } finally {
      reader.releaseLock();
    }
  }
}
