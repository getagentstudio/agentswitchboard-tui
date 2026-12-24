// Statistics for R41's paired timings. The number reported is the quantile of what each pair
// ADDS, never a difference of two quantiles. A failed or timed-out action is slower than any
// threshold, so it stays in the sample as Infinity.
import assert from "node:assert/strict";

export type Milliseconds = number;

export interface TimedPair {
  readonly block: number;
  readonly localMs: Milliseconds;
  readonly remoteMs: Milliseconds;
}

/** What the far path adds. Any failure on either side counts against the far path. */
export function addedTime({ localMs, remoteMs }: TimedPair): Milliseconds {
  if (!Number.isFinite(remoteMs) || !Number.isFinite(localMs)) return Infinity;
  return remoteMs - localMs;
}

/** Nearest rank, so the answer is always one of the samples. */
export function quantile(samples: readonly number[], q: number): number {
  assert(samples.length > 0 && q > 0 && q <= 1, "quantile needs samples and 0 < q <= 1");
  const sorted = samples.toSorted((a, b) => a - b);
  const value = sorted[Math.max(0, Math.ceil(q * sorted.length) - 1)];
  assert(value !== undefined);
  return value;
}

/** Small seeded generator (mulberry32), so a receipt's intervals can be recomputed. */
export function seededRandom(seed: number): () => number {
  let state = seed >>> 0;
  return () => {
    state = (state + 0x6d2b79f5) >>> 0;
    let mixed = Math.imul(state ^ (state >>> 15), 1 | state);
    mixed ^= mixed + Math.imul(mixed ^ (mixed >>> 7), 61 | mixed);
    return ((mixed ^ (mixed >>> 14)) >>> 0) / 4_294_967_296;
  };
}

export interface Interval {
  readonly value: Reported;
  readonly low: Reported;
  readonly high: Reported;
}
/** JSON has no Infinity, so a failure is named rather than turned into null. */
export type Reported = number | "failed";

function reported(value: number): Reported {
  return Number.isFinite(value) ? Math.round(value * 100) / 100 : "failed";
}

const runLength = 10;
const resamples = 2000;

/**
 * Neighbouring pairs share network weather, so each measured block is resampled in runs of
 * consecutive pairs. The blocks themselves are kept, because three are too few to resample.
 */
function resampledQuantiles(
  blocks: readonly (readonly number[])[],
  qs: readonly number[],
  random: () => number,
): readonly (readonly number[])[] {
  const draws = qs.map((): number[] => []);
  for (let round = 0; round < resamples; round++) {
    const sample: number[] = [];
    for (const block of blocks) {
      const end = sample.length + block.length;
      while (sample.length < end) {
        const start = Math.floor(random() * block.length);
        for (let step = 0; step < runLength && sample.length < end; step++) {
          const value = block[(start + step) % block.length];
          assert(value !== undefined);
          sample.push(value);
        }
      }
    }
    qs.forEach((q, index) => draws[index]?.push(quantile(sample, q)));
  }
  return draws;
}

export interface SampleSummary {
  readonly samples: number;
  readonly failed: number;
  readonly p50: Interval;
  readonly p90: Interval;
  readonly p99: Interval;
  readonly byBlock: readonly { readonly p50: Reported; readonly p90: Reported }[];
}

export function summarizeBlocks(
  blocks: readonly (readonly number[])[],
  seed: number = 41,
): SampleSummary {
  const filled = blocks.filter((block) => block.length > 0);
  const all = filled.flat();
  assert(all.length > 0, "no samples");
  const [p50 = [], p90 = [], p99 = []] = resampledQuantiles(
    filled,
    [0.5, 0.9, 0.99],
    seededRandom(seed),
  );
  const interval = (q: number, draws: readonly number[]): Interval => ({
    value: reported(quantile(all, q)),
    low: reported(quantile(draws, 0.025)),
    high: reported(quantile(draws, 0.975)),
  });
  return {
    samples: all.length,
    failed: all.filter((value) => !Number.isFinite(value)).length,
    p50: interval(0.5, p50),
    p90: interval(0.9, p90),
    p99: interval(0.99, p99),
    byBlock: filled.map((block) => ({
      p50: reported(quantile(block, 0.5)),
      p90: reported(quantile(block, 0.9)),
    })),
  };
}

export interface PairedSummary {
  readonly local: SampleSummary;
  readonly remote: SampleSummary;
  readonly added: SampleSummary;
}

export function summarizePairs(pairs: readonly TimedPair[], seed?: number): PairedSummary {
  const numbers = [...new Set(pairs.map(({ block }) => block))].toSorted((a, b) => a - b);
  const by = (read: (pair: TimedPair) => number): SampleSummary =>
    summarizeBlocks(
      numbers.map((number) => pairs.filter(({ block }) => block === number).map(read)),
      seed,
    );
  return {
    local: by(({ localMs }) => localMs),
    remote: by(({ remoteMs }) => remoteMs),
    added: by(addedTime),
  };
}

export interface ClockComparison {
  /** Add to a far time to get this Mac's time. */
  readonly farToLocalMs: number;
  /** Half the best round trip, plus the far clock's one millisecond step. */
  readonly errorMs: number;
  readonly samples: number;
}

/** The far clock was read somewhere inside each round trip. The shortest trip bounds it best. */
export function compareClocks(
  trips: readonly { readonly sentMs: number; readonly farMs: number; readonly receivedMs: number }[],
): ClockComparison {
  const best = trips.toSorted(
    (a, b) => a.receivedMs - a.sentMs - (b.receivedMs - b.sentMs),
  )[0];
  assert(best, "no clock samples");
  const half = (best.receivedMs - best.sentMs) / 2;
  assert(half >= 0, "clock ran backwards");
  return {
    farToLocalMs: best.sentMs + half - best.farMs,
    errorMs: half + 1,
    samples: trips.length,
  };
}
