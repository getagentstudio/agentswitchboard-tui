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
  | { readonly kind: "turn"; readonly status: "busy" | "idle" };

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

export interface SessionAttachmentPort {
  open(sessionId: string): Promise<AttachmentAdmission>;
}
