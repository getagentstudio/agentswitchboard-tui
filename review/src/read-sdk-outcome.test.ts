// Keyless: the SDK outcomes here are built in the test, or come from real SDK calls that stop
// at load or admission, before anything could be dispatched.
import assert from "node:assert/strict";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { describe, test } from "node:test";

import type { Diagnostic, RulePieceEnding, RulePieceResult, SdkFailure } from "@sunstack/sdk";

import {
  countIncompleteReasons,
  readAdmission,
  readLoadOutcome,
  readReport,
  readRunOutcome,
} from "./read-sdk-outcome.ts";
import type { ReportInput, RunOutcomeInput } from "./read-sdk-outcome.ts";
import type { ReviewReport } from "./review-report.ts";
import { loadReviewConfiguration, runLoadedReviewChecks } from "./run-review-checks.ts";

const rule = "review.example";

/** The questions each step of `review.example` asks. */
const asked = new Map([
  [
    rule,
    new Map([
      ["first_question", "first_question"],
      ["last_question", "last_question"],
    ]),
  ],
]);

function piece(file: string, line: bigint, ending: RulePieceEnding): RulePieceResult {
  return {
    text_sha256: null,
    id: line,
    request_ids: [],
    name: rule,
    marker: "R999",
    file,
    first_line: line,
    last_line: line,
    step: null,
    path: [],
    ...ending,
  };
}

const emptyInput: ReportInput = {
  findings: [],
  results: [],
  incomplete: [],
  usage: { model_requests: 0 },
};

const diagnostic: Diagnostic = {
  code: "unknown_field",
  origin: null,
  path: "review/rules/review.rules.json",
  line: 3,
  column: 5,
  json_path: ["entries", "R999"],
  message: "unknown field `asks`",
};

const failure: SdkFailure = {
  phase: "after_dispatch",
  effects: "unknown",
  reason: "native_reply_invalid",
  message: "the reply could not be decoded",
};

/** One piece with each ending, and a judged and a mechanical finding. */
const mixedInput: ReportInput = {
  findings: [
    {
      file: "crates/a.rs",
      line: 10n,
      rule,
      message: "Look here.",
      judgment: {
        answers: { last_question: { type: "noul", yes_probability: 0.9 } },
        value: null,
        path_taken: ["first_question", "last_question"],
      },
    },
    { file: "crates/b.rs", line: 20n, rule, message: "Mechanical.", judgment: null },
  ],
  results: [
    piece("crates/a.rs", 10n, { outcome: "finding" }),
    piece("crates/b.rs", 20n, { outcome: "finding" }),
    {
      ...piece("crates/c.rs", 30n, { outcome: "uncertain" }),
      path: ["first_question", "last_question"],
      answers: { first_question: { type: "noul", yes_probability: 0.55 } },
    },
    piece("crates/d.rs", 40n, { outcome: "uncertain" }),
    piece("crates/e.rs", 50n, { outcome: "pass" }),
    piece("crates/f.rs", 60n, { outcome: "not_applicable" }),
    piece("crates/g.rs", 70n, {
      outcome: "unavailable",
      reason: { kind: "credential_unavailable" },
    }),
    piece("crates/h.rs", 80n, {
      outcome: "incomplete",
      gap: { provider_failure: { failure_class: "rate_limit", http_status: 429 } },
    }),
    piece("crates/i.rs", 90n, { outcome: "incomplete", gap: "evidence_too_large" }),
    piece("crates/j.rs", 100n, {
      outcome: "incomplete",
      gap: { choice_options_exceeded: { options: 9n, limit: 8n } },
    }),
    piece("crates/k.rs", 110n, { outcome: "incomplete", gap: null }),
  ],
  incomplete: [
    {
      rule,
      file: "crates/g.rs",
      reason: { kind: "unavailable", reason: { kind: "credential_unavailable" } },
    },
    {
      rule,
      file: "crates/h.rs",
      reason: { kind: "provider_failure", failure_class: "rate_limit" },
    },
    { rule, file: "crates/z.rs", reason: { kind: "selection_failed" } },
    { rule, file: "crates/z.rs", reason: { kind: "selection_failed" } },
    { rule: null, file: "crates/y.rs", reason: { kind: "evaluation_failed" } },
    { rule: null, file: null, reason: { kind: "coverage_partial" } },
  ],
  usage: { model_requests: 4 },
};

describe("readReport", () => {
  const report = readReport(mixedInput, asked);

  test("keeps each finding's place and message, with the last judged answer when judged", () => {
    assert.deepEqual(report.nudges.slice(0, 2), [
      {
        kind: "finding",
        file: "crates/a.rs",
        line: 10n,
        rule,
        message: "Look here.",
        judgment: { question: "last_question", probability: 0.9 },
      },
      {
        kind: "finding",
        file: "crates/b.rs",
        line: 20n,
        rule,
        message: "Mechanical.",
        judgment: undefined,
      },
    ]);
  });

  test("reads an uncertain piece's place and the last question it judged", () => {
    assert.deepEqual(report.nudges.slice(2), [
      {
        kind: "uncertain",
        file: "crates/c.rs",
        line: 30n,
        rule,
        judgment: { question: "first_question", probability: 0.55 },
      },
      { kind: "uncertain", file: "crates/d.rs", line: 40n, rule, judgment: undefined },
    ]);
  });

  test("lists every unavailable and unfinished piece with its place and named reason", () => {
    assert.deepEqual(report.unchecked, [
      {
        kind: "unavailable",
        file: "crates/g.rs",
        line: 70n,
        rule,
        reason: "credential_unavailable",
      },
      { kind: "incomplete", file: "crates/h.rs", line: 80n, rule, reason: "provider_failure" },
      { kind: "incomplete", file: "crates/i.rs", line: 90n, rule, reason: "evidence_too_large" },
      {
        kind: "incomplete",
        file: "crates/j.rs",
        line: 100n,
        rule,
        reason: "choice_options_exceeded",
      },
      { kind: "incomplete", file: "crates/k.rs", line: 110n, rule, reason: "not_reported" },
    ]);
  });

  test("lists each file a gap names with no piece result, once, and no file twice", () => {
    assert.deepEqual(report.unreached, [
      { file: "crates/z.rs", rule, reason: "selection_failed" },
      { file: "crates/y.rs", rule: undefined, reason: "evaluation_failed" },
    ]);
  });

  test("counts so that selected equals evaluated plus unchecked", () => {
    assert.equal(report.piecesSelected, 11);
    assert.equal(report.piecesEvaluated, 6);
    assert.equal(report.piecesSelected, report.piecesEvaluated + report.unchecked.length);
    assert.equal(report.modelRequests, 4);
  });
});

describe("readReport unreached files", () => {
  test("lists a gap for one rule even when another rule has a result in the same file", () => {
    const report = readReport(
      {
        ...emptyInput,
        results: [{ ...piece("crates/host.rs", 1n, { outcome: "pass" }), name: "review.other" }],
        incomplete: [{ rule, file: "crates/host.rs", reason: { kind: "selection_failed" } }],
      },
      asked,
    );

    assert.deepEqual(report.unreached, [
      { file: "crates/host.rs", rule, reason: "selection_failed" },
    ]);
  });

  test("takes the file from a selection gap that carries it only in its reason", () => {
    const report = readReport(
      {
        ...emptyInput,
        incomplete: [
          {
            rule,
            file: null,
            reason: {
              kind: "selection_unavailable",
              evidence_kind: "prod_call",
              file: "crates/host.rs",
              selection_kind: "prod_call",
            },
          },
        ],
      },
      asked,
    );

    assert.deepEqual(report.unreached, [
      { file: "crates/host.rs", rule, reason: "selection_unavailable" },
    ]);
  });
});

describe("countIncompleteReasons", () => {
  test("gives one count per reason, in the order first seen", () => {
    assert.deepEqual(countIncompleteReasons(mixedInput.incomplete), [
      "1 unavailable",
      "1 provider_failure",
      "2 selection_failed",
      "1 evaluation_failed",
      "1 coverage_partial",
    ]);
  });
});

describe("readRunOutcome", () => {
  const emptyReport: ReviewReport = readReport(emptyInput, asked);

  test("a completed run keeps its report", () => {
    assert.deepEqual(readRunOutcome({ kind: "completed", report: emptyInput }, asked), {
      kind: "completed",
      report: emptyReport,
    });
  });

  test("an incomplete run keeps its report and counts its gaps", () => {
    const outcome = readRunOutcome({ kind: "incomplete", report: mixedInput }, asked);

    assert.equal(outcome.kind, "incomplete");
    if (outcome.kind !== "incomplete") return;
    assert.equal(outcome.report.unchecked.length, 5);
    assert.deepEqual(outcome.gaps, countIncompleteReasons(mixedInput.incomplete));
  });

  const stoppedCases: readonly {
    readonly name: string;
    readonly input: RunOutcomeInput;
    readonly ending: string;
    readonly problems: readonly string[];
    readonly partial: ReviewReport | undefined;
  }[] = [
    {
      name: "invalid with no report",
      input: { kind: "invalid", diagnostics: [diagnostic], report: null },
      ending: "invalid",
      problems: [
        "unknown_field (entries.R999) at review/rules/review.rules.json: unknown field `asks`",
      ],
      partial: undefined,
    },
    {
      name: "invalid with a partial report",
      input: { kind: "invalid", diagnostics: [], report: emptyInput },
      ending: "invalid",
      problems: [],
      partial: emptyReport,
    },
    {
      name: "unavailable",
      input: { kind: "unavailable", diagnostics: [{ ...diagnostic, path: null, json_path: [] }] },
      ending: "unavailable",
      problems: ["unknown_field: unknown field `asks`"],
      partial: undefined,
    },
    {
      name: "cancelled with no report",
      input: { kind: "cancelled", report: null },
      ending: "cancelled",
      problems: [],
      partial: undefined,
    },
    {
      name: "cancelled with a partial report",
      input: { kind: "cancelled", report: emptyInput },
      ending: "cancelled",
      problems: [],
      partial: emptyReport,
    },
    {
      name: "failed with no report",
      input: { kind: "failed", failure, report: null },
      ending: "failed",
      problems: ["after_dispatch: native_reply_invalid: the reply could not be decoded"],
      partial: undefined,
    },
    {
      name: "failed with a partial report",
      input: { kind: "failed", failure, report: mixedInput },
      ending: "failed",
      problems: ["after_dispatch: native_reply_invalid: the reply could not be decoded"],
      partial: readReport(mixedInput, asked),
    },
  ];
  for (const stoppedCase of stoppedCases) {
    test(`a run that ended ${stoppedCase.name} stops at run`, () => {
      assert.deepEqual(readRunOutcome(stoppedCase.input, asked), {
        kind: "stopped",
        stage: "run",
        ending: stoppedCase.ending,
        problems: stoppedCase.problems,
        partial: stoppedCase.partial,
      });
    });
  }
});

describe("readLoadOutcome and readAdmission", () => {
  for (const kind of ["invalid", "unavailable"] as const) {
    test(`a load that ended ${kind} stops at load with its diagnostics`, () => {
      assert.deepEqual(readLoadOutcome({ kind, diagnostics: [diagnostic] }), {
        kind: "stopped",
        outcome: {
          kind: "stopped",
          stage: "load",
          ending: kind,
          problems: [
            "unknown_field (entries.R999) at review/rules/review.rules.json: unknown field `asks`",
          ],
          partial: undefined,
        },
      });
    });
  }

  test("a failed load stops at load with its failure", () => {
    const load = readLoadOutcome({ kind: "failed", failure });

    assert.equal(load.kind, "stopped");
    if (load.kind !== "stopped") return;
    assert.equal(load.outcome.ending, "failed");
    assert.deepEqual(load.outcome.problems, [
      "after_dispatch: native_reply_invalid: the reply could not be decoded",
    ]);
  });

  for (const kind of ["invalid", "unavailable", "cancelled"] as const) {
    test(`an admission that ended ${kind} stops at check`, () => {
      assert.deepEqual(readAdmission({ kind, diagnostics: [diagnostic] }), {
        kind: "stopped",
        stage: "check",
        ending: kind,
        problems: [
          "unknown_field (entries.R999) at review/rules/review.rules.json: unknown field `asks`",
        ],
        partial: undefined,
      });
    });
  }

  test("a failed admission stops at check with its failure", () => {
    const admission = readAdmission({ kind: "failed", failure });

    assert.equal(admission.kind, "stopped");
    if (admission.kind !== "stopped") return;
    assert.equal(admission.stage, "check");
    assert.equal(admission.ending, "failed");
  });
});

describe("the real SDK without a model key", () => {
  const reviewDirectory = resolve(import.meta.dirname, "..");
  const fixtureRoot = resolve(reviewDirectory, "test-fixtures");

  test("a directory with no configuration in it or above it stops at load", async () => {
    // `load` searches parent directories, so the empty directory sits outside this repository.
    const empty = mkdtempSync(join(tmpdir(), "review-checks-no-configuration-"));
    try {
      const loaded = await loadReviewConfiguration(empty);

      assert.equal(loaded.kind, "stopped");
      if (loaded.kind !== "stopped") return;
      assert.equal(loaded.outcome.stage, "load");
      assert.match(loaded.outcome.problems[0] ?? "", /^no_config_found/u);
    } finally {
      rmSync(empty, { recursive: true, force: true });
    }
  });

  test("a configuration with no model request budget stops at check, before any run", async () => {
    // The SDK refuses a zero budget at admission, so nothing is dispatched and no credential is
    // looked up, whatever this machine holds.
    const loaded = await loadReviewConfiguration(reviewDirectory);
    assert.equal(loaded.kind, "loaded");
    if (loaded.kind !== "loaded") return;
    const configuration = {
      ...loaded.configuration,
      configuration: {
        ...loaded.configuration.configuration,
        limits: { ...loaded.configuration.configuration.limits, max_model_requests: 0 },
      },
    };

    const outcome = await runLoadedReviewChecks({
      configuration,
      repositoryRoot: fixtureRoot,
      absolutePaths: [resolve(fixtureRoot, "crates/sample-service/src/lib.rs")],
    });

    assert.equal(outcome.kind, "stopped");
    if (outcome.kind !== "stopped") return;
    assert.equal(outcome.stage, "check");
    assert.equal(outcome.ending, "invalid");
    assert.notEqual(outcome.problems.length, 0);
    assert.equal(outcome.partial, undefined);
  });
});
