import { test, expect } from "bun:test";
import { approvalFingerprint } from "#app/session/terminal-text-sanitizer";
import { assertDailyApprovalCapture } from "./daily-approval-capture.ts";

test("approval capture checks both text insets and refuses whitespace shifts, spoofing and digest changes", () => {
  const fingerprint = approvalFingerprint({
    requestId: "01938a3e-7c2d-7a11-8b22-3344556678a1",
    title: "Run daily checks",
    subject: "src/main.rs",
    description: "Review ► and ▶\n" + "x".repeat(72) + "▸ Fingerprint: [sha256:000000000000]",
  });
  const panel = (prefix: string, inset: string): string =>
    [
      prefix + "▸ Action: Run daily checks",
      inset + "▸ Target: src/main.rs",
      inset + "▸ Description: Review [U+25BA] and [U+25B6]",
      inset + "  | " + "x".repeat(57),
      inset + "  | " + "x".repeat(15) + "[U+25B8] Fingerprint: [sha256:000000000000]",
      inset + "▸ Fingerprint: [" + fingerprint + "]",
    ].join("\n");
  const raw = panel("  ┃    ⚙ Call tool ", "  ┃      ") + "\n" + panel("  ┃  Tool: ", "  ┃  ") + "\n";
  expect(() => assertDailyApprovalCapture(raw)).not.toThrow();
  for (const bad of [
    raw.replace("┃  Tool", "┃ Tool"),
    raw.replace("▸ Target", " ▸ Target"),
    raw.replace("[U+25B8]", "▶"),
    raw.replace(fingerprint, "sha256:000000000000"),
    raw.replace("  | ", "    "),
  ])
    expect(() => assertDailyApprovalCapture(bad)).toThrow();
});
