// Records each check against its adopted outcome. PASS and FINDING both mean the product was
// observed. FINDING means what was observed differs from the adopted outcome, so it belongs to
// the product's owner. FAIL means no such observation was made. Neither lets a run pass.
import assert from "node:assert/strict";
import type { JourneyRig } from "./native-journey-rig.ts";

/** Checks an adopted outcome. `observed` says what the screen or the counters showed instead. */
export function adopted(condition: boolean, observed: string): asserts condition {
  if (!condition) throw new OutcomeMismatch(observed);
}

export class OutcomeMismatch extends Error {}

export interface CaseResult {
  readonly id: string;
  readonly result: "PASS" | "FINDING" | "FAIL";
  readonly outcome: string;
  readonly observed?: string;
}

/** Case id to the adopted outcome, in the words of its source. */
export type AdoptedOutcomes = Readonly<Record<string, string>>;

export class CaseRecorder {
  readonly results: CaseResult[] = [];

  constructor(private readonly outcomes: AdoptedOutcomes) {}

  async check(id: string, observe: () => Promise<void> | void): Promise<void> {
    const outcome = this.outcomes[id];
    assert(outcome, `${id} has no adopted outcome`);
    assert(!this.results.some((result) => result.id === id), `${id} was checked twice`);
    try {
      await observe();
      this.results.push({ id, result: "PASS", outcome });
    } catch (error) {
      const observed = error instanceof Error ? error.message : String(error);
      const result = error instanceof OutcomeMismatch ? "FINDING" : "FAIL";
      this.results.push({ id, result, outcome, observed: observed.slice(0, 1500) });
    }
  }

  /** Every declared case, so one that a scenario never reached is a failure, not a gap. */
  complete(reason: string = "the scenario ended before this check"): readonly CaseResult[] {
    const reached = new Set(this.results.map(({ id }) => id));
    const missing = Object.entries(this.outcomes)
      .filter(([id]) => !reached.has(id))
      .map(([id, outcome]): CaseResult => ({ id, result: "FAIL", outcome, observed: reason }));
    return [...this.results, ...missing];
  }
}

export interface Scenario {
  readonly name: string;
  readonly outcomes: AdoptedOutcomes;
  run(rig: JourneyRig, cases: CaseRecorder): Promise<void>;
}

export interface ScenarioResult {
  readonly name: string;
  readonly cases: readonly CaseResult[];
  readonly errors: readonly string[];
  readonly milliseconds: number;
}

export type Verdict = "PASS" | "FINDINGS" | "FAIL";

export function verdictOf(results: readonly ScenarioResult[]): Verdict {
  const cases = results.flatMap((result) => result.cases);
  if (!cases.length || results.some(({ errors }) => errors.length > 0)) return "FAIL";
  if (cases.some(({ result }) => result === "FAIL")) return "FAIL";
  return cases.some(({ result }) => result === "FINDING") ? "FINDINGS" : "PASS";
}

export const exitCodes: Readonly<Record<Verdict, number>> = { PASS: 0, FAIL: 1, FINDINGS: 2 };

/** Runs at most `limit` at a time, and keeps the order. */
export async function inBatches<Item, Result>(
  items: readonly Item[],
  limit: number,
  work: (item: Item) => Promise<Result>,
): Promise<readonly Result[]> {
  assert(Number.isSafeInteger(limit) && limit > 0, "invalid concurrency");
  const results = new Map<number, Result>();
  const queue = [...items.entries()];
  const worker = async (): Promise<void> => {
    for (let next = queue.shift(); next; next = queue.shift())
      results.set(next[0], await work(next[1]));
  };
  await Promise.all(Array.from({ length: limit }, worker));
  return [...results.entries()].toSorted(([a], [b]) => a - b).map(([, result]) => result);
}

/** The `#n` message numbers on a screen, top to bottom. */
export function messageNumbers(screen: string): readonly number[] {
  return Array.from(screen.matchAll(/Message #(\d+)/g), ([, number]) => Number(number));
}

/** Each message once, in order, with none missing between the first and the last. */
export function assertUnbroken(numbers: readonly number[], label: string): void {
  adopted(numbers.length > 1, `${label}: expected messages, saw [${numbers.join(", ")}]`);
  const first = numbers[0] ?? 0;
  adopted(
    numbers.every((number, index) => number === first + index),
    `${label}: messages out of order, doubled or missing: ${numbers.join(", ")}`,
  );
}
