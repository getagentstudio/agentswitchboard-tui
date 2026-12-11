import type {
  FormAnswer,
  FormField,
  FormInfo,
  PermissionReply,
  PermissionRequest,
} from "#opencode-client";
import type {
  GatewayApprovalAnswerValue,
  GatewayApprovalsReply,
} from "#gateway/transport/gateway-client";

/** One request Central holds as waiting on a session, as the Gateway hands it to the screen. */
export type WaitingRequest = Extract<GatewayApprovalsReply, { readonly status: "ready" }>["items"][number];
export type WaitingApproval = Extract<WaitingRequest, { readonly kind: "providerApproval" }>;
export type WaitingQuestion = Extract<WaitingRequest, { readonly kind: "providerQuestion" }>;
type ApprovalOption = WaitingApproval["options"][number];
type QuestionField = WaitingQuestion["fields"][number];

/** The OpenCode prompt action our approvals use; it renders the request's message and resources. */
export const CENTRAL_APPROVAL_ACTION = "central_approval";

/**
 * Central's approval as OpenCode's permission prompt (`R51` case 1). `save` is set only when an
 * option may be offered as "Always" (`approvals/R20`, `R51` case 3): without it OpenCode offers
 * only "Allow once" and "Reject".
 */
export function toPermissionRequest(sessionId: string, approval: WaitingApproval): PermissionRequest {
  const resource = approval.subject ?? approval.title;
  const message = [approval.title, approval.description, approval.subject]
    .filter((line): line is string => typeof line === "string" && line.length > 0)
    .join("\n");
  return {
    id: approval.requestId,
    sessionID: sessionId,
    action: CENTRAL_APPROVAL_ACTION,
    resources: [resource],
    message,
    ...(alwaysOption(approval) ? { save: [resource] } : {}),
    metadata: { centralRequestId: approval.requestId, title: approval.title },
  };
}

/** The option an OpenCode reply chooses, or why the approval offers none for it. */
export type ChosenOption =
  | { readonly kind: "chosen"; readonly answer: GatewayApprovalAnswerValue }
  | { readonly kind: "notOffered"; readonly reason: string };

/**
 * The Central option behind OpenCode's reply. "Allow once" is an allow that lasts this request,
 * "Always" one Central marks as kept until changed, and "Reject" a decline (else an abort) that
 * lasts no longer than the session. An option whose lifetime the adapter could not verify is
 * never chosen by a fixed label.
 */
export function chooseOption(approval: WaitingApproval, reply: PermissionReply): ChosenOption {
  const option =
    reply === "once"
      ? approval.options.find((item) => item.effect === "allow" && item.lasts === "thisRequest")
      : reply === "always"
        ? alwaysOption(approval)
        : (approval.options.find((item) => item.effect === "decline" && shortLived(item)) ??
          approval.options.find((item) => item.effect === "abort" && shortLived(item)));
  if (!option) {
    return { kind: "notOffered", reason: `This approval offers no "${replyLabel(reply)}" choice` };
  }
  return { kind: "chosen", answer: { kind: "approval", optionId: option.id } };
}

function alwaysOption(approval: WaitingApproval): ApprovalOption | undefined {
  return approval.options.find((item) => item.effect === "allow" && item.allowAlways);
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
    title: question.prompt,
    fields: [first, ...rest],
    metadata: { centralRequestId: question.requestId },
  };
}

function toFormField(field: QuestionField): FormField {
  const common = {
    key: fieldKey(field.fieldId),
    title: field.label,
    required: field.required,
    ...(typeof field.description === "string" ? { description: field.description } : {}),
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
        options: field.options.map((option) => ({ value: String(option.optionId), label: option.label })),
      };
    case "multiChoice":
      return {
        ...common,
        type: "multiselect",
        custom: false,
        minItems: field.min,
        maxItems: field.max,
        options: field.options.map((option) => ({ value: String(option.optionId), label: option.label })),
      };
  }
}

/** Why an OpenCode form answer cannot be sent to Central. */
export class UnmappableFormAnswer extends Error {}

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
      return { kind: "number", value: String(value) };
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

function choiceId(field: Extract<QuestionField, { readonly options: unknown }>, value: string): number {
  const option = field.options.find((item) => String(item.optionId) === value);
  if (!option) throw new UnmappableFormAnswer(`${value} is not a choice of ${field.label}`);
  return option.optionId;
}
