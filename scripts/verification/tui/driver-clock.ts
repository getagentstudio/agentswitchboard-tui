/* oxlint-disable no-restricted-properties -- T-0368 */
// The two-Mac driver's clock, and where the system clock stands on it. The FD 3 relay anchors its
// times to the system clock when it starts. The driver's origin is fixed when the driver starts,
// minutes earlier, and the system clock may be adjusted in between.

/** Steady, with its origin fixed at process start. Keys and `ManagedPty`'s chunks are both timed by it. */
export const driverNow = (): number => performance.timeOrigin + performance.now();

export interface ClockReadings {
  /** The live system clock, in whole milliseconds. */
  readonly system: () => number;
  readonly driver: () => number;
}

const liveReadings: ClockReadings = { system: () => Date.now(), driver: driverNow };
const ticks = 5;

/**
 * What to add to a system time to get the driver's time, read now. The system clock is exact only
 * as its millisecond changes, so this waits for a few changes. A late reading of the driver's
 * clock can only make the result larger, so the smallest is the best.
 */
export function readSystemToDriverMs({ system, driver }: ClockReadings = liveReadings): number {
  let smallest = Infinity;
  for (let tick = 0; tick < ticks; tick++) {
    const before = system();
    let changed = before;
    while (changed === before) changed = system();
    smallest = Math.min(smallest, driver() - changed);
  }
  return smallest;
}
