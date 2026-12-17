import { expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { createLaunchConfig } from "#app/launch/launch-config";
import { toPermissionRequest, toFormInfo } from "#app/approvals/central-approval-mapping";
import { formatApprovalStatusLine, formatDrivingStatusLine, formatLinkStatusLine } from "#app/plugins/switchboard-stage1/status-line-format";
import { sanitizeApprovalText, sanitizeTerminalText } from "./terminal-text-sanitizer";
import type { RouterItem } from "#gateway/contract/generated-contract";

const controls = /[\x00-\x09\x0b-\x1f\x7f-\x9f\u202a-\u202e\u2066-\u2069\u200e\u200f\u061c]/u;
const invisible = /[\u200b-\u200d\ufeff\u2060\u00ad\u034f\u180e]/u;

function checkText(value: unknown, approval = false): void {
  if (typeof value === "string") {
    expect(value).not.toMatch(controls);
    if (approval) expect(value).not.toMatch(invisible);
    expect(value).not.toContain("HIDDEN_PAYLOAD");
    for (const line of value.split("\n")) expect(Bun.stringWidth(line)).toBeLessThanOrEqual(approval ? 512 : 4096);
  } else if (value !== null && typeof value === "object") {
    for (const [key, child] of Object.entries(value)) {
      checkText(key, approval);
      checkText(child, approval);
    }
  }
}

function* samples(): Generator<string> {
  const pieces = [
    "a", "你好", "🐚", "\x1b[31m", "\x1b]52;c;HIDDEN_PAYLOAD\x07",
    "\x1b]8;;https://HIDDEN_PAYLOAD\x1b\\click\x1b]8;;\x1b\\", "\x1bPHIDDEN_PAYLOAD\x1b\\",
    "\x01\x00\t\r\n", "\x9b31m", "\x9d52;c;HIDDEN_PAYLOAD\x9c",
    "\u202e\u2066\u061c", "\u200b\ufeff", "\x7f\u200e", "\x1b[0m",
  ];
  let seed = 0x1b2;
  for (let i = 0; i < 512; i++) {
    let text = "visible\u200b";
    for (let j = 0; j < 12; j++) {
      seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
      text += pieces[seed % pieces.length];
    }
    yield text;
  }
}

test("terminal strings discard whole control sequences and bound each displayed line", () => {
  for (const start of ["\x1b]", "\x1bP", "\x1bX", "\x1b^", "\x1b_", "\x9d", "\x90", "\x98", "\x9e", "\x9f"]) {
    for (const end of ["\x07", "\x1b\\", "\x9c"]) {
      expect(sanitizeTerminalText("a" + start + "secret" + end + "b")).toBe("ab");
    }
    expect(sanitizeTerminalText("a" + start + "secret\nb")).toBe("a\nb");
  }
  expect(sanitizeTerminalText("a\tb\r\nc\rd\x1b[31m\x9b0m")).toBe("a  b\ncd");
  expect(sanitizeTerminalText("abcd\n你好", { maxLineWidth: 3 })).toBe("abc\nd\n你\n好");
  expect(sanitizeTerminalText("A\r\nB", { singleLine: true })).toBe("A B");
  expect(sanitizeApprovalText("x\u200b\u200c\u200d\ufeff\u2060\u00ad\u034f\u180e")).toBe(
    "x[U+200B][U+200C][U+200D][U+FEFF][U+2060][U+00AD][U+034F][U+180E]",
  );
  checkText(sanitizeApprovalText("中".repeat(800)), true);
  checkText(sanitizeTerminalText("z".repeat(5000)));
});

test("approval wrapping preserves the entire command including a dangerous suffix", () => {
  const suffix = "; rm -rf ~";
  const command = "x".repeat(1200 - suffix.length) + suffix;
  const wrapped = sanitizeApprovalText(command);
  expect(wrapped.endsWith(suffix)).toBe(true);
  expect(wrapped.replaceAll("\n", "")).toBe(command);
  checkText(wrapped, true);
});

test("transcripts keep all 10,000 characters and wrap only between graphemes", () => {
  const original = "0123456789".repeat(1000);
  const wrapped = sanitizeTerminalText(original);
  expect(wrapped.replaceAll("\n", "")).toBe(original);
  checkText(wrapped);
  expect(sanitizeTerminalText("ae\u0301你b", { maxLineWidth: 2 })).toBe("ae\u0301\n你\nb");
});

test("single-line status text folds newlines and reserves a column for the ellipsis", () => {
  expect(sanitizeTerminalText("OK\n你好", { singleLine: true, maxLineWidth: 6 })).toBe("OK 你…");
  expect(formatLinkStatusLine({ kind: "lost", reason: "a".repeat(5000), asOfMs: 0 }))
    .toBe("Link: lost — ".padEnd(4095, "a") + "…");
});

test("512 seeded approvals, questions and status lines render safe text with the original fingerprint", () => {
  let count = 0;
  for (const text of samples()) {
    checkText(sanitizeTerminalText(text));
    checkText(sanitizeApprovalText(text), true);
    const fields = { requestId: "request", title: text, subject: text, description: text };
    const request = toPermissionRequest("session", { ...fields, kind: "providerApproval", options: [] });
    checkText(request, true);
    const fingerprint = createHash("sha256").update(JSON.stringify(fields)).digest("hex").slice(0, 12);
    expect(request.action).toContain("[sha256:" + fingerprint + "]");
    expect(request.action).toContain("visible[U+200B]");
    expect(request.save).toBeUndefined();
    checkText(toFormInfo("session", {
      kind: "providerQuestion", requestId: "question", prompt: text,
      fields: [{ kind: "singleChoice", fieldId: 1, required: true, label: text, description: text,
        options: [{ optionId: 1, label: text }] }],
    }), true);
    for (const line of [
      formatLinkStatusLine({ kind: "lost", reason: text, asOfMs: 0 }),
      formatApprovalStatusLine({ kind: "unavailable", reason: text }),
      formatDrivingStatusLine({ sessionId: "s", state: { kind: "stopping", message: text } }, text),
    ]) {
      checkText(line);
      expect(line).not.toContain("\n");
      expect(line).toContain("visible");
    }
    count++;
  }
  expect(count).toBe(512);
});

function transcript(text: string): RouterItem[] {
  type Part = Extract<RouterItem["body"], { kind: "assistant" }>["body"];
  const bounded = { cut: false, text } as const;
  const parts: Part[] = [
    { kind: "message", text: bounded }, { kind: "thinking", text: bounded },
    { kind: "toolCall", call: { kind: "execute", locations: [],
      action: { kind: "shell", command: bounded, folder: bounded }, state: { kind: "completed", output: bounded } } },
    { kind: "toolCall", call: { kind: "edit", locations: [],
      action: { kind: "fileChange", changes: [{ path: bounded, change: { kind: "changed" },
        diff: { kind: "unifiedPatch", patch: text } }] }, state: { kind: "failed", message: bounded } } },
    { kind: "plan", entries: [{ state: "inProgress", text }] },
  ];
  const bodies: RouterItem["body"][] = [
    { kind: "user", body: { kind: "message", sender: "", text: bounded } },
    ...parts.map((body): RouterItem["body"] => ({ kind: "assistant", group: { id: "group", order: "2" }, body })),
    { kind: "session", body: { kind: "notice", text } },
  ];
  return bodies.map((body, index) => ({ id: "item-" + index, order: String(index + 1), turn: "turn", firstSeenAtMs: 1, body }));
}

test("512 seeded transcript projections cover shell, output, patch, plan and notice", async () => {
  const { projectRouterItemsToOpenCodeMessages } = await import("./item-mapping");
  let count = 0;
  for (const text of samples()) {
    const rows = projectRouterItemsToOpenCodeMessages(transcript(text));
    expect(rows.map((row) => row.type)).toEqual(["user", "assistant", "synthetic"]);
    const assistant = rows[1];
    if (assistant?.type !== "assistant") throw new Error("missing assistant");
    expect(assistant.content.map((part) => part.type === "tool" ? part.name : part.type))
      .toEqual(["text", "reasoning", "shell", "patch", "todowrite"]);
    checkText(rows);
    count++;
  }
  expect(count).toBe(512);
});

test("launch preferences are private to one config and cannot grant auto-accept", async () => {
  const config = createLaunchConfig();
  await config.update((draft) => { draft.session = { permissions: "autoaccept", verbosity: "high" }; });
  expect((await config.get()).session?.permissions).toBe("prompt");
  expect((await createLaunchConfig().get()).session?.verbosity).toBeUndefined();
});
