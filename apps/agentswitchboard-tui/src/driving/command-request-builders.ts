import type { RouterCommandRequest } from "#gateway/transport/gateway-client";

/**
 * The Router command requests this screen makes (M4, gw/DEL-05). The Gateway reads only a
 * request's lasting id, whether it is a prompt or a stop, and a prompt's text; every other field
 * goes to the Router as written here, and the daemon adds the address and read version it owns.
 */

/** A19: a request up to this many encoded bytes goes up in one call; a larger one in pieces. */
export const COMMAND_INLINE_MAX_BYTES = 384 * 1024;

/**
 * The largest request this screen sends. The Gateway takes a submit of up to
 * `COMMAND_REQUEST_BYTES` (4 MiB + 64 KiB) including its envelope; the envelope's room is kept.
 */
export const COMMAND_REQUEST_MAX_BYTES = 4 * 1024 * 1024;

/**
 * How long any command may wait for the Router before it is stale and refused there. The Router
 * requires `expiresAtMs` on every command, and neither the Gateway nor the daemon adds it.
 */
const COMMAND_LIFETIME_MS = 60_000;

/** Enter sends now (D20): the Router starts a turn or steers the running one. */
export type PromptDelivery = "sendNow" | "queue";

/** Makes one canonical lowercase UUIDv7 (R42): the command's lasting id. */
export function mintCommandId(nowMs: number, randomBytes: (count: number) => Uint8Array): string {
  const bytes = randomBytes(16);
  let time = BigInt(Math.max(0, Math.floor(nowMs)));
  for (let index = 5; index >= 0; index -= 1) {
    bytes[index] = Number(time & 0xffn);
    time >>= 8n;
  }
  bytes[6] = 0x70 | ((bytes[6] ?? 0) & 0x0f);
  bytes[8] = 0x80 | ((bytes[8] ?? 0) & 0x3f);
  const hex = [...bytes].map((byte) => byte.toString(16).padStart(2, "0")).join("");
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
}

export interface PromptRequestInput {
  readonly commandId: string;
  readonly text: string;
  readonly delivery: PromptDelivery;
  /** The TUI's own row id, which the Router records with the message (R47). */
  readonly displayAlias: string;
  readonly nowMs: number;
}

/** A prompt: `autoPrompt` for Enter (D20, R45), `queuePrompt` for the queue key (R48). */
export function promptRequest(input: PromptRequestInput): RouterCommandRequest {
  return {
    requestId: input.commandId,
    displayAlias: input.displayAlias,
    expiresAtMs: input.nowMs + COMMAND_LIFETIME_MS,
    action: {
      kind: input.delivery === "queue" ? "queuePrompt" : "autoPrompt",
      parts: [{ kind: "text", text: input.text }],
      settings: {},
    },
  };
}

/** A stop naming the Router's own id for the running turn (R46, R49). */
export function interruptRequest(commandId: string, targetTurnId: string, nowMs: number): RouterCommandRequest {
  return {
    requestId: commandId,
    expiresAtMs: nowMs + COMMAND_LIFETIME_MS,
    action: { kind: "interruptTurn", targetTurnId },
  };
}

/** The Router's own title for the session (R56). */
export function renameRequest(commandId: string, title: string, nowMs: number): RouterCommandRequest {
  return {
    requestId: commandId,
    expiresAtMs: nowMs + COMMAND_LIFETIME_MS,
    action: { kind: "renameSession", title },
  };
}

/**
 * A fork of the whole session, or cut at one message (R57): the Router's `forkSession` with its
 * optional `cutItemId`. The Gateway passes it through unread.
 */
export function forkRequest(
  commandId: string,
  cutMessageId: string | undefined,
  nowMs: number,
): RouterCommandRequest {
  return {
    requestId: commandId,
    expiresAtMs: nowMs + COMMAND_LIFETIME_MS,
    action: cutMessageId === undefined
      ? { kind: "forkSession" }
      : { kind: "forkSession", cutItemId: cutMessageId },
  };
}

/** The request's size as the Gateway measures it: its compact JSON in UTF-8 bytes. */
export function encodedRequestBytes(request: RouterCommandRequest): number {
  return new TextEncoder().encode(JSON.stringify(request)).byteLength;
}
