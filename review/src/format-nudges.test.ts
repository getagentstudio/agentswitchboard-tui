import assert from "node:assert/strict";
import { describe, test } from "node:test";

import {
  displayText,
  formatCliFallback,
  formatNudge,
  formatReport,
  formatSummary,
} from "./format-nudges.ts";
import type { ReviewReport } from "./review-report.ts";

describe("formatNudge", () => {
  test("prints a judged finding with its place, rule, message and last judgment", () => {
    const line = formatNudge({
      kind: "finding",
      file: "crates/alpha/src/lib.rs",
      line: 12n,
      rule: "review.time.production_decides_on_system_clock",
      message: "Look here.",
      judgment: { question: "clock_source", probability: 0.912 },
    });

    assert.equal(
      line,
      "crates/alpha/src/lib.rs:12  review.time.production_decides_on_system_clock  Look here.  (p(clock_source)=0.91)",
    );
  });

  test("prints a mechanical finding without a probability", () => {
    const line = formatNudge({
      kind: "finding",
      file: "crates/alpha/src/lib.rs",
      line: 3n,
      rule: "review.example",
      message: "Look here.",
      judgment: undefined,
    });

    assert.equal(line, "crates/alpha/src/lib.rs:3  review.example  Look here.");
  });

  test("tells the reviewer to decide an uncertain result", () => {
    const line = formatNudge({
      kind: "uncertain",
      file: "crates/alpha/src/lib_test.rs",
      line: 40n,
      rule: "review.time.test_file_waits_on_real_time",
      judgment: { question: "waits_on_real_time", probability: 0.2 },
    });

    assert.equal(
      line,
      "crates/alpha/src/lib_test.rs:40  review.time.test_file_waits_on_real_time  uncertain: read the code and decide  (p(waits_on_real_time)=0.20)",
    );
  });

  test("escapes control characters in the displayed path and message", () => {
    const line = formatNudge({
      kind: "finding",
      file: "crates/alpha/src/odd\nname\u001b[2J.rs",
      line: 1n,
      rule: "review.example",
      message: "two\rlines",
      judgment: undefined,
    });

    assert.equal(line, "crates/alpha/src/odd\\nname\\u001b[2J.rs:1  review.example  two\\rlines");
  });
});

describe("displayText", () => {
  test("leaves ordinary text, including non-ASCII, unchanged", () => {
    assert.equal(displayText("crates/café/src/lib.rs"), "crates/café/src/lib.rs");
  });
});

const reportWithUnavailable: ReviewReport = {
  nudges: [],
  unchecked: [
    {
      kind: "unavailable",
      file: "crates/alpha/src/a.rs",
      line: 5n,
      rule: "review.b",
      reason: "credential_unavailable",
    },
    {
      kind: "unavailable",
      file: "crates/alpha/src/b.rs",
      line: 9n,
      rule: "review.a",
      reason: "credential_unavailable",
    },
  ],
  unreached: [],
  piecesSelected: 2,
  piecesEvaluated: 0,
  modelRequests: 0,
};

const emptyReport: ReviewReport = {
  nudges: [],
  unchecked: [],
  unreached: [],
  piecesSelected: 0,
  piecesEvaluated: 0,
  modelRequests: 0,
};

describe("formatReport", () => {
  test("lists every unavailable piece with its place, then the CLI fallback once", () => {
    const lines = formatReport(
      reportWithUnavailable,
      ["/repository/crates/alpha/src/a.rs", "/repository/crates/alpha/src/b.rs"],
      "not_completed",
    );

    assert.deepEqual(lines, [
      "crates/alpha/src/a.rs:5  review.b  unavailable (credential_unavailable)",
      "crates/alpha/src/b.rs:9  review.a  unavailable (credential_unavailable)",
      "2 pieces or files listed above were not evaluated. Read them yourself, or run the same checks with the sunstack CLI from the repository root:",
      "  sunstack lint --config review/sunstack.lint.json /repository/crates/alpha/src/a.rs /repository/crates/alpha/src/b.rs",
      "2 pieces selected, 0 evaluated, 2 unavailable, 0 incomplete, 0 findings, 0 uncertain, 0 model requests",
    ]);
  });

  test("lists a piece left unfinished and a file never reached, each with its reason", () => {
    const lines = formatReport(
      {
        ...emptyReport,
        unchecked: [
          {
            kind: "incomplete",
            file: "crates/alpha/src/a.rs",
            line: 1n,
            rule: "review.a",
            reason: "provider_failure",
          },
        ],
        unreached: [
          { file: "crates/alpha/src/b.rs", rule: "review.a", reason: "selection_failed" },
          { file: "crates/alpha/src/c.rs", rule: undefined, reason: "evaluation_failed" },
        ],
        piecesSelected: 1,
      },
      ["/repository/crates/alpha/src/a.rs"],
      "not_completed",
    );

    assert.deepEqual(lines, [
      "crates/alpha/src/a.rs:1  review.a  incomplete (provider_failure)",
      "crates/alpha/src/b.rs  review.a  not reached (selection_failed)",
      "crates/alpha/src/c.rs  not reached (evaluation_failed)",
      "3 pieces or files listed above were not evaluated. Read them yourself, or run the same checks with the sunstack CLI from the repository root:",
      "  sunstack lint --config review/sunstack.lint.json /repository/crates/alpha/src/a.rs",
      "1 pieces selected, 0 evaluated, 0 unavailable, 1 incomplete, 0 findings, 0 uncertain, 0 model requests, 2 files not reached",
    ]);
  });

  test("says there was nothing to check when a completed run selected no piece", () => {
    const lines = formatReport(emptyReport, ["/repository/crates/alpha/src/a.rs"], "completed");

    assert.deepEqual(lines, ["No rule pieces selected in 1 files: nothing to check."]);
  });

  test("ends an unfinished run's empty report in its summary, never 'nothing to check'", () => {
    const lines = formatReport(emptyReport, ["/repository/crates/alpha/src/a.rs"], "not_completed");

    assert.deepEqual(lines, [
      "0 pieces selected, 0 evaluated, 0 unavailable, 0 incomplete, 0 findings, 0 uncertain, 0 model requests",
    ]);
  });

  test("lists an unreached file even from a completed run with no pieces", () => {
    const lines = formatReport(
      {
        ...emptyReport,
        unreached: [{ file: "crates/alpha/src/a.rs", rule: undefined, reason: "coverage_none" }],
      },
      ["/repository/crates/alpha/src/a.rs"],
      "completed",
    );

    assert.equal(lines[0], "crates/alpha/src/a.rs  not reached (coverage_none)");
    assert.match(lines.at(-1) ?? "", /1 files not reached$/u);
  });

  test("escapes control characters in unchecked and unreached places", () => {
    const lines = formatReport(
      {
        ...emptyReport,
        unchecked: [
          {
            kind: "incomplete",
            file: "crates/odd\nname.rs",
            line: 2n,
            rule: "review.a",
            reason: "not_reported",
          },
        ],
        unreached: [{ file: "crates/odd\u001bname.rs", rule: "review.\tb", reason: "not_started" }],
        piecesSelected: 1,
      },
      [],
      "not_completed",
    );

    assert.equal(lines[0], "crates/odd\\nname.rs:2  review.a  incomplete (not_reported)");
    assert.equal(lines[1], "crates/odd\\u001bname.rs  review.\\tb  not reached (not_started)");
  });
});

describe("formatCliFallback", () => {
  test("is empty when every piece was evaluated", () => {
    assert.deepEqual(formatCliFallback(emptyReport, ["/repository/crates/alpha/src/lib.rs"]), []);
  });

  test("quotes paths so the command stays one copyable line", () => {
    const lines = formatCliFallback(reportWithUnavailable, [
      "/repository/crates/odd name/src/lib.rs",
      "/repository/crates/it's/src/lib.rs",
      "/repository/crates/new\nline/src/lib.rs",
      "/repository/crates/c1\u0085x/src/lib.rs",
    ]);

    assert.equal(
      lines[1],
      "  sunstack lint --config review/sunstack.lint.json '/repository/crates/odd name/src/lib.rs' '/repository/crates/it'\\''s/src/lib.rs' $'/repository/crates/new\\x0aline/src/lib.rs' $'/repository/crates/c1\\u0085x/src/lib.rs'",
    );
  });
});

describe("formatSummary", () => {
  test("counts selected, evaluated, unavailable, incomplete, findings and uncertain separately", () => {
    const summary = formatSummary({
      nudges: [
        { kind: "finding", file: "a.rs", line: 1n, rule: "r", message: "m", judgment: undefined },
        { kind: "uncertain", file: "b.rs", line: 2n, rule: "r", judgment: undefined },
        { kind: "uncertain", file: "c.rs", line: 3n, rule: "r", judgment: undefined },
      ],
      unchecked: [
        {
          kind: "unavailable",
          file: "d.rs",
          line: 4n,
          rule: "r",
          reason: "credential_unavailable",
        },
        { kind: "incomplete", file: "e.rs", line: 5n, rule: "r", reason: "request_limit_reached" },
      ],
      unreached: [],
      piecesSelected: 8,
      piecesEvaluated: 6,
      modelRequests: 2,
    });

    assert.equal(
      summary,
      "8 pieces selected, 6 evaluated, 1 unavailable, 1 incomplete, 1 findings, 2 uncertain, 2 model requests",
    );
  });
});
