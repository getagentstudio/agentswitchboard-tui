import { createHash } from "node:crypto";
import { describe, expect, test } from "bun:test";
import { permissionPresentation } from "../../../../vendors/opencode/packages/tui/src/util/permission.ts";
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

/** What OpenCode's permission prompt tells the person, from the exact fields it passes (`permission.tsx`). */
function presented(request: ReturnType<typeof toPermissionRequest>): string {
  const shown = permissionPresentation({
    action: request.action,
    resources: request.resources,
    metadata: request.metadata,
  });
  return [shown.title, ...shown.lines].join("\n");
}

describe("Central approvals as OpenCode prompts (R51, approvals/R20)", () => {
  test("the fingerprint stays together when it crosses a wrap boundary", () => {
    const request = toPermissionRequest("ses_1", {
      ...approval("notVerified", false),
      title: "Run " + "a".repeat(490),
      subject: null,
      description: null,
    });
    expect(request.action).toMatch(/\n▸ Fingerprint: \[sha256:[0-9a-f]{12}\]$/);
  });

  test("long fields reach the permission prompt intact and request IDs stay opaque", () => {
    const requestId = "request\u200b" + "r".repeat(520);
    const title = "Run " + "a".repeat(600);
    const subject = "/" + "b".repeat(600);
    const description = "x".repeat(1200) + "; rm -rf ~";
    const request = toPermissionRequest("ses_1", {
      ...approval("notVerified", false),
      requestId,
      title,
      subject,
      description,
    });
    const form = toFormInfo("ses_1", { ...question, requestId });

    expect(request.metadata?.centralRequestId).toBe(requestId);
    expect(form.metadata?.centralRequestId).toBe(requestId);
    for (const line of request.action.split("\n")) expect(Bun.stringWidth(line)).toBeLessThanOrEqual(72);
    expect(presented(request).replaceAll("\n  | ", "")).toContain(
      `▸ Action: ${title}\n▸ Target: ${subject}\n▸ Description: ${description}\n▸ Fingerprint: [sha256:`,
    );
  });

  test("the prompt OpenCode draws names the title, subject and description of what is asked (R51 case 1)", () => {
    // Arrange
    const request = toPermissionRequest("ses_1", approval("notVerified", false));

    // Act
    const shown = presented(request);

    // Assert
    expect(shown).toMatch(/\[sha256:[a-f0-9]{12}\]/);
    expect(shown).toContain("Run the tests");
    expect(shown).toContain("crates/gateway");
    expect(shown).toContain("cargo nextest run");
    expect(request).toMatchObject({ id: "req-1", sessionID: "ses_1", resources: ["crates/gateway"] });
  });

  test("a one-word title is never drawn as one of OpenCode's own tools", () => {
    // Arrange: a bare "edit" or "bash" action would be drawn as that tool, without the request.
    const bare = (title: string): WaitingApproval => ({
      ...approval("notVerified", false),
      title,
      description: null,
      subject: null,
    });

    // Act
    const shown = ["edit", "bash", "shell"].map((title) => presented(toPermissionRequest("ses_1", bare(title))));

    // Assert
    for (const [index, title] of ["edit", "bash", "shell"].entries()) {
      const action = toPermissionRequest("ses_1", bare(title)).action;
      expect(action).toMatch(
        new RegExp("^▸ Action: " + title + " \\(approval\\)\\n▸ Fingerprint: \\[sha256:[a-f0-9]{12}\\]$"),
      );
      expect(shown[index]).toBe(`Call tool ${action}\nTool: ${action}`);
    }
  });

  test("Always is never offered, so OpenCode's 'for this project' copy is never shown (R51 case 3)", () => {
    // Arrange: even an allow whose adapter states it is kept until changed.
    const kept = approval("keptUntilChanged", true);
    const notVerified = approval("notVerified", false);

    // Act
    const requests = [toPermissionRequest("ses_1", kept), toPermissionRequest("ses_1", notVerified)];

    // Assert: without `save`, OpenCode's options are only "Allow once" and "Reject"; a forged
    // "always" reply is refused.
    for (const request of requests) expect(request.save).toBeUndefined();
    expect(chooseOption(kept, "always").kind).toBe("notOffered");
    expect(chooseOption(notVerified, "always").kind).toBe("notOffered");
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
    expect(form.fields[3]).toMatchObject({
      options: [
        { value: "1", label: "Stable" },
        { value: "2", label: "Beta" },
      ],
    });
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

  test("a field's description carries its label, since a narrow form shows the description in the label's place", () => {
    // Arrange: at 80 columns OpenCode's form draws `field.description ?? formLabel(field)` alone
    // (`form.tsx`), so a description without its label hides which field is asked.
    const colours = question.fields[4];
    if (colours?.kind !== "multiChoice") throw new Error("the Colours field");
    const described = (description: string | null | undefined): WaitingQuestion => {
      const { description: _omitted, ...withoutDescription } = colours;
      return {
        ...question,
        fields: [description === undefined ? withoutDescription : { ...withoutDescription, description }],
      };
    };

    // Act
    const [shown] = toFormInfo("ses_1", described("  Pick one or two ")).fields;
    const blank = [undefined, null, "", "   "].map(
      (description) => toFormInfo("ses_1", described(description)).fields[0],
    );

    // Assert
    expect(shown).toMatchObject({ title: "Colours", description: "Colours — Pick one or two" });
    for (const field of blank) {
      expect(field?.title).toBe("Colours");
      expect(field !== undefined && "description" in field).toBe(false);
    }
  });

  test("a number answer keeps a plain decimal spelling Central accepts, across JavaScript's exponent thresholds", () => {
    // Arrange: Central's `QuestionNumber` grammar (approval_values.rs): optional '-', whole digits
    // with no leading zero, optional '.digits', never '-0', at most 40 characters.
    const centralAccepts = (spelling: string): boolean =>
      spelling !== "-0" && spelling.length <= 40 && /^-?(0|[1-9]\d*)(\.\d+)?$/.test(spelling);
    const spelled = (value: number): string => {
      const answer = toQuestionAnswer(question, { "field-2": value });
      if (answer.kind !== "question" || answer.answer.kind !== "answered") throw new Error("not answered");
      const field = answer.answer.fields[0];
      if (field?.value.kind !== "number") throw new Error("not a number field");
      return field.value.value;
    };
    const pins: readonly (readonly [number, string])[] = [
      [42.5, "42.5"],
      [-0, "0"],
      [0.000001, "0.000001"],
      [0.0000001, "0.0000001"],
      [-0.0000001, "-0.0000001"],
      [1.5e-10, "0.00000000015"],
      [1e20, "100000000000000000000"],
      [1e21, "1000000000000000000000"],
      [-1.2345e22, "-12345000000000000000000"],
      [123456789.125, "123456789.125"],
    ];

    // Act
    const results = pins.map(([value]) => spelled(value));

    // Assert
    expect(results).toEqual(pins.map(([, spelling]) => spelling));
    for (const spelling of results) expect(centralAccepts(spelling)).toBe(true);
  });

  test("a number whose plain spelling exceeds Central's 40 characters is refused before it is sent", () => {
    expect(() => toQuestionAnswer(question, { "field-2": 1e40 })).toThrow(UnmappableFormAnswer);
    expect(() => toQuestionAnswer(question, { "field-2": 1e-39 })).toThrow(UnmappableFormAnswer);
  });

  test("a choice the question does not offer is refused before it is sent", () => {
    expect(() => toQuestionAnswer(question, { "field-4": "9" })).toThrow(UnmappableFormAnswer);
  });
});

test("250 seeded hostile approvals keep exactly four trusted markers at five visual widths", () => {
  const glyphs = ["▸", "►", "▶", "▶️", "‣", "▹", "⏵", "⯈", "➤", "←", "»", "ᐅ", "›", "⁃", "⊳", "❰", "⟰", "⤀", "🞀", "🠀"];
  const pieces = [
    ...glyphs,
    "\n",
    "\r\n",
    "\u2028",
    "\u2029",
    "Target: ",
    "Description: ",
    "[sha256:000000000000]",
    "\x1b[31m",
    "\x1b]52;c;HIDDEN\x07",
    "\x1b]8;;HIDDEN\x1b\\",
    "\u202e",
    "中🙂",
    " ".repeat(98),
  ];
  const forbidden =
    /[\u25a0-\u25ff\u2190-\u21ff\u2794-\u27bf\u2b00-\u2bff\u2023\u2043\u23f4-\u23f7\u{1f780}-\u{1f8ff}\u276f-\u2771\u203a\u00bb\u22b3\u1405\u27f0-\u27ff\u2900-\u297f]|\uFE0F/u;
  let seed = 0x53a11;
  const draw = (): number => (seed = (Math.imul(1664525, seed) + 1013904223) >>> 0);
  let checked = 0;
  for (let i = 0; i < 250; i++) {
    const value =
      " ".repeat(draw() % 121) +
      glyphs[i % glyphs.length] +
      " Target: " +
      Array.from({ length: 16 }, () => pieces[draw() % pieces.length]).join("");
    const fields = { requestId: "req-" + i, title: value, subject: "file\n" + value, description: "test\r\n" + value };
    const request = toPermissionRequest("ses_1", { ...approval("notVerified", false), ...fields });
    const digest = createHash("sha256").update(JSON.stringify(fields)).digest("hex").slice(0, 12);
    const lines = request.action.split("\n");
    expect(lines.at(-1)).toBe("▸ Fingerprint: [sha256:" + digest + "]");
    expect(lines.filter((line) => line.startsWith("▸")).map((line) => line.split(":")[0])).toEqual([
      "▸ Action",
      "▸ Target",
      "▸ Description",
      "▸ Fingerprint",
    ]);
    expect(request.action).not.toContain("HIDDEN");
    expect(request.resources.join("")).not.toMatch(/[\n\r\u2028\u2029]/u);
    for (const line of lines) {
      expect(Bun.stringWidth(line)).toBeLessThanOrEqual(72);
      expect(line).toMatch(/^(?:▸ (?:Action|Target|Description|Fingerprint): |  \| )/);
      const untrusted = line.replace(/^▸ [A-Za-z]+: |^  \| /, "");
      expect(untrusted).not.toMatch(forbidden);
    }
    for (const width of [40, 60, 80, 100, 120]) {
      for (const line of lines) {
        let column = 0;
        for (const glyph of line.replace(/^▸/, "x")) {
          const size = Bun.stringWidth(glyph);
          if (column + size > width) column = 0;
          if (!column) expect(glyph).not.toMatch(forbidden);
          column += size;
        }
      }
      checked++;
    }
  }
  expect(checked).toBe(1250);
});

test("question and option labels cannot introduce another display row", () => {
  const text = "A\r\n▸\u2028B";
  const form = toFormInfo("s", {
    ...question,
    prompt: text,
    fields: [
      {
        kind: "singleChoice",
        fieldId: 1,
        label: text,
        description: text,
        required: true,
        options: [{ optionId: 1, label: text }],
      },
    ],
  });
  expect(form.title).toBe("A [U+25B8] B");
  expect(form.fields[0]).toMatchObject({
    title: form.title,
    description: form.title + " — " + form.title,
    options: [{ value: "1", label: form.title }],
  });
});
