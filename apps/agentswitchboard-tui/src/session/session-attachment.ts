import type { SessionAliasMap } from "#app/opencode/shim-session-aliases";
import type {
  SessionCapabilitiesReply,
  SessionCreateArguments,
  SessionCreateReply,
  SessionFsFindArguments,
  SessionFsFindReply,
} from "#gateway/contract/generated-contract";
import type { ApprovalGatewayPort } from "#app/approvals/session-approval-controller";
import type { SessionDrivingPort } from "#app/driving/session-driving-controller";
import type { GatewayPageReader } from "#app/opencode/publication-gate";
import type { GatewaySearchReader } from "#app/opencode/shim-search-routes";

export interface AttachmentCursor {
  readonly epoch: bigint;
  readonly sequence: bigint;
}

export interface TranscriptEntry {
  readonly id: string;
  readonly kind: "user" | "notice" | "assistant";
  readonly created: number;
  readonly text: string;
  readonly completed?: boolean;
  readonly partOrdinal?: number;
  readonly isNewPart?: boolean;
  readonly isLastTextPart?: boolean;
  readonly isUpdate?: boolean;
  /** A user row's Router item id, which `id` is derived from and cannot be turned back into. */
  readonly routerItemId?: string;
}

export interface AttachedSession {
  readonly id: string;
  readonly title: string;
  readonly workspace: {
    readonly directory: string;
    readonly projectId: string;
    readonly name: string;
  };
  readonly created: number;
}

export interface SessionSnapshot {
  readonly session: AttachedSession;
  readonly cursor: AttachmentCursor;
  readonly entries: readonly TranscriptEntry[];
}

export type TranscriptChange =
  | { readonly kind: "entry"; readonly entry: TranscriptEntry }
  | { readonly kind: "progress" }
  | {
      readonly kind: "turn";
      readonly status: "busy" | "idle";
      /** The Router's own id for the turn, which a stop names (R46); absent where none is given. */
      readonly turnId?: string;
    };

export type TranscriptEvent = TranscriptChange & { readonly cursor: AttachmentCursor };

export type AttachmentObservation =
  | { readonly kind: "snapshot"; readonly snapshot: SessionSnapshot }
  | { readonly kind: "event"; readonly event: TranscriptEvent }
  | { readonly kind: "gap"; readonly reason: "lag" | "epoch" | "eventTooLarge" }
  | {
      readonly kind: "ended";
      /** The last five are a live follow's honest endings, each its own (R6, R15, R54). */
      readonly reason:
        | "completed"
        | "cancelled"
        | "closed"
        | "continue"
        | "startAgain"
        | "stop"
        | "notAdmitted"
        | "lost";
    };

export interface SessionAttachment {
  readonly observations: ReadableStream<AttachmentObservation>;
  readonly pageReader?: GatewayPageReader;
  readonly searchReader?: GatewaySearchReader;
  close(): void;
}

export type AttachmentAdmission =
  | { readonly kind: "attached"; readonly attachment: SessionAttachment }
  | { readonly kind: "denied" };

/** The Gateway's answer to the screen's switch (`R10`): a late or repeated switch is not accepted. */
export interface ScreenFocusAnswer {
  readonly accepted: boolean;
  readonly currentSwitchNumber: bigint;
}

export interface WorkspaceExt {
  endpointId?(id: string): string;
  useAliases?(aliases: SessionAliasMap): void;
  createSession(args: typeof SessionCreateArguments.Type, signal: AbortSignal): Promise<typeof SessionCreateReply.Type>;
  capabilities(sessionId: string, signal: AbortSignal): Promise<typeof SessionCapabilitiesReply.Type>;
  fsFind(
    sessionId: string,
    query: Omit<typeof SessionFsFindArguments.Type, "target">,
    signal: AbortSignal,
  ): Promise<typeof SessionFsFindReply.Type>;
}
export interface SessionAttachmentPort {
  readonly workspaceExt?: WorkspaceExt;
  open(sessionId: string): Promise<AttachmentAdmission>;
  /**
   * Tell the Gateway the screen now shows `sessionId` under `switchNumber` (1 or more, rising
   * with every switch). Absent where no Gateway stands behind the port (the in-process fixture).
   */
  readonly focus?: (sessionId: string, switchNumber: number, signal: AbortSignal) => Promise<ScreenFocusAnswer>;
  /** The Gateway's driving calls (M4). Absent where no Gateway stands behind the port. */
  readonly driving?: SessionDrivingPort;
  /**
   * Central's approvals and questions for this machine's sessions, read and answered as the
   * signed-in person through the Gateway, never over the link (`R51`). Absent where no Gateway
   * stands behind the port.
   */
  readonly approvals?: ApprovalGatewayPort;
}
