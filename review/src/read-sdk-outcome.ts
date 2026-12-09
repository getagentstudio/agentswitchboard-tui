// Turns the SDK's load, check and run outcomes into the review's own outcome types. Each reader
// takes only the parts of an SDK value it uses, so an SDK report is passed as it is.
import type {
  CheckOutcome,
  Diagnostic,
  LoadOutcome,
  LoadedConfiguration,
  RulePieceResult,
  SdkFailure,
  SdkReport,
} from "@sunstack/sdk";

import type {
  IncompletePieceReason,
  LastJudgment,
  ReviewNudge,
  ReviewReport,
  ReviewRunOutcome,
  ReviewStage,
  ReviewStopEnding,
  ReviewStopped,
  UncheckedPiece,
  UnreachedFile,
} from "./review-report.ts";

// The SDK does not export its judgment answer type by name; it is read off the report.
type JudgmentAnswer = SdkReport["uncertain"][number]["answers"][string];
type AskedQuestions = ReadonlyMap<string, ReadonlyMap<string, string>>;
type SdkFinding = SdkReport["findings"][number];

/** The parts of an SDK report the review reads. */
export interface ReportInput {
  readonly findings: readonly Pick<SdkFinding, "file" | "line" | "rule" | "message" | "judgment">[];
  readonly results: SdkReport["results"];
  readonly incomplete: SdkReport["incomplete"];
  readonly usage: Pick<SdkReport["usage"], "model_requests">;
}

/** The SDK's run outcome, with each report narrowed to the parts the review reads. */
export type RunOutcomeInput =
  | { readonly kind: "completed"; readonly report: ReportInput }
  | {
      readonly kind: "invalid";
      readonly diagnostics: readonly Diagnostic[];
      readonly report: ReportInput | null;
    }
  | { readonly kind: "unavailable"; readonly diagnostics: readonly Diagnostic[] }
  | { readonly kind: "incomplete"; readonly report: ReportInput }
  | { readonly kind: "cancelled"; readonly report: ReportInput | null }
  | { readonly kind: "failed"; readonly failure: SdkFailure; readonly report: ReportInput | null };

export type ReviewConfigurationLoad =
  | { readonly kind: "loaded"; readonly configuration: LoadedConfiguration }
  | { readonly kind: "stopped"; readonly outcome: ReviewStopped };

export type ReviewAdmission = { readonly kind: "admitted" } | ReviewStopped;

export function describeDiagnostics(diagnostics: readonly Diagnostic[]): readonly string[] {
  return diagnostics.map((diagnostic) => {
    const where = diagnostic.path === null ? "" : ` at ${diagnostic.path}`;
    const field = diagnostic.json_path.length > 0 ? ` (${diagnostic.json_path.join(".")})` : "";
    return `${diagnostic.code}${field}${where}: ${diagnostic.message}`;
  });
}

export function describeFailure(failure: SdkFailure): readonly string[] {
  return [`${failure.phase}: ${failure.reason}: ${failure.message}`];
}

function stopped(
  stage: ReviewStage,
  ending: ReviewStopEnding,
  problems: readonly string[],
  partial?: ReviewReport,
): ReviewStopped {
  return { kind: "stopped", stage, ending, problems, partial };
}

function assertNever(value: never): never {
  throw new Error(`Unhandled SDK value: ${JSON.stringify(value)}`);
}

/** Maps each rule name to the question each of its asking steps asks. */
export function collectAskedQuestions(configuration: LoadedConfiguration): AskedQuestions {
  const askedByRule = new Map<string, ReadonlyMap<string, string>>();
  for (const rulebook of configuration.configuration.rulebooks) {
    for (const entry of Object.values(rulebook.entries.value)) {
      const askedByStep = new Map<string, string>();
      for (const [stepName, step] of Object.entries(entry.decision.steps)) {
        if ("ask" in step) askedByStep.set(stepName, step.ask);
      }
      askedByRule.set(entry.name, askedByStep);
    }
  }
  return askedByRule;
}

function answerProbability(answer: JudgmentAnswer): number {
  switch (answer.type) {
    case "noul":
      return answer.yes_probability;
    case "choice":
    case "score":
      return answer.confidence;
    default:
      return assertNever(answer);
  }
}

/** Walks the decision path backwards to the last step that asked a question with an answer. */
export function findLastJudgment(
  askedByStep: ReadonlyMap<string, string> | undefined,
  path: readonly string[],
  answers: Readonly<Record<string, JudgmentAnswer>> | undefined,
): LastJudgment | undefined {
  for (const stepName of path.toReversed()) {
    const question = askedByStep?.get(stepName);
    const answer = question === undefined ? undefined : answers?.[question];
    if (question !== undefined && answer !== undefined) {
      return { question, probability: answerProbability(answer) };
    }
  }
  return undefined;
}

type IncompleteGap = Extract<RulePieceResult, { readonly outcome: "incomplete" }>["gap"];

function nameIncompleteGap(gap: IncompleteGap): IncompletePieceReason {
  if (gap === undefined || gap === null) return "not_reported";
  if (typeof gap === "string") return gap;
  return gap.provider_failure === undefined ? "choice_options_exceeded" : "provider_failure";
}

type IncompletePart = ReportInput["incomplete"][number];

/** The file a gap is about: its own, or the one a selection gap names. */
function fileOfGap(part: IncompletePart): string | null {
  if (part.file !== null) return part.file;
  return part.reason.kind === "selection_unavailable" ? part.reason.file : null;
}

/**
 * Files the SDK names in a gap with no piece result of their own for that gap's rule, such as
 * when evidence selection failed before any piece was made. A gap on a rule that has a piece
 * result in the file is listed with that piece instead; a gap tied to no rule is covered by
 * any result in the file.
 */
function findUnreachedFiles(report: ReportInput): readonly UnreachedFile[] {
  const filesWithResults = new Set(report.results.map((result) => result.file));
  const ruleFilesWithResults = new Set(
    report.results.map((result) => `${result.file}\0${result.name}`),
  );
  const unreached = new Map<string, UnreachedFile>();
  for (const part of report.incomplete) {
    const gapFile = fileOfGap(part);
    if (gapFile === null) continue;
    const covered =
      part.rule === null
        ? filesWithResults.has(gapFile)
        : ruleFilesWithResults.has(`${gapFile}\0${part.rule}`);
    if (covered) continue;
    const file: UnreachedFile = {
      file: gapFile,
      rule: part.rule ?? undefined,
      reason: part.reason.kind,
    };
    unreached.set(`${file.file}\0${file.rule ?? ""}\0${file.reason}`, file);
  }
  return [...unreached.values()];
}

export function readReport(report: ReportInput, asked: AskedQuestions): ReviewReport {
  const findings = report.findings.map((finding): ReviewNudge => ({
    kind: "finding",
    file: finding.file,
    line: finding.line,
    rule: finding.rule,
    message: finding.message,
    judgment:
      finding.judgment === null
        ? undefined
        : findLastJudgment(
            asked.get(finding.rule),
            finding.judgment.path_taken,
            finding.judgment.answers,
          ),
  }));
  const uncertain: ReviewNudge[] = [];
  const unchecked: UncheckedPiece[] = [];
  let piecesEvaluated = 0;
  for (const result of report.results) {
    const place = { file: result.file, line: result.first_line, rule: result.name };
    switch (result.outcome) {
      case "uncertain":
        uncertain.push({
          kind: "uncertain",
          ...place,
          judgment: findLastJudgment(asked.get(result.name), result.path, result.answers),
        });
        piecesEvaluated += 1;
        break;
      case "unavailable":
        unchecked.push({ kind: "unavailable", ...place, reason: result.reason.kind });
        break;
      case "incomplete":
        unchecked.push({ kind: "incomplete", ...place, reason: nameIncompleteGap(result.gap) });
        break;
      case "pass":
      case "finding":
      case "not_applicable":
        piecesEvaluated += 1;
        break;
      default:
        assertNever(result);
    }
  }
  return {
    nudges: [...findings, ...uncertain],
    unchecked,
    unreached: findUnreachedFiles(report),
    piecesSelected: report.results.length,
    piecesEvaluated,
    modelRequests: report.usage.model_requests,
  };
}

/** One line per reason the run stopped short, with how many parts it covers. */
export function countIncompleteReasons(parts: SdkReport["incomplete"]): readonly string[] {
  const counts = new Map<string, number>();
  for (const part of parts) counts.set(part.reason.kind, (counts.get(part.reason.kind) ?? 0) + 1);
  return [...counts].map(([reason, count]) => `${count} ${reason}`);
}

export function readRunOutcome(outcome: RunOutcomeInput, asked: AskedQuestions): ReviewRunOutcome {
  const partial = (report: ReportInput | null): ReviewReport | undefined =>
    report === null ? undefined : readReport(report, asked);
  switch (outcome.kind) {
    case "completed":
      return { kind: "completed", report: readReport(outcome.report, asked) };
    case "incomplete":
      return {
        kind: "incomplete",
        report: readReport(outcome.report, asked),
        gaps: countIncompleteReasons(outcome.report.incomplete),
      };
    case "invalid":
      return stopped(
        "run",
        "invalid",
        describeDiagnostics(outcome.diagnostics),
        partial(outcome.report),
      );
    case "unavailable":
      return stopped("run", "unavailable", describeDiagnostics(outcome.diagnostics));
    case "cancelled":
      return stopped("run", "cancelled", [], partial(outcome.report));
    case "failed":
      return stopped("run", "failed", describeFailure(outcome.failure), partial(outcome.report));
    default:
      return assertNever(outcome);
  }
}

export function readLoadOutcome(loaded: LoadOutcome): ReviewConfigurationLoad {
  switch (loaded.kind) {
    case "loaded":
      return { kind: "loaded", configuration: loaded.value };
    case "invalid":
    case "unavailable":
      return {
        kind: "stopped",
        outcome: stopped("load", loaded.kind, describeDiagnostics(loaded.diagnostics)),
      };
    case "failed":
      return {
        kind: "stopped",
        outcome: stopped("load", "failed", describeFailure(loaded.failure)),
      };
    default:
      return assertNever(loaded);
  }
}

export function readAdmission(admission: CheckOutcome): ReviewAdmission {
  switch (admission.kind) {
    case "valid":
      return { kind: "admitted" };
    case "invalid":
    case "unavailable":
    case "cancelled":
      return stopped("check", admission.kind, describeDiagnostics(admission.diagnostics));
    case "failed":
      return stopped("check", "failed", describeFailure(admission.failure));
    default:
      return assertNever(admission);
  }
}
