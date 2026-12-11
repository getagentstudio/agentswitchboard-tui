import { describe, expect, test } from "bun:test";
import {
  chooseOption,
  declinedQuestion,
  toFormInfo,
  toPermissionRequest,
  toQuestionAnswer,
  UnmappableFormAnswer,
  type WaitingApproval,
  type WaitingQuestion,
} from "#app/approvals/central-approval-mapping";

function approval(alwaysLasts: WaitingApproval["options"][number]["lasts"], allowAlways: boolean): WaitingApproval {
  return {
    kind: "providerApproval",
    requestId: "req-1",
    title: "Run the tests",
    description: "cargo nextest run",
    subject: "crates/gateway",
    options: [
      { id: 1, label: "Allow once", effect: "allow", lasts: "thisRequest", allowAlways: false },
      { id: 2, label: "Always allow", effect: "allow", lasts: alwaysLasts, allowAlways },
      { id: 3, label: "Reject", effect: "decline", lasts: "thisRequest", allowAlways: false },
    ],
  };
}

const question: WaitingQuestion = {
  kind: "providerQuestion",
  requestId: "req-q",
  prompt: "How should the release go out?",
  fields: [
    { kind: "text", fieldId: 1, label: "Name", description: null, required: true },
    { kind: "number", fieldId: 2, label: "Build", description: null, required: false },
    { kind: "boolean", fieldId: 3, label: "Now", description: "publish now", required: false },
    {
      kind: "singleChoice",
      fieldId: 4,
      label: "Channel",
      description: null,
      required: true,
      options: [
        { optionId: 1, label: "Stable" },
        { optionId: 2, label: "Beta" },
      ],
    },
    {
      kind: "multiChoice",
      fieldId: 5,
      label: "Colours",
      description: null,
      required: false,
      min: 1,
      max: 2,
      options: [
        { optionId: 1, label: "Red" },
        { optionId: 2, label: "Blue" },
        { optionId: 3, label: "Green" },
      ],
    },
  ],
};

describe("Central approvals as OpenCode prompts (R51, approvals/R20)", () => {
  test("an option whose lasting effect is not verified offers only Allow once and Reject", () => {
    // Arrange
    const notVerified = approval("notVerified", false);

    // Act
    const request = toPermissionRequest("ses_1", notVerified);
    const always = chooseOption(notVerified, "always");

    // Assert: no `save`, so OpenCode renders only "Allow once" and "Reject"; "always" is refused.
    expect(request.save).toBeUndefined();
    expect(request).toMatchObject({ id: "req-1", sessionID: "ses_1", resources: ["crates/gateway"] });
    expect(always.kind).toBe("notOffered");
  });

  test("an allow kept until changed is the only one offered as Always", () => {
    // Arrange
    const kept = approval("keptUntilChanged", true);

    // Act
    const request = toPermissionRequest("ses_1", kept);

    // Assert
    expect(request.save).toEqual(["crates/gateway"]);
    expect(chooseOption(kept, "always")).toEqual({ kind: "chosen", answer: { kind: "approval", optionId: 2 } });
  });

  test("Allow once is the this-request allow and Reject the decline", () => {
    // Arrange: the not-verified allow is listed first, so a label-blind choice would take it.
    const reordered: WaitingApproval = {
      ...approval("notVerified", false),
      options: [
        { id: 2, label: "Allow", effect: "allow", lasts: "notVerified", allowAlways: false },
        { id: 1, label: "Allow once", effect: "allow", lasts: "thisRequest", allowAlways: false },
        { id: 4, label: "Stop", effect: "abort", lasts: "thisRequest", allowAlways: false },
        { id: 3, label: "Reject", effect: "decline", lasts: "thisRequest", allowAlways: false },
      ],
    };

    // Act / Assert
    expect(chooseOption(reordered, "once")).toEqual({ kind: "chosen", answer: { kind: "approval", optionId: 1 } });
    expect(chooseOption(reordered, "reject")).toEqual({ kind: "chosen", answer: { kind: "approval", optionId: 3 } });
  });

  test("every question field kind becomes a form field and its answer comes back typed", () => {
    // Act
    const form = toFormInfo("ses_1", question);
    const answer = toQuestionAnswer(question, {
      "field-1": "v2.0",
      "field-2": 42.5,
      "field-3": true,
      "field-4": "2",
      "field-5": ["1", "3"],
    });

    // Assert
    expect(form.title).toBe("How should the release go out?");
    expect(form.fields.map((field) => [field.key, field.type])).toEqual([
      ["field-1", "string"],
      ["field-2", "number"],
      ["field-3", "boolean"],
      ["field-4", "string"],
      ["field-5", "multiselect"],
    ]);
    expect(form.fields[3]).toMatchObject({ options: [{ value: "1", label: "Stable" }, { value: "2", label: "Beta" }] });
    expect(form.fields[4]).toMatchObject({ minItems: 1, maxItems: 2 });
    expect(answer).toEqual({
      kind: "question",
      answer: {
        kind: "answered",
        fields: [
          { fieldId: 1, value: { kind: "text", value: "v2.0" } },
          { fieldId: 2, value: { kind: "number", value: "42.5" } },
          { fieldId: 3, value: { kind: "boolean", value: true } },
          { fieldId: 4, value: { kind: "selectedOptions", selectedOptionIds: [2] } },
          { fieldId: 5, value: { kind: "selectedOptions", selectedOptionIds: [1, 3] } },
        ],
      },
    });
    expect(declinedQuestion).toEqual({ kind: "question", answer: { kind: "declined" } });
  });

  test("a choice the question does not offer is refused before it is sent", () => {
    expect(() => toQuestionAnswer(question, { "field-4": "9" })).toThrow(UnmappableFormAnswer);
  });
});
