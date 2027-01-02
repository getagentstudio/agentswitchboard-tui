/* oxlint-disable no-restricted-properties -- T-0368 */
// Run one scenario on its own rig: private gateway, socket, home and evidence directory.
import { writeFileSync } from "node:fs";
import { join } from "node:path";
import { CaseRecorder, type Scenario, type ScenarioResult } from "./journey-case-recorder.ts";
import { JourneyRig, type RigContext } from "./native-journey-rig.ts";

export interface DrivenScenario {
  readonly result: ScenarioResult;
  /** Chrome renders after every scenario has been driven, so it never slows a timed step. */
  render(): Promise<readonly string[]>;
}

export async function driveScenario(context: RigContext, scenario: Scenario): Promise<DrivenScenario> {
  const started = performance.now();
  const rig = new JourneyRig(context, scenario.name);
  const cases = new CaseRecorder(scenario.outcomes);
  const errors: string[] = [];
  try {
    await scenario.run(rig, cases);
  } catch (error) {
    errors.push(String(error).slice(0, 1500));
  }
  errors.push(...(await rig.close()));
  const result: ScenarioResult = {
    name: scenario.name,
    cases: cases.complete(),
    errors,
    milliseconds: Math.round(performance.now() - started),
  };
  writeFileSync(join(rig.evidence, "cases.json"), JSON.stringify(result, null, 2) + "\n", {
    mode: 0o600,
    flag: "wx",
  });
  return { result, render: () => rig.renderCaptures() };
}
