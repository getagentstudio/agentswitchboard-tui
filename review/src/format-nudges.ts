import type {
  LastJudgment,
  ReviewNudge,
  ReviewReport,
  UncheckedPiece,
  UnreachedFile,
} from "./review-report.ts";

/** Whether the run that produced a report finished; a report from an unfinished run is partial. */
export type ReportCompleteness = "completed" | "not_completed";

const namedEscapes: Readonly<Record<string, string>> = { "\n": "\\n", "\r": "\\r", "\t": "\\t" };

/** C0 controls, DEL and C1 controls: characters that can break a line or drive a terminal. */
function isControlCharacter(character: string): boolean {
  const codePoint = character.codePointAt(0) ?? 0;
  return codePoint < 0x20 || (codePoint >= 0x7f && codePoint <= 0x9f);
}

function escapeControlCharacters(text: string, escape: (character: string) => string): string {
  return Array.from(text, (character) =>
    isControlCharacter(character) ? escape(character) : character,
  ).join("");
}

/**
 * Escapes control characters so a file name or message can't break a line of output or drive
 * the terminal. Only the display changes; the paths given to git and the SDK stay exact.
 */
export function displayText(text: string): string {
  return escapeControlCharacters(
    text,
    (character) =>
      namedEscapes[character] ??
      `\\u${(character.codePointAt(0) ?? 0).toString(16).padStart(4, "0")}`,
  );
}

function formatPlace(file: string, line: bigint, rule: string): string {
  return `${displayText(file)}:${line}  ${displayText(rule)}`;
}

function formatJudgment(judgment: LastJudgment | undefined): string {
  if (judgment === undefined) return "";
  return `  (p(${displayText(judgment.question)})=${judgment.probability.toFixed(2)})`;
}

export function formatNudge(nudge: ReviewNudge): string {
  const place = formatPlace(nudge.file, nudge.line, nudge.rule);
  switch (nudge.kind) {
    case "finding":
      return `${place}  ${displayText(nudge.message)}${formatJudgment(nudge.judgment)}`;
    case "uncertain":
      return `${place}  uncertain: read the code and decide${formatJudgment(nudge.judgment)}`;
    default:
      return assertNever(nudge);
  }
}

function assertNever(value: never): never {
  throw new Error(`Unhandled nudge: ${JSON.stringify(value)}`);
}

/** `path:line  rule  unavailable (<reason>)` or `path:line  rule  incomplete (<reason>)`. */
export function formatUncheckedPiece(piece: UncheckedPiece): string {
  return `${formatPlace(piece.file, piece.line, piece.rule)}  ${piece.kind} (${piece.reason})`;
}

/** `path  rule  not reached (<reason>)`, without the rule when the gap names none. */
export function formatUnreachedFile(unreached: UnreachedFile): string {
  const rule = unreached.rule === undefined ? "" : `  ${displayText(unreached.rule)}`;
  return `${displayText(unreached.file)}${rule}  not reached (${unreached.reason})`;
}

/** Selected pieces equal evaluated plus unavailable plus incomplete. */
export function formatSummary(report: ReviewReport): string {
  const findings = report.nudges.filter((nudge) => nudge.kind === "finding").length;
  const uncertain = report.nudges.length - findings;
  const unavailable = report.unchecked.filter((piece) => piece.kind === "unavailable").length;
  const incomplete = report.unchecked.length - unavailable;
  const counts = [
    `${report.piecesSelected} pieces selected`,
    `${report.piecesEvaluated} evaluated`,
    `${unavailable} unavailable`,
    `${incomplete} incomplete`,
    `${findings} findings`,
    `${uncertain} uncertain`,
    `${report.modelRequests} model requests`,
  ];
  if (report.unreached.length > 0) counts.push(`${report.unreached.length} files not reached`);
  return counts.join(", ");
}

/**
 * Every line a report prints: nudges, the pieces and files not evaluated, the CLI fallback
 * once, the summary. Only a completed run with nothing selected says there was nothing to
 * check; a report from an unfinished run always ends in its summary.
 */
export function formatReport(
  report: ReviewReport,
  absolutePaths: readonly string[],
  completeness: ReportCompleteness,
): readonly string[] {
  if (
    completeness === "completed" &&
    report.piecesSelected === 0 &&
    report.unreached.length === 0
  ) {
    return [`No rule pieces selected in ${absolutePaths.length} files: nothing to check.`];
  }
  return [
    ...report.nudges.map(formatNudge),
    ...report.unchecked.map(formatUncheckedPiece),
    ...report.unreached.map(formatUnreachedFile),
    ...formatCliFallback(report, absolutePaths),
    formatSummary(report),
  ];
}

/**
 * Quotes one argument for a POSIX shell. An argument holding a control character uses ANSI-C
 * quoting (`$'...'`), so the command stays on one line and still pastes exactly.
 */
function shellQuote(argument: string): string {
  if (/^[\w./@:+-]+$/u.test(argument)) return argument;
  if (!Array.from(argument).some(isControlCharacter)) {
    return `'${argument.replaceAll("'", "'\\''")}'`;
  }
  const escaped = escapeControlCharacters(
    argument.replaceAll("\\", "\\\\").replaceAll("'", "\\'"),
    (character) => {
      const codePoint = character.codePointAt(0) ?? 0;
      // `\x` names a byte; a C1 control is two UTF-8 bytes, so it is named by code point.
      return codePoint < 0x80
        ? `\\x${codePoint.toString(16).padStart(2, "0")}`
        : `\\u${codePoint.toString(16).padStart(4, "0")}`;
    },
  );
  return `$'${escaped}'`;
}

/**
 * Names the `sunstack` CLI command that evaluates the same files, when some pieces or files
 * were not evaluated. The script never runs that command itself.
 */
export function formatCliFallback(
  report: Pick<ReviewReport, "unchecked" | "unreached">,
  absolutePaths: readonly string[],
): readonly string[] {
  const notEvaluated = report.unchecked.length + report.unreached.length;
  if (notEvaluated === 0) return [];
  const command = [
    "sunstack",
    "lint",
    "--config",
    "review/sunstack.lint.json",
    ...absolutePaths.map(shellQuote),
  ].join(" ");
  return [
    `${notEvaluated} pieces or files listed above were not evaluated. Read them yourself, or run the same checks with the sunstack CLI from the repository root:`,
    `  ${command}`,
  ];
}
