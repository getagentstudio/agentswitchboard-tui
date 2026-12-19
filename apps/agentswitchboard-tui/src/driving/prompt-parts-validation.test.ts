import { test, expect } from "bun:test";
import {
  formatPromptDisplayText,
  validatePromptParts,
  safeCommand,
  type Capabilities,
} from "#app/driving/prompt-parts-validation";
const cap: Capabilities = {
  agentName: "Claude",
  agentVersion: "fixture",
  agentProgram: "claude",
  remoteWorkingDirectory: "/workspace/demo",
  supportsCreate: false,
  supportsAttachments: true,
  supportsEffortInPrompt: false,
  supportsStructuredStaging: true,
  supportsSkills: true,
  supportsFileSearch: true,
  supportsSlashCommands: false,
  models: [],
  modes: [],
  skills: ["code-review"],
  commands: [],
  sizeBounds: {
    maxParts: 32,
    maxPromptBytes: 4194304,
    maxAttachmentBytes: 3000000,
    measured: false,
    allowedMediaTypes: ["image/png", "application/pdf"],
  },
};
test("R53 display follows the fixture and no source or viewer name path crosses", () => {
  const parsed = validatePromptParts(
    {
      text: "review",
      agents: [{ name: "switchboard" }],
      skills: [{ id: "code-review" }],
      files: [
        { uri: "file://localhost/workspace/demo/src/main.rs?start=2&end=6", source: { uri: "file:///viewer/private" } },
        { uri: "data:image/png;base64,YQ==", name: "/viewer/image.png", source: { uri: "file:///viewer/private" } },
      ],
    },
    cap,
  );
  expect(parsed.attachmentBytes).toBe(1);
  expect(parsed.parts[2]).toEqual({ kind: "fileRef", path: "src/main.rs", startLine: 2, endLine: 6 });
  expect(JSON.stringify(parsed)).not.toContain("viewer");
  expect(formatPromptDisplayText(parsed.parts)).toBe(
    "review\n[skill:code-review]\n[file:src/main.rs]\n[attachment:image.png]",
  );
});
test("file references cannot escape by URL normalization, prefix overlap or line coercion", () => {
  for (const path of [
    "host/workspace/demo/a",
    "/workspace/demo",
    "/workspace/demo2/a",
    "/workspace/demo/%2e%2e/demo/a",
    "/workspace/demo/../demo/a",
    "/workspace/demo/%00",
    "/workspace/demo/%",
    "/workspace/demo/x?start=0",
    "/workspace/demo/x?start=1.5",
    "/workspace/demo/x?start=2&end=1",
    "/workspace/demo/x?start=2&start=3",
  ]) {
    expect(() => validatePromptParts({ text: "x", files: [{ uri: "file://" + path }] }, cap)).toThrow();
  }
});
test("noncanonical base64, excess aggregate bytes and unavailable capabilities fail closed", () => {
  for (const data of ["", "YQ", "YR==", "Y Q=", "AAAA=", "AA?="])
    expect(() => validatePromptParts({ text: "x", files: [{ uri: "data:image/png;base64," + data }] }, cap)).toThrow();
  const file = { uri: "data:image/png;base64," + Buffer.alloc(1_500_001).toString("base64") };
  expect(() => validatePromptParts({ text: "x", files: [file, file] }, cap)).toThrow("byte limit");
  expect(() =>
    validatePromptParts({ text: "x", files: [file] }, { ...cap, supportsStructuredStaging: false }),
  ).toThrow();
  expect(() => validatePromptParts({ text: "x", agents: [{ name: "other" }] }, cap)).toThrow();
  expect(() => validatePromptParts({ text: "x", skills: [{ id: "missing" }] }, cap)).toThrow();
  for (const name of [
    "Shell",
    "terminal",
    "btw",
    "worktrees",
    "cd",
    "connect",
    "mcps",
    "pair",
    "web",
    "reload",
    "restart",
    "update",
    "plugin",
    "plugins",
    "compact",
    "export",
    "undo",
    "redo",
    "revert",
    "stats",
    "diff",
    "delete",
    "é",
    "bad name",
    "-bad",
    "a".repeat(65),
  ])
    expect(safeCommand(name)).toBe(false);
  expect(safeCommand("review-diff")).toBe(true);
});

test("canonical padding bits and aggregate raw byte count are independently enforced", (): void => {
  const sizeBounds = cap.sizeBounds;
  if (!sizeBounds) throw new Error("Expected attachment bounds");
  const check = (data: string): number => validatePromptParts({
    text: "x", files: [{ uri: "data:image/png;base64,YQ==" }, { uri: "data:image/png;base64," + data }],
  }, { ...cap, sizeBounds: { ...sizeBounds, maxAttachmentBytes: 3 } }).attachmentBytes;
  expect(check("YWI=")).toBe(3);
  expect(() => check("YWJ=")).toThrow("Invalid base64 attachment");
  expect(() => check("YWJj")).toThrow("Attachments exceed the raw byte limit");
});
