import { portableTextMetrics, type TextMetrics } from "./text-width-metrics.ts";
import { portableSha256Hex } from "./portable-sha256-digest.ts";

export const DEFAULT_MAX_LINE_WIDTH = 4096;
export const APPROVAL_MAX_LINE_WIDTH = 512;

export const APPROVAL_WRAP_WIDTH = 72;
export const APPROVAL_CONFUSABLE_GLYPHS =
  /[\u25a0-\u25ff\u2190-\u21ff\u2794-\u27bf\u2b00-\u2bff\u2023\u2043\u23f4-\u23f7\u{1f780}-\u{1f8ff}\u276f-\u2771\u203a\u00bb\u22b3\u1405\u27f0-\u27ff\u2900-\u297f]|\uFE0F/gu;

interface TextOptions {
  readonly metrics?: TextMetrics;
  readonly maxLineWidth?: number;
  readonly singleLine?: boolean;
}

const graphemes = new Intl.Segmenter(undefined, { granularity: "grapheme" });
const invisible = /[\u200b-\u200d\ufeff\u2060\u00ad\u034f\u180e]/gu;
const controls = /[\x00-\x08\x0b-\x1f\x7f-\x9f\u202a-\u202e\u2066-\u2069\u200e\u200f\u061c]/gu;

// Scan control strings before removing individual controls. A missing terminator
// discards the rest of that line, and a nested escape cannot expose the payload.
const sequences =
  /(?:\x1b[\]PX^_]|[\x90\x98\x9d-\x9f])[^\n]*?(?:\x07|\x1b\\|\x9c|(?=\n|$))|(?:\x1b\[|\x9b)[0-?]*[ -/]*[@-~]?|\x1b[@-Z\\-_]/gu;

function truncateLine(line: string, width: number, metrics: TextMetrics): string {
  if (width <= 0) return "";
  if (metrics.measureWidth(line) <= width) return line;
  let result = "";
  let columns = 0;
  for (const { segment } of graphemes.segment(line)) {
    columns += metrics.measureWidth(segment);
    if (columns >= width) break;
    result += segment;
  }
  return result + "…";
}

function wrapLine(line: string, width: number, metrics: TextMetrics): string {
  if (metrics.measureWidth(line) <= width) return line;
  const lines: string[] = [];
  // Long ASCII payloads have one column per character and no grapheme joins.
  if (/^[\x20-\x7e]+$/.test(line)) {
    for (let start = 0; start < line.length; start += width) {
      lines.push(line.slice(start, start + width));
    }
    return lines.join("\n");
  }
  let start = 0;
  let columns = 0;
  for (const { segment, index } of graphemes.segment(line)) {
    const size = metrics.measureWidth(segment);
    if (columns > 0 && columns + size > width) {
      lines.push(line.slice(start, index));
      start = index;
      columns = 0;
    }
    columns += size;
  }
  lines.push(line.slice(start));
  return lines.join("\n");
}

export function sanitizeTerminalText(input: string, options: TextOptions = {}): string {
  const requested = Math.floor(options.maxLineWidth ?? DEFAULT_MAX_LINE_WIDTH);
  const width = requested > 0 ? Math.min(DEFAULT_MAX_LINE_WIDTH, requested) : DEFAULT_MAX_LINE_WIDTH;
  const text = input.replace(/\r\n/g, "\n").replace(sequences, "").replace(controls, "").replace(/\t/g, "  ");
  const metrics = options.metrics ?? portableTextMetrics;
  if (options.singleLine) return truncateLine(text.replace(/[\n\u2028\u2029]/gu, " "), width, metrics);
  return text
    .split("\n")
    .map((line) => wrapLine(line, width, metrics))
    .join("\n");
}

export function sanitizeCommandText(input: string, maxLineWidth = DEFAULT_MAX_LINE_WIDTH): string {
  const visible = input.replace(
    invisible,
    (char) => "[U+" + char.charCodeAt(0).toString(16).toUpperCase().padStart(4, "0") + "]",
  );
  return sanitizeTerminalText(visible, { maxLineWidth });
}

function escapeApprovalGlyphs(input: string): string {
  const escape = (glyph: string): string =>
    "[U+" + (glyph.codePointAt(0) ?? 0).toString(16).toUpperCase().padStart(4, "0") + "]";
  return input
    .replace(/[\u2028\u2029]/gu, "\n")
    .replace(invisible, escape)
    .replace(APPROVAL_CONFUSABLE_GLYPHS, escape);
}

export function sanitizeApprovalText(input: string, options: Pick<TextOptions, "maxLineWidth" | "metrics"> = {}): string {
  const requested = Math.floor(options.maxLineWidth ?? APPROVAL_WRAP_WIDTH);
  const maxLineWidth = requested > 0 ? Math.min(APPROVAL_MAX_LINE_WIDTH, requested) : APPROVAL_WRAP_WIDTH;
  return sanitizeTerminalText(escapeApprovalGlyphs(input), { ...options, maxLineWidth });
}

export function sanitizeApprovalSingleLine(input: string, options: Pick<TextOptions, "metrics"> = {}): string {
  return sanitizeTerminalText(escapeApprovalGlyphs(input), { ...options, singleLine: true, maxLineWidth: APPROVAL_MAX_LINE_WIDTH });
}

interface ApprovalFields {
  readonly requestId: string;
  readonly title: string;
  readonly subject?: string | null;
  readonly description?: string | null;
}

// Fixed order, with absent optionals represented by null. Hash the original
// Central fields before wrapping or visualizing invisible characters.
export function approvalFingerprint({ requestId, title, subject, description }: ApprovalFields, digestHex: (text: string) => string = portableSha256Hex): string {
  const canonical = JSON.stringify({ requestId, title, subject: subject ?? null, description: description ?? null });
  return "sha256:" + digestHex(canonical).slice(0, 12);
}
