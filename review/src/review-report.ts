import type { RulePieceResult, SdkReport, WorkUnavailableReason } from "@sunstack/sdk";

/** The probability a model gave to the last question judged on a piece's decision path. */
export interface LastJudgment {
  readonly question: string;
  readonly probability: number;
}

/** A place the checks ask the reviewer to look at. */
export type ReviewNudge =
  | {
      readonly kind: "finding";
      readonly file: string;
      readonly line: bigint;
      readonly rule: string;
      readonly message: string;
      /** Absent for a finding reached only by mechanical steps. */
      readonly judgment: LastJudgment | undefined;
    }
  | {
      readonly kind: "uncertain";
      readonly file: string;
      readonly line: bigint;
      readonly rule: string;
      /** Absent when no question was judged before the step that could not decide. */
      readonly judgment: LastJudgment | undefined;
    };

type RulebookIncompleteGap = NonNullable<
  Extract<RulePieceResult, { readonly outcome: "incomplete" }>["gap"]
>;

/** Why a started piece did not finish: the SDK's gap, named; `not_reported` when it gave none. */
export type IncompletePieceReason =
  | Extract<RulebookIncompleteGap, string>
  | "choice_options_exceeded"
  | "provider_failure"
  | "not_reported";

/** A rule piece the run selected but did not evaluate. */
export type UncheckedPiece =
  | {
      /** The run could not evaluate the piece at all, such as without a model key. */
      readonly kind: "unavailable";
      readonly file: string;
      readonly line: bigint;
      readonly rule: string;
      readonly reason: WorkUnavailableReason["kind"];
    }
  | {
      /** The piece was started and left unfinished, such as after a provider failure. */
      readonly kind: "incomplete";
      readonly file: string;
      readonly line: bigint;
      readonly rule: string;
      readonly reason: IncompletePieceReason;
    };

/** A file the run stopped short on before any rule piece in it had a result. */
export interface UnreachedFile {
  readonly file: string;
  /** Absent when the gap is not tied to one rule. */
  readonly rule: string | undefined;
  readonly reason: SdkReport["incomplete"][number]["reason"]["kind"];
}

export interface ReviewReport {
  readonly nudges: readonly ReviewNudge[];
  readonly unchecked: readonly UncheckedPiece[];
  readonly unreached: readonly UnreachedFile[];
  /** Rule pieces the evidence kinds selected in the named files. */
  readonly piecesSelected: number;
  /** Selected pieces that reached an ending: pass, finding, not applicable or uncertain. */
  readonly piecesEvaluated: number;
  readonly modelRequests: number;
}

export type ReviewStage = "load" | "check" | "run";
export type ReviewStopEnding = "invalid" | "unavailable" | "cancelled" | "failed";

export type ReviewStopped = {
  readonly kind: "stopped";
  readonly stage: ReviewStage;
  readonly ending: ReviewStopEnding;
  readonly problems: readonly string[];
  /** Results the run produced before it stopped; they are incomplete. */
  readonly partial: ReviewReport | undefined;
};

export type ReviewRunOutcome =
  | { readonly kind: "completed"; readonly report: ReviewReport }
  | { readonly kind: "incomplete"; readonly report: ReviewReport; readonly gaps: readonly string[] }
  | ReviewStopped;
