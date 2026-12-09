import type { SessionMessageInfo } from "#opencode-client";
import type { SearchOpenArm } from "#app/opencode/publication-search-open";

/** The shim's answer to one OpenCode transcript page request. */
export interface PageAnswer {
  readonly status: 200 | 409 | 503;
  readonly data?: readonly SessionMessageInfo[];
  readonly nextCursor?: string;
  readonly error?: string;
  readonly groupId?: string;
  readonly cutSequence?: bigint;
}

/** One witnessed page load: a first page, or one older chain (R22). */
export interface LoadGroup {
  readonly id: string;
  /** Monotonic across one gate's loads; orders a load against a search-open arm. */
  readonly serial: number;
  readonly kind: "first" | "older";
  readonly cutSequence: bigint;
  readonly generation: number;
  state: "awaitingAck" | "streaming" | "awaitingWitness" | "witnessed" | "retired";
  step: number;
  readonly seenMessageIds: Set<string>;
  readonly emittedMessagesAsc: SessionMessageInfo[];
  endedHistory: boolean;
  moreAfterLoad: boolean;
  /** The pin this group's pages are read under. */
  pinId?: string;
  /** Set when this first-page load claimed the search-open arm with its witness ACK. */
  searchOpen?: SearchOpenArm;
  /** The claimed open has been answered (opened or declined) and needs no retirement event. */
  searchOpenSettled?: boolean;
}

export function newLoadGroup(input: {
  readonly kind: "first" | "older";
  readonly serial: number;
  readonly cutSequence: bigint;
  readonly generation: number;
  readonly seedIds?: ReadonlySet<string>;
}): LoadGroup {
  return {
    id: `${input.kind === "first" ? "F" : "G"}${input.serial}`,
    serial: input.serial,
    kind: input.kind,
    cutSequence: input.cutSequence,
    generation: input.generation,
    state: "awaitingAck",
    step: 1,
    seenMessageIds: new Set(input.seedIds),
    emittedMessagesAsc: [],
    endedHistory: false,
    moreAfterLoad: input.kind === "older",
  };
}
