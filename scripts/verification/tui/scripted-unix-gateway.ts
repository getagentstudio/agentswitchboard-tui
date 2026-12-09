import { mkdirSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";

export interface ScriptedRecord {
  readonly sequence: bigint;
  readonly event: unknown;
}

export interface ScriptedGatewayOptions {
  readonly socketPath: string;
  readonly history: readonly ScriptedRecord[];
  readonly sessionHistories?: Readonly<Record<string, readonly ScriptedRecord[]>>;
  readonly epoch?: bigint;
  readonly inspectDelayMs?: number;
  readonly pageDelayMs?: number;
  readonly emitProtocolErrorOnObserve?: { readonly code: string; readonly message: string };
  readonly onPageRequested?: (query: { readonly beforeSequence?: bigint; readonly limit: number }) => void;
}

export interface ScriptedGatewayHandle {
  readonly socketPath: string;
  readonly pageRequests: number;
  pageRequestsFor(sessionId: string): number;
  setHistory(next: readonly ScriptedRecord[]): void;
  setSessionHistory(sessionId: string, next: readonly ScriptedRecord[]): void;
  setDelays(delays: { readonly inspectDelayMs?: number; readonly pageDelayMs?: number }): void;
  pushLive(record: ScriptedRecord): void;
  pushLiveToSession(sessionId: string, record: ScriptedRecord): void;
  pushGap(reason: "lag" | "epoch"): void;
  endObserve(reason?: "completed" | "cancelled"): void;
  stop(): void;
}

function isPlainRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function serializeWithBigInt(value: unknown): string {
  // Emit bigint fields as raw JSON integers to match Rust serde u64 wire framing.
  const sentinel = "__BIGINT_SENTINEL__";
  const json = JSON.stringify(value, (_key, entry) =>
    typeof entry === "bigint" ? `${sentinel}${entry.toString()}${sentinel}` : entry,
  );
  return json.replaceAll(new RegExp(`"${sentinel}(-?\\d+)${sentinel}"`, "g"), "$1");
}

function jsonRpcToolResult(id: string | number, structured: unknown): Response {
  const structuredJson = serializeWithBigInt(structured);
  const body = `{"jsonrpc":"2.0","id":${JSON.stringify(id)},"result":{"isError":false,"content":[{"type":"text","text":${JSON.stringify(structuredJson)}}],"structuredContent":${structuredJson}}}`;
  return new Response(body, { headers: { "content-type": "application/json" } });
}

function formatSseFrame(eventName: string, payload: unknown): string {
  return `event: ${eventName}\ndata: ${serializeWithBigInt(payload)}\n\n`;
}

/**
 * Real local Unix-socket HTTP server speaking the exact `agentstudio-gateway`
 * `/mcp` JSON-RPC + SSE observation + `session_read_page` protocol for compiled
 * `V12` fault schedules (F4).
 */
export function startScriptedUnixGateway(options: ScriptedGatewayOptions): ScriptedGatewayHandle {
  rmSync(options.socketPath, { force: true });
  const epoch = options.epoch ?? 1n;
  const encoder = new TextEncoder();
  const activeControllers = new Set<ReadableStreamDefaultController<Uint8Array>>();
  const activeControllersBySession = new Map<
    string,
    Set<ReadableStreamDefaultController<Uint8Array>>
  >();
  const pendingLiveBeforeAttach: ScriptedRecord[] = [];
  const pendingLiveBySession = new Map<string, ScriptedRecord[]>();
  let history: readonly ScriptedRecord[] = [...options.history];
  const sessionHistories = new Map<string, readonly ScriptedRecord[]>(
    Object.entries(options.sessionHistories ?? {}),
  );
  const historyFor = (sessionId: string): readonly ScriptedRecord[] =>
    sessionHistories.get(sessionId) ?? history;
  let lastEmittedSequence = history.at(-1)?.sequence ?? 0n;
  let inspectDelayMs = options.inspectDelayMs ?? 0;
  let pageDelayMs = options.pageDelayMs ?? 0;
  let pageRequests = 0;
  const pageRequestsBySession = new Map<string, number>();

  const enqueueToObservers = (text: string): void => {
    const bytes = encoder.encode(text);
    for (const controller of [...activeControllers]) {
      try {
        controller.enqueue(bytes);
      } catch {
        activeControllers.delete(controller);
      }
    }
  };

  const server = Bun.serve({
    unix: options.socketPath,
    async fetch(request: Request): Promise<Response> {
      const url = new URL(request.url);
      if (request.method !== "POST" || url.pathname !== "/mcp") {
        return new Response("Not Found", { status: 404 });
      }
      const rawBody = await request.text();
      const parsedBody: unknown = JSON.parse(rawBody);
      if (!isPlainRecord(parsedBody)) {
        return new Response("Bad Request", { status: 400 });
      }
      const rpcId =
        typeof parsedBody.id === "string" || typeof parsedBody.id === "number" ? parsedBody.id : 0;
      const params = isPlainRecord(parsedBody.params) ? parsedBody.params : undefined;
      const tool = typeof params?.name === "string" ? params.name : undefined;
      const args = isPlainRecord(params?.arguments) ? params.arguments : {};
      const target = isPlainRecord(args.target)
        ? args.target
        : {
            endpoint: { serviceId: "00000000-0000-4000-8000-000000000001", endpointId: "claude-local" },
            sessionId: "ses_fixture",
          };
      const sessionId =
        typeof target.sessionId === "string" && target.sessionId.length > 0
          ? target.sessionId
          : "ses_fixture";
      const sessionHistory = historyFor(sessionId);

      if (tool === "provider_session_inspect") {
        if (inspectDelayMs > 0) {
          await Bun.sleep(inspectDelayMs);
        }
        return jsonRpcToolResult(rpcId, {
          target,
          state: "idle",
          capabilities: {
            load: false,
            resume: false,
            close: false,
            list: false,
            steer: false,
            modes: false,
            configOptions: false,
            elicitation: false,
            usage: false,
            promptContent: { image: false, audio: false, embeddedContext: false },
            authStatus: { kind: "notReported" },
          },
          history: "available",
        });
      }

      if (tool === "session_read_page") {
        pageRequests += 1;
        pageRequestsBySession.set(sessionId, (pageRequestsBySession.get(sessionId) ?? 0) + 1);
        const beforeRaw = args.beforeSequence;
        const beforeSequence =
          typeof beforeRaw === "number" || typeof beforeRaw === "string"
            ? BigInt(beforeRaw)
            : undefined;
        const limit = typeof args.limit === "number" ? args.limit : 20;
        options.onPageRequested?.({ beforeSequence, limit });
        if (pageDelayMs > 0) {
          await Bun.sleep(pageDelayMs);
        }
        const eligible =
          beforeSequence !== undefined
            ? sessionHistory.filter((rec) => rec.sequence < beforeSequence)
            : [...sessionHistory];
        const slice = eligible.slice(-limit);
        const hasMore = eligible.length > slice.length;
        const asOfSequence = sessionHistory.at(-1)?.sequence ?? 0n;
        const firstSlice = slice[0];
        const lastSlice = slice.at(-1);
        return jsonRpcToolResult(rpcId, {
          target,
          epoch,
          asOfSequence,
          items: slice.map((rec) => ({ sequence: rec.sequence, event: rec.event })),
          hasMore,
          ...(firstSlice !== undefined ? { oldestSequence: firstSlice.sequence } : {}),
          ...(lastSlice !== undefined ? { newestSequence: lastSlice.sequence } : {}),
        });
      }

      if (tool === "events_observe") {
        const stream = new ReadableStream<Uint8Array>({
          start(controller) {
            if (options.emitProtocolErrorOnObserve) {
              controller.enqueue(
                encoder.encode(
                  formatSseFrame("protocolError", {
                    code: options.emitProtocolErrorOnObserve.code,
                    message: options.emitProtocolErrorOnObserve.message,
                  }),
                ),
              );
              controller.close();
              return;
            }
            for (const rec of sessionHistory) {
              controller.enqueue(
                encoder.encode(
                  formatSseFrame("item", {
                    cursor: { epoch: epoch.toString(), sequence: rec.sequence.toString() },
                    phase: "history",
                    record: { sequence: rec.sequence, event: rec.event },
                  }),
                ),
              );
            }
            const cutSeq = sessionHistory.at(-1)?.sequence ?? 0n;
            lastEmittedSequence = cutSeq;
            controller.enqueue(
              encoder.encode(
                formatSseFrame("snapshotEnd", {
                  cursor: { epoch: epoch.toString(), sequence: cutSeq.toString() },
                }),
              ),
            );
            activeControllers.add(controller);
            let sessionSet = activeControllersBySession.get(sessionId);
            if (!sessionSet) {
              sessionSet = new Set();
              activeControllersBySession.set(sessionId, sessionSet);
            }
            sessionSet.add(controller);
            const queuedForSession = pendingLiveBySession.get(sessionId) ?? [];
            const queuedAll =
              sessionId === "ses_fixture"
                ? [
                    ...pendingLiveBeforeAttach.splice(0, pendingLiveBeforeAttach.length),
                    ...queuedForSession.splice(0, queuedForSession.length),
                  ]
                : queuedForSession.splice(0, queuedForSession.length);
            for (const queued of queuedAll) {
              lastEmittedSequence = queued.sequence;
              controller.enqueue(
                encoder.encode(
                  formatSseFrame("item", {
                    cursor: { epoch: epoch.toString(), sequence: queued.sequence.toString() },
                    phase: "live",
                    record: { sequence: queued.sequence, event: queued.event },
                  }),
                ),
              );
            }
          },
          cancel() {
            for (const controller of [...activeControllers]) {
              activeControllers.delete(controller);
            }
            activeControllersBySession.delete(sessionId);
          },
        });
        return new Response(stream, {
          headers: { "content-type": "text/event-stream", "cache-control": "no-cache" },
        });
      }

      return Response.json(
        { jsonrpc: "2.0", id: rpcId, error: { code: -32601, message: `Unknown tool: ${String(tool)}` } },
        { status: 400 },
      );
    },
  });

  return {
    socketPath: options.socketPath,
    get pageRequests(): number {
      return pageRequests;
    },
    pageRequestsFor(targetSessionId: string): number {
      return pageRequestsBySession.get(targetSessionId) ?? 0;
    },
    setHistory(next: readonly ScriptedRecord[]): void {
      history = [...next];
    },
    setSessionHistory(targetSessionId: string, next: readonly ScriptedRecord[]): void {
      sessionHistories.set(targetSessionId, [...next]);
    },
    setDelays(delays): void {
      if (delays.inspectDelayMs !== undefined) inspectDelayMs = delays.inspectDelayMs;
      if (delays.pageDelayMs !== undefined) pageDelayMs = delays.pageDelayMs;
    },
    pushLive(record: ScriptedRecord): void {
      if (activeControllers.size === 0) {
        pendingLiveBeforeAttach.push(record);
        return;
      }
      lastEmittedSequence = record.sequence;
      enqueueToObservers(
        formatSseFrame("item", {
          cursor: { epoch: epoch.toString(), sequence: record.sequence.toString() },
          phase: "live",
          record: { sequence: record.sequence, event: record.event },
        }),
      );
    },
    pushLiveToSession(targetSessionId: string, record: ScriptedRecord): void {
      const targets = activeControllersBySession.get(targetSessionId);
      if (!targets || targets.size === 0) {
        const queued = pendingLiveBySession.get(targetSessionId) ?? [];
        queued.push(record);
        pendingLiveBySession.set(targetSessionId, queued);
        return;
      }
      const bytes = encoder.encode(
        formatSseFrame("item", {
          cursor: { epoch: epoch.toString(), sequence: record.sequence.toString() },
          phase: "live",
          record: { sequence: record.sequence, event: record.event },
        }),
      );
      for (const controller of [...targets]) {
        try {
          controller.enqueue(bytes);
        } catch {
          targets.delete(controller);
          activeControllers.delete(controller);
        }
      }
    },
    pushGap(reason: "lag" | "epoch"): void {
      enqueueToObservers(
        formatSseFrame("gap", {
          cursor: { epoch: epoch.toString(), sequence: lastEmittedSequence.toString() },
          reason,
        }),
      );
      for (const controller of [...activeControllers]) {
        try {
          controller.close();
        } catch {
          // Already closed.
        }
        activeControllers.delete(controller);
      }
    },
    endObserve(reason: "completed" | "cancelled" = "completed"): void {
      enqueueToObservers(formatSseFrame("ended", { reason }));
      for (const controller of [...activeControllers]) {
        try {
          controller.close();
        } catch {
          // Already closed.
        }
        activeControllers.delete(controller);
      }
    },
    stop(): void {
      for (const controller of [...activeControllers]) {
        try {
          controller.close();
        } catch {
          // Already closed.
        }
        activeControllers.delete(controller);
      }
      server.stop(true);
      rmSync(options.socketPath, { force: true });
    },
  };
}

export function makeSimpleHistory(): ScriptedRecord[] {
  return [
    {
      sequence: 10n,
      event: {
        kind: "sessionItem",
        item: {
          id: "v12_u1",
          turn: "t1",
          order: "1",
          firstSeenAtMs: 1_700_000_000_000,
          body: {
            kind: "user",
            body: { kind: "message", sender: "", text: { cut: false, text: "V12 initial prompt" } },
          },
        },
      },
    },
    {
      sequence: 20n,
      event: {
        kind: "sessionItem",
        item: {
          id: "v12_a1",
          turn: "t1",
          order: "2",
          firstSeenAtMs: 1_700_000_000_001,
          body: {
            kind: "assistant",
            group: { id: "v12_grp_1", order: "2" },
            body: { kind: "message", text: { cut: false, text: "V12 witnessed history row" } },
          },
        },
      },
    },
  ];
}

export function makeMultiPartHistory(): ScriptedRecord[] {
  return [
    {
      sequence: 10n,
      event: {
        kind: "sessionItem",
        item: {
          id: "mp_u1",
          turn: "t_mp",
          order: "1",
          firstSeenAtMs: 1_700_000_000_000,
          body: {
            kind: "user",
            body: { kind: "message", sender: "", text: { cut: false, text: "Run multipart check" } },
          },
        },
      },
    },
    {
      sequence: 20n,
      event: {
        kind: "sessionItem",
        item: {
          id: "mp_text_1",
          turn: "t_mp",
          order: "2",
          firstSeenAtMs: 1_700_000_000_001,
          body: {
            kind: "assistant",
            group: { id: "grp_mp", order: "2" },
            body: { kind: "message", text: { cut: false, text: "Multipart first paragraph" } },
          },
        },
      },
    },
    {
      sequence: 30n,
      event: {
        kind: "sessionItem",
        item: {
          id: "mp_tool_1",
          turn: "t_mp",
          order: "3",
          firstSeenAtMs: 1_700_000_000_002,
          body: {
            kind: "assistant",
            group: { id: "grp_mp", order: "2" },
            body: {
              kind: "toolCall",
              call: {
                kind: "execute",
                action: { kind: "shell", command: { cut: false, text: "echo multipart-ok" } },
                locations: [],
                state: { kind: "completed", output: { cut: false, text: "multipart-ok" }, exitCode: 0 },
              },
            },
          },
        },
      },
    },
    {
      sequence: 40n,
      event: {
        kind: "sessionItem",
        item: {
          id: "mp_text_2",
          turn: "t_mp",
          order: "4",
          firstSeenAtMs: 1_700_000_000_003,
          body: {
            kind: "assistant",
            group: { id: "grp_mp", order: "2" },
            body: { kind: "message", text: { cut: false, text: "Multipart second paragraph" } },
          },
        },
      },
    },
  ];
}

export function writeFaultPlugin(dir: string, code: string): string {
  mkdirSync(dir, { recursive: true, mode: 0o700 });
  writeFileSync(join(dir, "tui.tsx"), code, { mode: 0o600 });
  return dir;
}
