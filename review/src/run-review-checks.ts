// Drives the SDK: load the review configuration, admit it, and run it on exactly the named
// files. Reading the SDK's outcomes into the review's own types is read-sdk-outcome.ts's job.
import { check, load, run } from "@sunstack/sdk";
import type { LoadedConfiguration } from "@sunstack/sdk";

import {
  collectAskedQuestions,
  readAdmission,
  readLoadOutcome,
  readRunOutcome,
} from "./read-sdk-outcome.ts";
import type { ReviewConfigurationLoad } from "./read-sdk-outcome.ts";
import type { ReviewRunOutcome } from "./review-report.ts";

export interface LoadedReviewCheckRequest {
  readonly configuration: LoadedConfiguration;
  /** Absolute repository root the checked paths belong to. */
  readonly repositoryRoot: string;
  /** Absolute paths of the files to check; must not be empty. */
  readonly absolutePaths: readonly string[];
}

/** Loads the review configuration the `sunstack` CLI reads, from its directory. */
export async function loadReviewConfiguration(
  reviewDirectory: string,
): Promise<ReviewConfigurationLoad> {
  return readLoadOutcome(await load({ directory: reviewDirectory }));
}

/** Admits a loaded configuration and runs it on exactly the given files. */
export async function runLoadedReviewChecks(
  request: LoadedReviewCheckRequest,
): Promise<ReviewRunOutcome> {
  const admission = readAdmission(await check(request.configuration));
  if (admission.kind === "stopped") return admission;
  // The SDK's `since` scope reads the whole worktree today, so the changed files are named
  // explicitly and run with scope `all`. Once `since` follows the diff's own paths, the
  // explicit list can give way to it.
  const outcome = await run(request.configuration, {
    root: request.repositoryRoot,
    scope: { kind: "all" },
    paths: [...request.absolutePaths],
  });
  return readRunOutcome(outcome, collectAskedQuestions(request.configuration));
}

/** Loads the configuration in `reviewDirectory`, then runs it on exactly the given files. */
export async function runReviewChecks(
  reviewDirectory: string,
  repositoryRoot: string,
  absolutePaths: readonly string[],
): Promise<ReviewRunOutcome> {
  const loaded = await loadReviewConfiguration(reviewDirectory);
  if (loaded.kind === "stopped") return loaded.outcome;
  return runLoadedReviewChecks({
    configuration: loaded.configuration,
    repositoryRoot,
    absolutePaths,
  });
}
