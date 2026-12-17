---
name: sunstack-review-checks
description: "Use when reviewing an agentswitchboard-tui pull request, branch or plan against REVIEW.md, or running its automated review checks (judged R001–R003 nudges and the mechanical source-file and architecture gate) on a change. Not for verifying behaviour (verify-agentswitchboard-tui)."
---

# Sunstack Review Checks

The review checks are nudges and gates. A judged nudge says "look here, this may break rule X", and you decide; a nudge is a reason to read the code, never a verdict, and a quiet run is not an approval. The mechanical gate (file size, single-word module names, crate layers, lint inheritance, test-support edges) either passes or names the exact file. The rules, and how to review a change, are in [REVIEW.md](../../../REVIEW.md); read them there rather than from memory. Run everything from the repository root.

## Workflow

1. Read the change and the design it claims to follow. Completion: you can name that design, or say the change names none.
2. IF the work is a plan with no code yet, skip steps 3 and 4: check the plan against the rules in REVIEW.md and cite each problem by the plan file and its section heading or line. Then report as in step 5.
3. Run both checks on the change's range, with its head checked out:

   ```sh
   pnpm --dir review install --frozen-lockfile
   node review/src/review-checks.ts --base <base> --head <head>
   cargo gc nextest run -p workspace-architecture-check
   ```

   Judged checks need `OPENROUTER_API_KEY` in the environment. Launch the command under the secret-manager run command your workspace provides for agent credentials; never print the key or write it to a file. Without one, run it anyway and handle the unavailable pieces as in step 4.

   With no arguments `review-checks.ts` checks `git merge-base origin/main HEAD` to `HEAD`. Read it by exit code and output:
   - **Exit 0, "nothing to check":** the change has no Rust files under `crates/`, or no rule selects a piece in them.
   - **Exit 0 with a summary line:** the run completed. Go on to step 4.
   - **Exit 1, stderr says "The review run is incomplete":** stdout lists every piece left unevaluated and every file never reached, with place and reason, then the summary. Go on to step 4 and read each of those yourself.
   - **Exit 1, stderr says "The review stopped at":** the configuration, admission or run stopped. Results under "Partial results from before it stopped" are real but incomplete; treat every changed file they don't cover as unchecked. Report stderr.
   - **Exit 1 with neither:** an unknown revision, a git failure, or a checkout that differs from the head. Fix it and rerun; otherwise report stderr.
   - **Exit 2:** the arguments were wrong. Fix them and rerun.

   The architecture gate's failures name the file and the broken rule (`source file policy: "<path>" has N physical lines`, `... is a single-word module file`, `forbidden Normal dependency: a -> b`, `<crate>: [WorkspaceLintsNotInherited]`). Completion: both exit codes and the summary lines are recorded.
4. Read every nudge at its line, with the function or file around it, against its rule in REVIEW.md.
   - **finding:** confirm or dismiss it, with the reason.
   - **uncertain:** read the code and decide.
   - **unavailable, incomplete or not reached:** read that piece or file yourself against the rule. Run the printed `sunstack lint` command, which makes small paid model requests, only when those pieces matter to the decision and your reading can't settle them. Never print, copy or store a model key.

   Every architecture-gate failure is a finding at the named file. Completion: every nudge, gate failure and unevaluated piece has your decision and its reason.
5. Report each confirmed finding with its repository-relative `path:line`, its rule, and why. Check output holds absolute local paths: never paste it raw into a public pull request, issue or thread.

The review is not done while any nudge, gate failure, or piece or file not evaluated, lacks a decision.
