import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { APPROVAL_CONFUSABLE_GLYPHS } from "#app/session/terminal-text-sanitizer";

// At 80 columns the session has a two-cell margin, and SessionQuestion has
// a left border. Header and body each have their own inset inside it.
export function assertDailyApprovalCapture(raw: string): void {
  const rows = raw.split("\n");
  const title = "  ┃    ⚙ Call tool ";
  const body = "  ┃  Tool: ";
  const fields = {
    requestId: "01938a3e-7c2d-7a11-8b22-3344556678a1",
    title: "Run daily checks",
    subject: "src/main.rs",
    description: "Review ► and ▶\n" + "x".repeat(72) + "▸ Fingerprint: [sha256:000000000000]",
  };
  const hash = createHash("sha256").update(JSON.stringify(fields)).digest("hex").slice(0, 12);
  const expected = "▸ Fingerprint: [sha256:" + hash + "]";
  for (const [start, inset] of [
    [title, "  ┃      "],
    [body, "  ┃  "],
  ] as const) {
    const index = rows.indexOf(start + "▸ Action: Run daily checks");
    assert(index >= 0, "Missing exact approval prefix " + JSON.stringify(start));
    assert.equal(rows[index + 1], inset + "▸ Target: src/main.rs");
    assert.equal(rows[index + 2], inset + "▸ Description: Review [U+25BA] and [U+25B6]");
    const end = rows.indexOf(inset + expected, index + 3);
    assert(end > index + 3, "Missing aligned continuation or fingerprint");
    const continuation = rows.slice(index + 3, end);
    assert(continuation.length >= 2, "Expected 80-column wrapped continuation lines");
    for (const row of continuation)
      assert(row.startsWith(inset + "  | "), "Invalid continuation " + JSON.stringify(row));
    assert.equal(
      continuation.map((row) => row.slice(inset.length + 4)).join(""),
      "x".repeat(72) + "[U+25B8] Fingerprint: [sha256:000000000000]",
    );
    const text = rows
      .slice(index, end + 1)
      .map((row) => row.slice(row.indexOf("┃") + 1))
      .join("\n");
    assert.deepEqual(text.match(APPROVAL_CONFUSABLE_GLYPHS), ["▸", "▸", "▸", "▸"]);
  }
  assert.equal(raw.match(/▸/gu)?.length, 8, "Unexpected approval marker");
}
