import { portableTextMetrics, type TextMetrics } from "#app/session/text-width-metrics";
import {
  APPROVAL_WRAP_WIDTH,
  sanitizeApprovalSingleLine,
  approvalFingerprint,
  sanitizeApprovalText,
} from "#app/session/terminal-text-sanitizer";
import type { FormAnswer, OpenCodeEvent, PermissionReply, PermissionRequest } from "#opencode-client";
import type { GatewayApprovalAnswerValue, GatewayApprovalsReply } from "#gateway/transport/gateway-client";

/** One request Central holds as waiting on a session, as the Gateway hands it to the screen. */
export type WaitingRequest = Extract<GatewayApprovalsReply, { readonly status: "ready" }>["items"][number];
export type WaitingApproval = Extract<WaitingRequest, { readonly kind: "providerApproval" }>;
export type WaitingQuestion = Extract<WaitingRequest, { readonly kind: "providerQuestion" }>;
type FormInfo = Extract<OpenCodeEvent, { type: "form.created" }>["data"]["form"];
type FormField = FormInfo["fields"][number];
type ApprovalOption = WaitingApproval["options"][number];
type QuestionField = WaitingQuestion["fields"][number];

/**
 * Central's approval as OpenCode's permission prompt (`R51` case 1).
 *
 * OpenCode's prompt draws an unknown action as "Call tool <action>" / "Tool: <action>" and never
 * reads `message` (`permission.tsx` passes only action, resources and metadata to
 * `permissionPresentation`), so the action itself carries what is asked: the title, the subject
 * and the description.
 *
 * `save` is never set. With it OpenCode would offer "Always allow" and explain it as "always
 * allow the following patterns for this project", which is not what any provider's kept option
 * grants (`approvals/R20`). Without it OpenCode offers only "Allow once" and "Reject" (`R51` case 3).
 */
export function toPermissionRequest(sessionId: string, approval: WaitingApproval, metrics: TextMetrics = portableTextMetrics): PermissionRequest {
  const title = sanitizeApprovalText(approval.title, { metrics });
  const target = sanitizeApprovalSingleLine(approval.subject ?? "", { metrics });
  const fingerprint = approvalFingerprint(approval);
  const field = (label: string, value: string): string => {
    const prefix = "▸ " + label + ": ";
    const wrapped = sanitizeApprovalText(value, { maxLineWidth: APPROVAL_WRAP_WIDTH - metrics.measureWidth(prefix), metrics });
    return prefix + wrapped.replaceAll("\n", "\n  | ");
  };
  const summary = [
    field("Action", presentedAction(title ? approval.title : "Approval")),
    ...(target ? [field("Target", approval.subject ?? "")] : []),
    ...(approval.description ? [field("Description", approval.description)] : []),
    "▸ Fingerprint: [" + fingerprint + "]",
  ].join("\n");
  return {
    id: approval.requestId,
    sessionID: sessionId,
    action: summary,
    resources: target ? [target] : [],
    message: summary,
    metadata: { centralRequestId: approval.requestId, title, fingerprint },
  };
}

/**
 * A summary that is a single lowercase word could be one of OpenCode's own tool names ("edit",
 * "shell", "bash"…) and be drawn as that tool; it is marked as an approval instead.
 */
function presentedAction(summary: string): string {
  return /^[a-z_]+$/.test(summary) ? `${summary} (approval)` : summary;
}

/** The option an OpenCode reply chooses, or why the approval offers none for it. */
export type ChosenOption =
  | { readonly kind: "chosen"; readonly answer: GatewayApprovalAnswerValue }
  | { readonly kind: "notOffered"; readonly reason: string };

/**
 * The Central option behind OpenCode's reply. "Allow once" is an allow that lasts this request
 * and "Reject" a decline (else an abort) that lasts no longer than the session. "Always" is never
 * offered on this screen (see `toPermissionRequest`), so a reply naming it is refused. An option
 * whose lifetime the adapter could not verify is never chosen by a fixed label.
 */
export function chooseOption(approval: WaitingApproval, reply: PermissionReply): ChosenOption {
  const option =
    reply === "once"
      ? approval.options.find((item) => item.effect === "allow" && item.lasts === "thisRequest")
      : reply === "always"
        ? undefined
        : (approval.options.find((item) => item.effect === "decline" && shortLived(item)) ??
          approval.options.find((item) => item.effect === "abort" && shortLived(item)));
  if (!option) {
    return { kind: "notOffered", reason: `This approval offers no "${replyLabel(reply)}" choice` };
  }
  return { kind: "chosen", answer: { kind: "approval", optionId: option.id } };
}

function shortLived(option: ApprovalOption): boolean {
  return option.lasts === "thisRequest" || option.lasts === "thisTurn" || option.lasts === "thisSession";
}

function replyLabel(reply: PermissionReply): string {
  switch (reply) {
    case "once":
      return "Allow once";
    case "always":
      return "Always";
    case "reject":
      return "Reject";
  }
}

const fieldKeyPrefix = "field-";

function fieldKey(fieldId: number): string {
  return `${fieldKeyPrefix}${fieldId}`;
}

/** Central's question as OpenCode's form, one form field per question field. */
export function toFormInfo(sessionId: string, question: WaitingQuestion): FormInfo {
  const [first, ...rest] = question.fields.map(toFormField);
  if (!first) throw new Error("Central's question has no fields");
  return {
    id: question.requestId,
    sessionID: sessionId,
    title: sanitizeApprovalSingleLine(question.prompt),
    fields: [first, ...rest],
    metadata: { centralRequestId: question.requestId },
  };
}

/**
 * A narrow OpenCode form shows `description ?? label` alone in place of the field's label
 * (`form.tsx`), so a description carries the label in front of it. A blank description is left
 * out, and the narrow form shows the label itself.
 */
function fieldDescription(field: QuestionField): { readonly description?: string } {
  const description = typeof field.description === "string" ? field.description.trim() : "";
  return description.length > 0 ? { description: sanitizeApprovalSingleLine(`${field.label} — ${description}`) } : {};
}

function toFormField(field: QuestionField): FormField {
  const common = {
    key: fieldKey(field.fieldId),
    title: sanitizeApprovalSingleLine(field.label),
    required: field.required,
    ...fieldDescription(field),
  };
  switch (field.kind) {
    case "text":
      return { ...common, type: "string" };
    case "number":
      return { ...common, type: "number" };
    case "boolean":
      return { ...common, type: "boolean" };
    case "singleChoice":
      return {
        ...common,
        type: "string",
        custom: false,
        options: field.options.map((option) => ({
          value: String(option.optionId),
          label: sanitizeApprovalSingleLine(option.label),
        })),
      };
    case "multiChoice":
      return {
        ...common,
        type: "multiselect",
        custom: false,
        minItems: field.min,
        maxItems: field.max,
        options: field.options.map((option) => ({
          value: String(option.optionId),
          label: sanitizeApprovalSingleLine(option.label),
        })),
      };
  }
}

/** Why an OpenCode form answer cannot be sent to Central. */
export class UnmappableFormAnswer extends Error {
  constructor(message: string) {
    super(sanitizeApprovalText(message));
  }
}

/** OpenCode's form answer as Central's question answer; a field left out is not answered. */
export function toQuestionAnswer(question: WaitingQuestion, answer: FormAnswer): GatewayApprovalAnswerValue {
  const fields = question.fields.flatMap((field) => {
    const value = answer[fieldKey(field.fieldId)];
    if (value === undefined) return [];
    return [{ fieldId: field.fieldId, value: fieldValue(field, value) }];
  });
  return { kind: "question", answer: { kind: "answered", fields } };
}

/** A question the person declined to answer. */
export const declinedQuestion: GatewayApprovalAnswerValue = {
  kind: "question",
  answer: { kind: "declined" },
};

type FieldValue = Extract<
  Extract<GatewayApprovalAnswerValue, { readonly kind: "question" }>["answer"],
  { readonly kind: "answered" }
>["fields"][number]["value"];

function fieldValue(field: QuestionField, value: FormAnswer[string]): FieldValue {
  switch (field.kind) {
    case "text":
      if (typeof value !== "string") throw new UnmappableFormAnswer(`${field.label} is not text`);
      return { kind: "text", value };
    case "number":
      if (typeof value !== "number" || !Number.isFinite(value)) {
        throw new UnmappableFormAnswer(`${field.label} is not a finite number`);
      }
      return { kind: "number", value: questionNumberSpelling(field.label, value) };
    case "boolean":
      if (typeof value !== "boolean") throw new UnmappableFormAnswer(`${field.label} is not yes or no`);
      return { kind: "boolean", value };
    case "singleChoice":
      if (typeof value !== "string") throw new UnmappableFormAnswer(`${field.label} is not one choice`);
      return { kind: "selectedOptions", selectedOptionIds: [choiceId(field, value)] };
    case "multiChoice":
      if (!Array.isArray(value)) throw new UnmappableFormAnswer(`${field.label} is not a list of choices`);
      return { kind: "selectedOptions", selectedOptionIds: value.map((item) => choiceId(field, item)) };
  }
}

/** The most characters Central's question number holds (`QuestionNumber`). */
const QUESTION_NUMBER_MAX_LENGTH = 40;

function questionNumberSpelling(label: string, value: number): string {
  const spelling = formatDecimalNumber(value);
  if (spelling.length > QUESTION_NUMBER_MAX_LENGTH) {
    throw new UnmappableFormAnswer(
      `${label} needs more than ${QUESTION_NUMBER_MAX_LENGTH} digits, which Central cannot hold`,
    );
  }
  return spelling;
}

/**
 * A finite number in the plain decimal spelling Central's `QuestionNumber` accepts: an optional
 * `-`, whole digits without a leading zero, and an optional `.digits`; never an exponent and
 * never `-0`. JavaScript spells very small and very large numbers with an exponent (`1e-7`,
 * `1e+21`), which is expanded here digit for digit.
 */
export function formatDecimalNumber(value: number): string {
  if (!Number.isFinite(value)) throw new UnmappableFormAnswer(`${value} is not a finite number`);
  if (value === 0) return "0";
  const text = String(value);
  const exponent = /^(-?)(\d)(?:\.(\d+))?e([+-]\d+)$/.exec(text);
  if (!exponent) return text;
  const sign = exponent[1] ?? "";
  const leading = exponent[2] ?? "";
  const digits = `${leading}${exponent[3] ?? ""}`;
  const point = leading.length + Number(exponent[4]);
  const plain =
    point <= 0
      ? `0.${"0".repeat(-point)}${digits}`
      : point >= digits.length
        ? `${digits}${"0".repeat(point - digits.length)}`
        : `${digits.slice(0, point)}.${digits.slice(point)}`;
  return `${sign}${plain}`;
}

function choiceId(field: Extract<QuestionField, { readonly options: unknown }>, value: string): number {
  const option = field.options.find((item) => String(item.optionId) === value);
  if (!option) throw new UnmappableFormAnswer(`${value} is not a choice of ${field.label}`);
  return option.optionId;
}
