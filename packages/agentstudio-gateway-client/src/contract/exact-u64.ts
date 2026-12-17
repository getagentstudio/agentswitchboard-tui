import { Schema } from "#gateway/effect-runtime";

const maximumU64 = 18_446_744_073_709_551_615n;
const decimal = /^(0|[1-9][0-9]*)$/;

export const exactU64 = Schema.BigInt.check(
  Schema.isGreaterThanOrEqualToBigInt(0n),
  Schema.isLessThanOrEqualToBigInt(maximumU64),
);

export function decodeDecimalCursor(source: string): bigint {
  if (!decimal.test(source) || source.length > 20) throw new Error("Invalid decimal u64 cursor");
  return Schema.decodeUnknownSync(exactU64)(BigInt(source));
}

type PathSegment = string | "*";

/**
 * Exact published wire paths whose JSON integer tokens represent u64 cursors,
 * sequences, epochs, or wire timestamps. Tool input payloads under `item`
 * (e.g. `record.event.item.body.body.call.action.input.value`) are never listed
 * here so nested fields named `epoch` or `sequence` remain untouched (R4).
 */
const wireU64Paths: readonly (readonly PathSegment[])[] = [
  ["sequence"],
  ["epoch"],
  ["afterSequence"],
  ["replayEpoch"],
  ["serverTsMs"],
  ["asOfSequence"],
  ["oldestSequence"],
  ["newestSequence"],
  ["asOfMs"],
  ["generation"],
  ["input", "generation"],
  ["input", "asOfMs"],
  ["record", "sequence"],
  ["record", "event", "replayEpoch"],
  ["event", "replayEpoch"],
  ["events", "*", "sequence"],
  ["events", "*", "event", "replayEpoch"],
  ["items", "*", "sequence"],
  ["items", "*", "event", "replayEpoch"],
  ["*", "sequence"],
  ["*", "event", "replayEpoch"],
  ["result", "structuredContent", "epoch"],
  ["result", "structuredContent", "asOfSequence"],
  ["result", "structuredContent", "oldestSequence"],
  ["result", "structuredContent", "newestSequence"],
  ["result", "structuredContent", "events", "*", "sequence"],
  ["result", "structuredContent", "events", "*", "event", "replayEpoch"],
  ["result", "structuredContent", "items", "*", "sequence"],
  ["result", "structuredContent", "items", "*", "event", "replayEpoch"],
  // Gateway counters, in both the structured result and its duplicated text content.
  ...[
    "pageRequestsTotal",
    "sourceReadsTotal",
    "sourceCancelsTotal",
    "searchRequestsTotal",
    "activeSlots",
    "copyBytesCurrent",
    "copyBytesPeak",
    "unloadedChangesCurrent",
    "dirtyRangesMarkedTotal",
    "sessionsCached",
  ].flatMap((counter) => [[counter], ["result", "structuredContent", counter]]),
  // The switch number a `session_focus` answer says the Gateway follows.
  ["currentSwitchNumber"],
  ["result", "structuredContent", "currentSwitchNumber"],
  // A driving tool's receipt: the event number the Router saved the command at (M4). The
  // Router's own reply beside it stays as the Router wrote it.
  ["outcome", "receipt"],
  ["result", "structuredContent", "outcome", "receipt"],
];

function isWireU64Path(path: readonly (string | number)[]): boolean {
  for (const pattern of wireU64Paths) {
    if (pattern.length !== path.length) continue;
    let matches = true;
    for (let index = 0; index < pattern.length; index++) {
      const expected = pattern[index];
      const actual = path[index];
      if (expected === "*") {
        if (typeof actual !== "number") {
          matches = false;
          break;
        }
      } else if (actual !== expected) {
        matches = false;
        break;
      }
    }
    if (matches) return true;
  }
  return false;
}

/**
 * Position-scoped JSON parser that decodes published wire u64 integers to exact
 * `bigint` values only at their declared schema positions, leaving all nested
 * payloads (including tool inputs with keys named `epoch` or `sequence`) untouched.
 */
export function parseWireJson(source: string): unknown {
  let offset = 0;
  const length = source.length;
  const path: (string | number)[] = [];

  function skipWhitespace(): void {
    while (offset < length) {
      const code = source.charCodeAt(offset);
      if (code === 0x20 || code === 0x09 || code === 0x0a || code === 0x0d) {
        offset++;
      } else {
        break;
      }
    }
  }

  function parseValue(): unknown {
    skipWhitespace();
    if (offset >= length) throw new SyntaxError("Unexpected end of JSON input");
    const ch = source.charCodeAt(offset);
    if (ch === 0x7b) return parseObject(); // {
    if (ch === 0x5b) return parseArray(); // [
    if (ch === 0x22) return parseString(); // "
    if (ch === 0x74) return parseLiteral("true", true);
    if (ch === 0x66) return parseLiteral("false", false);
    if (ch === 0x6e) return parseLiteral("null", null);
    if (ch === 0x2d || (ch >= 0x30 && ch <= 0x39)) return parseNumber();
    throw new SyntaxError(`Unexpected token '${source[offset]}' at position ${offset}`);
  }

  function parseLiteral<TValue>(literal: string, value: TValue): TValue {
    if (source.startsWith(literal, offset)) {
      offset += literal.length;
      return value;
    }
    throw new SyntaxError(`Unexpected token at position ${offset}`);
  }

  function parseString(): string {
    const start = offset;
    offset++; // opening quote
    while (offset < length) {
      const ch = source.charCodeAt(offset);
      if (ch === 0x22) {
        offset++;
        const decoded: unknown = JSON.parse(source.slice(start, offset));
        if (typeof decoded !== "string") {
          throw new SyntaxError(`Expected JSON string at position ${start}`);
        }
        return decoded;
      }
      if (ch === 0x5c) {
        offset += 2;
        continue;
      }
      if (ch < 0x20) throw new SyntaxError(`Unescaped control character at position ${offset}`);
      offset++;
    }
    throw new SyntaxError("Unterminated string in JSON");
  }

  function parseNumber(): number | bigint | string {
    const start = offset;
    if (source.charCodeAt(offset) === 0x2d) offset++;
    if (offset >= length) throw new SyntaxError("Invalid number");
    if (source.charCodeAt(offset) === 0x30) {
      offset++;
    } else if (source.charCodeAt(offset) >= 0x31 && source.charCodeAt(offset) <= 0x39) {
      while (offset < length && source.charCodeAt(offset) >= 0x30 && source.charCodeAt(offset) <= 0x39) {
        offset++;
      }
    } else {
      throw new SyntaxError(`Invalid number at position ${offset}`);
    }
    if (offset < length && source.charCodeAt(offset) === 0x2e) {
      offset++;
      if (offset >= length || source.charCodeAt(offset) < 0x30 || source.charCodeAt(offset) > 0x39) {
        throw new SyntaxError(`Invalid fractional number at position ${offset}`);
      }
      while (offset < length && source.charCodeAt(offset) >= 0x30 && source.charCodeAt(offset) <= 0x39) {
        offset++;
      }
    }
    if (offset < length && (source.charCodeAt(offset) === 0x65 || source.charCodeAt(offset) === 0x45)) {
      offset++;
      if (offset < length && (source.charCodeAt(offset) === 0x2b || source.charCodeAt(offset) === 0x2d)) {
        offset++;
      }
      if (offset >= length || source.charCodeAt(offset) < 0x30 || source.charCodeAt(offset) > 0x39) {
        throw new SyntaxError(`Invalid exponent at position ${offset}`);
      }
      while (offset < length && source.charCodeAt(offset) >= 0x30 && source.charCodeAt(offset) <= 0x39) {
        offset++;
      }
    }
    const raw = source.slice(start, offset);
    if (isWireU64Path(path)) {
      return decodeDecimalCursor(raw);
    }
    const num = Number(raw);
    if (!Number.isFinite(num)) throw new SyntaxError(`Non-finite number ${raw}`);
    const isIntegerToken = !raw.includes(".") && !raw.includes("e") && !raw.includes("E");
    if (isIntegerToken && !Number.isSafeInteger(num)) {
      // Preserve exact raw numeric digits for nested integers outside JS safe integer range (R4 / F3).
      return raw;
    }
    return num;
  }

  function parseArray(): unknown[] {
    offset++; // [
    const result: unknown[] = [];
    skipWhitespace();
    if (offset < length && source.charCodeAt(offset) === 0x5d) {
      offset++;
      return result;
    }
    let index = 0;
    while (true) {
      path.push(index);
      result.push(parseValue());
      path.pop();
      index++;
      skipWhitespace();
      if (offset >= length) throw new SyntaxError("Unterminated array in JSON");
      const ch = source.charCodeAt(offset);
      if (ch === 0x5d) {
        offset++;
        return result;
      }
      if (ch === 0x2c) {
        offset++;
        continue;
      }
      throw new SyntaxError(`Expected ',' or ']' at position ${offset}`);
    }
  }

  function parseObject(): Record<string, unknown> {
    offset++; // {
    const result: Record<string, unknown> = {};
    skipWhitespace();
    if (offset < length && source.charCodeAt(offset) === 0x7d) {
      offset++;
      return result;
    }
    while (true) {
      skipWhitespace();
      if (offset >= length || source.charCodeAt(offset) !== 0x22) {
        throw new SyntaxError(`Expected string key at position ${offset}`);
      }
      const key = parseString();
      skipWhitespace();
      if (offset >= length || source.charCodeAt(offset) !== 0x3a) {
        throw new SyntaxError(`Expected ':' at position ${offset}`);
      }
      offset++; // :
      path.push(key);
      const value = parseValue();
      path.pop();
      if (key === "__proto__") {
        Object.defineProperty(result, key, {
          value,
          enumerable: true,
          configurable: true,
          writable: true,
        });
      } else {
        result[key] = value;
      }
      skipWhitespace();
      if (offset >= length) throw new SyntaxError("Unterminated object in JSON");
      const ch = source.charCodeAt(offset);
      if (ch === 0x7d) {
        offset++;
        return result;
      }
      if (ch === 0x2c) {
        offset++;
        continue;
      }
      throw new SyntaxError(`Expected ',' or '}' at position ${offset}`);
    }
  }

  const parsed = parseValue();
  skipWhitespace();
  if (offset !== length) {
    throw new SyntaxError(`Unexpected trailing content at position ${offset}`);
  }
  return parsed;
}
