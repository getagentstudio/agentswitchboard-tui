export type PortabilityCapability =
  | "bun-runtime"
  | "system-clock"
  | "timers"
  | "system-entropy"
  | "node-buffer"
  | "process-runtime"
  | "global-fetch"
  | "node-builtin"
  | "node-filesystem"
  | "bun-adapter-import"
  | "gateway-facade-import"
  | "node-host-import"
  | "plugin-materializer-import"
  | "system-clock-import"
  | "legacy-runtime-fallback"
  | "test-support-import";

export interface PortabilityViolation {
  readonly path: string;
  readonly capability: PortabilityCapability;
  readonly line: number;
}

export type StaleAllowlistEntry =
  | { readonly path: string; readonly kind: "missing-file" }
  | {
      readonly path: string;
      readonly kind: "unused-capability";
      readonly capability: PortabilityCapability;
    };

const gateway = "packages/agentstudio-gateway-client/src/";
const app = "apps/agentswitchboard-tui/src/";
export const PORTABILITY_ALLOWLIST: Readonly<Record<string, readonly PortabilityCapability[]>> = {
  [gateway + "adapters/bun/bun-fd3-transport.ts"]: ["bun-runtime", "node-builtin"],
  [gateway + "adapters/bun/bun-unix-transport.ts"]: ["global-fetch"],
  [gateway + "adapters/bun/bun-gateway-runtime.ts"]: ["system-entropy", "global-fetch"],
  [gateway + "transport/gateway-client.ts"]: ["bun-adapter-import"],
  [gateway + "transport/fd3-relay-fetch.ts"]: ["bun-adapter-import"],
  [app + "main.ts"]: ["node-builtin", "process-runtime", "node-host-import", "bun-adapter-import"],
  [app + "launch/node-tui-host.ts"]: [
    "node-filesystem",
    "process-runtime",
    "plugin-materializer-import",
    "system-clock-import",
  ],
  [app + "launch/system-clock-scheduler.ts"]: ["system-clock", "timers", "system-entropy"],
  [app + "launch/legacy-runtime-defaults.ts"]: ["system-clock-import"],
  [app + "launch/launch-profile.ts"]: ["node-builtin", "process-runtime"],
  [app + "launch/launch-transport.ts"]: ["global-fetch"],
  [app + "plugins/plugin-materializer.ts"]: ["node-builtin"],
  [app + "plugins/switchboard-stage1/tui.tsx"]: ["system-clock", "timers"],
  [app + "session/gateway-attachment.ts"]: ["legacy-runtime-fallback"],
  [app + "opencode/open-code-stream.ts"]: ["legacy-runtime-fallback"],
  [app + "opencode/render-session-gate.ts"]: ["legacy-runtime-fallback"],
  [app + "driving/session-driving-controller.ts"]: ["legacy-runtime-fallback"],
  [app + "approvals/shim-approval-routes.ts"]: ["legacy-runtime-fallback"],
  [app + "approvals/operation-id-minting.ts"]: ["legacy-runtime-fallback"],
};

interface Token {
  readonly kind: "identifier" | "punctuator" | "string";
  readonly value: string;
  readonly line: number;
}

const beforeRegex = new Set([
  "",
  "(",
  "[",
  "{",
  "=",
  ",",
  ":",
  ";",
  "!",
  "?",
  "return",
  "throw",
  "case",
  ">",
  "&",
  "|",
]);

function tokenize(source: string): Token[] {
  const tokens: Token[] = [];
  let offset = 0;
  let line = 1;
  function take(): string {
    const char = source.charAt(offset++);
    if (char === "\n") line++;
    return char;
  }

  function quoted(quote: string, start: number): void {
    let value = "";
    let interpolated = false;
    while (offset < source.length) {
      const char = take();
      if (char === quote) break;
      if (char === "\\") value += take();
      else if (quote === "\x60" && char === "$" && source[offset] === "{") {
        interpolated = true;
        take();
        tokens.push({ kind: "punctuator", value: "{", line });
        scan(true);
      } else value += char;
    }
    if (!interpolated) tokens.push({ kind: "string", value, line: start });
  }

  function skipRegex(): void {
    let inClass = false;
    while (offset < source.length) {
      const char = take();
      if (char === "\\") take();
      else if (char === "[") inClass = true;
      else if (char === "]") inClass = false;
      else if (char === "/" && !inClass) break;
      else if (char === "\n") break;
    }
    while (/[a-z]/i.test(source.charAt(offset))) take();
    tokens.push({ kind: "string", value: "", line });
  }

  function scan(inTemplate: boolean): void {
    let depth = 0;
    while (offset < source.length) {
      const start = line;
      const char = take();
      if (/\s/.test(char)) continue;
      if (char === "/" && source[offset] === "/") {
        while (offset < source.length && take() !== "\n") continue;
      } else if (char === "/" && source[offset] === "*") {
        take();
        while (offset < source.length && !source.startsWith("*/", offset)) take();
        offset += 2;
      } else if (char === "'" || char === '"' || char === "\x60") {
        quoted(char, start);
      } else if (char === "/" && beforeRegex.has(tokens.at(-1)?.value ?? "")) {
        skipRegex();
      } else if (/[\w$]/.test(char)) {
        let value = char;
        while (/[\w$]/.test(source.charAt(offset))) value += take();
        tokens.push({ kind: "identifier", value, line: start });
      } else {
        tokens.push({ kind: "punctuator", value: char, line: start });
        if (char === "{") depth++;
        if (char === "}" && --depth < 0 && inTemplate) return;
      }
    }
  }
  scan(false);
  return tokens;
}

const builtin =
  /^(?:node:|(?:fs|crypto|os|util|path|http|https|net|child_process|stream|events|url|buffer|assert|async_hooks|cluster|console|constants|dgram|diagnostics_channel|dns|domain|http2|inspector|module|perf_hooks|process|punycode|querystring|readline|repl|string_decoder|sys|timers|tls|trace_events|tty|v8|vm|wasi|worker_threads|zlib)(?:\/|$))/;
const edges: readonly [RegExp, PortabilityCapability][] = [
  [/(^|\/)adapters\/bun\//, "bun-adapter-import"],
  [/(^|\/)(gateway-client|fd3-relay-fetch)$/, "gateway-facade-import"],
  [/(^|\/)node-tui-host$/, "node-host-import"],
  [/(^|\/)plugin-materializer$/, "plugin-materializer-import"],
  [/(^|\/)system-clock-scheduler$/, "system-clock-import"],
  [/(^|\/)legacy-runtime-defaults$/, "legacy-runtime-fallback"],
];

function importKind(tokens: readonly Token[], i: number): "type" | "value" | undefined {
  const prev = tokens[i - 1]?.value;
  if (
    prev === "import" ||
    (prev === "(" && ["import", "require"].includes(tokens[i - 2]?.value ?? ""))
  )
    return "value";
  if (prev !== "from") return undefined;
  for (let j = i - 2; j >= 0; j--) {
    const word = tokens[j]?.value;
    if (word === ";") break;
    if (word !== "import" && word !== "export") continue;
    if (tokens[j + 1]?.value === "type" && tokens[j + 2]?.value !== "from") return "type";
    if (tokens[j + 1]?.value !== "{") return "value";
    // Inline type specifiers can be mixed with runtime bindings.
    for (let k = j + 2; k < i - 2; k++) {
      if (
        (k === j + 2 || tokens[k - 1]?.value === ",") &&
        (tokens[k]?.value !== "type" || ["as", ",", "}"].includes(tokens[k + 1]?.value ?? ""))
      )
        return "value";
    }
    return "type";
  }
  return undefined;
}

function isDeclaration(tokens: readonly Token[], index: number): boolean {
  const before = tokens[index - 1]?.value ?? "";
  const after = tokens[index + 1]?.value;
  if (after === ":" && ["{", ",", ";", "readonly", "public", "private"].includes(before))
    return true;
  if (
    after !== "(" ||
    !["{", ";", ",", "}", "public", "private", "protected", "static", "async"].includes(before)
  )
    return false;
  let depth = 0;
  for (let i = index + 1; i < tokens.length; i++) {
    if (tokens[i]?.value === "(") depth++;
    if (tokens[i]?.value === ")" && --depth === 0) {
      const next = tokens[i + 1]?.value;
      return next === ":" || next === "{";
    }
  }
  return false;
}

const identifiers = new Map<string, PortabilityCapability>([
  ["Bun", "bun-runtime"],
  ["Buffer", "node-buffer"],
  ["process", "process-runtime"],
  ["performance", "system-clock"],
  ["setTimeout", "timers"],
  ["clearTimeout", "timers"],
  ["setInterval", "timers"],
  ["clearInterval", "timers"],
]);

function identifierCapability(
  tokens: readonly Token[],
  i: number,
  word: string,
): PortabilityCapability | undefined {
  const global = ["window", "self", "globalThis"].includes(word);
  const prev = tokens[i - 1]?.value;
  if (prev === "." || isDeclaration(tokens, i)) return undefined;
  if (word.includes("NodeFileSystem")) return "node-filesystem";
  const member = (start: number): [string, number] => {
    const op = tokens[start]?.value === "?" ? start + 1 : start;
    const bracket = tokens[op]?.value === "[";
    if (!bracket && tokens[op]?.value !== ".") return ["", op];
    return [tokens[op + 1]?.value ?? "", op + (bracket ? 3 : 2)];
  };
  const [base, end] = global ? member(i + 1) : ([word, i + 1] as const);
  if (global && (base === "fetch" || base === "WebSocket")) return "global-fetch";
  const [property] = member(end);
  if (
    base === "Date" &&
    (property === "now" ||
      (prev === "new" && tokens[end]?.value === "(" && tokens[end + 1]?.value === ")"))
  )
    return "system-clock";
  if (base === "crypto" && (property === "randomUUID" || property === "getRandomValues"))
    return "system-entropy";
  if (base === "AbortSignal" && property === "timeout") return "timers";
  return identifiers.get(base);
}

/** Return observations before filtering so a stale grant cannot hide behind itself. */
export function sourceCapabilities(
  path: string,
  sourceText: string,
): readonly PortabilityViolation[] {
  const tokens = tokenize(sourceText);
  const found: PortabilityViolation[] = [];
  tokens.forEach(({ line, value, kind }, i) => {
    const note = (capability: PortabilityCapability): void => {
      found.push({ path, line, capability });
    };
    if (kind === "identifier") {
      const capability = identifierCapability(tokens, i, value);
      if (capability) note(capability);
    }
    if (kind !== "string") return;
    const edge = importKind(tokens, i);
    if (!edge) return;
    if (builtin.test(value)) note("node-builtin");
    if (value.includes("NodeFileSystem")) note("node-filesystem");
    if (/(^|\/)tests\/support\//.test(value)) note("test-support-import");
    if (edge === "type") return;
    const specifier = value.replace(/\.[cm]?[jt]sx?$/, "");
    for (const [pattern, capability] of edges) if (pattern.test(specifier)) note(capability);
  });
  return found;
}

export function checkSourcePortability(
  repoRelativePath: string,
  sourceText: string,
): readonly PortabilityViolation[] {
  const allowed = PORTABILITY_ALLOWLIST[repoRelativePath] ?? [];
  return sourceCapabilities(repoRelativePath, sourceText).filter(
    ({ capability }) => !allowed.includes(capability),
  );
}

export function findStaleAllowlistEntries(
  existingRepoPaths: ReadonlySet<string>,
  observedCapabilitiesByFile: ReadonlyMap<string, ReadonlySet<PortabilityCapability>>,
): readonly StaleAllowlistEntry[] {
  const stale: StaleAllowlistEntry[] = [];
  for (const [path, allowed] of Object.entries(PORTABILITY_ALLOWLIST)) {
    if (!existingRepoPaths.has(path)) stale.push({ kind: "missing-file", path });
    else
      for (const capability of allowed) {
        if (!observedCapabilitiesByFile.get(path)?.has(capability))
          stale.push({ kind: "unused-capability", path, capability });
      }
  }
  return stale;
}
