// Parse the daemon's and the gateway's stderr telemetry (gw/DEL-03) and check it against the
// link's memory limits. Peaks are the largest over connections, so `within_budget` speaks for
// one connection. `control_reserve` repeats a setting and shows no A21 behaviour.
import assert from "node:assert/strict";

export const daemonLimitBytes = 4_718_592;
export const gatewayLimitBytes = 3_145_728;
export const controlReserveBytes = 262_144;

export type TelemetryLine = Readonly<Record<string, string>>;

export function telemetryFields(prefix: string, line: string): TelemetryLine {
  assert(line.startsWith(prefix + " "), `expected ${prefix}, got ${line.slice(0, 40)}`);
  const fields: Record<string, string> = {};
  for (const pair of line.slice(prefix.length).trim().split(/\s+/)) {
    const [key, value, extra] = pair.split("=");
    assert(key && value && extra === undefined && !(key in fields), `bad ${prefix} field ${pair}`);
    fields[key] = value;
  }
  return fields;
}

export function telemetryNumber(line: TelemetryLine, name: string): number {
  const text = line[name];
  assert(text !== undefined && /^\d+$/.test(text), `${name} missing or not a number`);
  const value = Number(text);
  assert(Number.isSafeInteger(value), `${name} is too large`);
  return value;
}

function checkMemory(line: TelemetryLine, limit: number): void {
  const peak = telemetryNumber(line, "peak_tracked_bytes");
  assert.equal(telemetryNumber(line, "limit_bytes"), limit, "limit_bytes");
  assert(peak > 0, "peak_tracked_bytes is zero, so nothing crossed the link");
  assert(peak <= limit, `peak_tracked_bytes ${peak} is over ${limit}`);
  assert(telemetryNumber(line, "tracked_bytes") <= peak, "tracked_bytes is over its peak");
  assert.equal(line.within_budget, "true", "within_budget");
}

/** This line also names the library and its version, as words without a value. */
export function checkedQuicConfig(line: string): TelemetryLine {
  const settings = line.split(" ").filter((word) => word.includes("="));
  assert(line.startsWith("daemon-quic-config "), "expected daemon-quic-config");
  const fields = telemetryFields("daemon-quic-config", ["daemon-quic-config", ...settings].join(" "));
  assert.equal(fields.profile, "Narrow", "profile");
  assert.equal(fields.cc, "bbr2_gcongestion", "congestion control");
  assert.equal(telemetryNumber(fields, "conn_window"), 1_048_576, "conn_window");
  assert.equal(telemetryNumber(fields, "stream_window"), 65_536, "stream_window");
  assert.equal(telemetryNumber(fields, "control_reserve"), controlReserveBytes, "control_reserve");
  return fields;
}

export function checkedDaemonStats(line: string): TelemetryLine {
  const fields = telemetryFields("daemon-stats", line);
  checkMemory(fields, daemonLimitBytes);
  const reserve = telemetryNumber(fields, "control_reserve_bytes");
  assert.equal(reserve, controlReserveBytes, "control_reserve_bytes");
  assert(telemetryNumber(fields, "reads_admitted") > 0, "no read was admitted");
  assert(telemetryNumber(fields, "history_bytes_accepted") > 0, "no history crossed the link");
  return fields;
}

export function checkedGatewayStats(line: string): TelemetryLine {
  const fields = telemetryFields("gateway-stats", line);
  checkMemory(fields, gatewayLimitBytes);
  assert(telemetryNumber(fields, "page_endings_read") > 0, "no page ended at the gateway");
  return fields;
}

/** The newest complete line that starts with `prefix`, after `offset`. */
export function lastLineStarting(log: string, prefix: string, offset: number = 0): string | undefined {
  return log
    .slice(offset)
    .split("\n")
    .slice(0, -1)
    .findLast((line) => line.startsWith(prefix));
}
