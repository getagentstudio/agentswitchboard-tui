import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { Schema } from "#gateway/effect-runtime";

const object = Schema.Record(Schema.String, Schema.Unknown);
const records = Schema.decodeUnknownSync(object);
const stringList = Schema.decodeUnknownSync(Schema.Array(Schema.String));
const contractDirectory = join(import.meta.dirname, "../../../crates/agentstudio-gateway-contract/contract");
const routerReadDirectory = join(contractDirectory, "router-read-contract");

function source(name: string): Record<string, unknown> {
  return records(JSON.parse(readFileSync(join(contractDirectory, name), "utf8")));
}

function routerReadSource(name: string): Record<string, unknown> {
  return records(JSON.parse(readFileSync(join(routerReadDirectory, name), "utf8")));
}

/** `document` with only `root` and the definitions it reaches, as a document of `$defs`. */
function definitionsReachableFrom(document: Record<string, unknown>, root: string): Record<string, unknown> {
  const definitions = records(document["$defs"] ?? {});
  const reached: Record<string, unknown> = {};
  const pending = [root];
  for (let name = pending.pop(); name !== undefined; name = pending.pop()) {
    if (Object.hasOwn(reached, name)) continue;
    const node = definitions[name];
    if (node === undefined) throw new Error(`Missing $defs entry ${name}`);
    reached[name] = node;
    for (const match of JSON.stringify(node).matchAll(/"#\/\$defs\/([A-Za-z0-9_]+)"/g)) {
      if (match[1] !== undefined) pending.push(match[1]);
    }
  }
  return { $defs: reached };
}

function definitionNames(
  document: Record<string, unknown>,
  prefix: string,
  options?: {
    readonly externalRefs?: Readonly<Record<string, string>>;
    readonly useExactU64?: boolean;
  },
): string {
  const definitions = records(document["$defs"] ?? {});
  const pending = new Map(Object.entries(definitions));
  const emitted = new Set<string>();
  const lines: string[] = [];
  while (pending.size > 0) {
    let progressed = false;
    for (const [name, node] of pending) {
      const references = Array.from(
        JSON.stringify(node).matchAll(/"#\/\$defs\/([A-Za-z0-9_]+)"/g),
        (match) => match[1],
      );
      if (references.some((reference) => reference === undefined || !emitted.has(reference))) continue;
      lines.push(`const ${prefix}${name} = ${schema(node, prefix, options)};`);
      emitted.add(name);
      pending.delete(name);
      progressed = true;
    }
    if (!progressed) throw new Error(`Schema references contain a cycle or missing definition (${prefix})`);
  }
  return lines.join("\n");
}

function schema(
  node: unknown,
  prefix: string,
  options?: {
    readonly externalRefs?: Readonly<Record<string, string>>;
    readonly useExactU64?: boolean;
  },
): string {
  const shape = records(node);
  const routerRef = shape["x-router-contract-ref"];
  if (typeof routerRef === "string") {
    const resolved = options?.externalRefs?.[routerRef];
    if (!resolved) throw new Error(`Unresolved x-router-contract-ref ${routerRef}`);
    return resolved;
  }
  const reference = shape["$ref"];
  if (typeof reference === "string") {
    if (!/^#\/\$defs\/[a-zA-Z0-9_]+$/.test(reference)) throw new Error(`Unexpected ref ${reference}`);
    return `${prefix}${reference.split("/").at(-1)}`;
  }
  if (Object.hasOwn(shape, "not") && isEmptyObject(shape.not)) {
    return "Schema.Never";
  }
  if (Object.hasOwn(shape, "const")) return `Schema.Literal(${JSON.stringify(shape.const)})`;
  const choices = shape.oneOf ?? shape.anyOf;
  if (Array.isArray(choices))
    return `Schema.Union([${choices.map((choice) => schema(choice, prefix, options)).join(", ")}])`;
  if (Array.isArray(shape.enum)) return `Schema.Literals(${JSON.stringify(shape.enum)})`;
  if (Array.isArray(shape.type)) {
    return `Schema.Union([${stringList(shape.type)
      .map((type) => schema({ ...shape, type }, prefix, options))
      .join(", ")}])`;
  }
  // Handle boolean-tagged conditional schemas such as Router BoundedText (cut: true vs cut: false).
  if (shape.type === "object" && isRecord(shape.if) && isRecord(shape.if.properties) && isRecord(shape.properties)) {
    const condEntries = Object.entries(shape.if.properties);
    const firstEntry = condEntries.length === 1 ? condEntries[0] : undefined;
    if (firstEntry !== undefined) {
      const [condField, condSchema] = firstEntry;
      if (isRecord(condSchema) && typeof condSchema.const === "boolean") {
        const baseRequired = new Set(stringList(shape.required ?? []));
        const thenRequired = new Set([
          ...baseRequired,
          ...(isRecord(shape.then) && Array.isArray(shape.then.required) ? stringList(shape.then.required) : []),
        ]);
        const elseForbidden = new Set(
          isRecord(shape.else) && isRecord(shape.else.not) && Array.isArray(shape.else.not.required)
            ? stringList(shape.else.not.required)
            : [],
        );
        const props = records(shape.properties);
        const buildBranch = (
          tagValue: boolean,
          requiredFields: ReadonlySet<string>,
          forbidden: ReadonlySet<string>,
        ): string => {
          const fields = Object.entries(props)
            .filter(([name]) => !forbidden.has(name))
            .map(([name, value]) => {
              if (name === condField) {
                return `${JSON.stringify(name)}: Schema.Literal(${JSON.stringify(tagValue)})`;
              }
              const code = schema(value, prefix, options);
              return `${JSON.stringify(name)}: ${requiredFields.has(name) ? code : `Schema.optionalKey(${code})`}`;
            });
          return `Schema.Struct({ ${fields.join(", ")} })`;
        };
        const thenBranch = buildBranch(condSchema.const, thenRequired, new Set());
        const elseBranch = buildBranch(!condSchema.const, baseRequired, elseForbidden);
        return `Schema.Union([${thenBranch}, ${elseBranch}])`;
      }
    }
  }
  switch (shape.type) {
    case undefined: {
      const structural = Object.keys(shape).filter(
        (key) => key !== "description" && key !== "title" && key !== "$schema" && key !== "$defs",
      );
      if (structural.length === 0) return "Schema.Unknown";
      break;
    }
    case "null":
      return "Schema.Null";
    case "boolean":
      return "Schema.Boolean";
    case "integer": {
      if (shape.format === "uint64" && options?.useExactU64 !== false) return "ExactU64";
      const checks = [
        typeof shape.minimum === "number" ? `Schema.isGreaterThanOrEqualTo(${shape.minimum})` : undefined,
        typeof shape.maximum === "number" ? `Schema.isLessThanOrEqualTo(${shape.maximum})` : undefined,
      ].filter((check) => check !== undefined);
      return checks.length === 0 ? "Schema.Int" : `Schema.Int.check(${checks.join(", ")})`;
    }
    case "string": {
      const checks = [
        typeof shape.minLength === "number" ? `Schema.isMinLength(${shape.minLength})` : undefined,
        typeof shape.maxLength === "number" ? `Schema.isMaxLength(${shape.maxLength})` : undefined,
        patternFilter(shape.pattern),
        typeof shape["x-maxUtf8Bytes"] === "number"
          ? `Schema.makeFilter((value: string) => new TextEncoder().encode(value).byteLength <= ${shape["x-maxUtf8Bytes"]})`
          : undefined,
      ].filter((check) => check !== undefined);
      return checks.length === 0 ? "Schema.String" : `Schema.String.check(${checks.join(", ")})`;
    }
    case "array":
      if (Array.isArray(shape.prefixItems)) {
        return `Schema.Tuple([${shape.prefixItems.map((item) => schema(item, prefix, options)).join(", ")}])`;
      }
      return `Schema.Array(${schema(shape.items, prefix, options)})`;
    case "object": {
      const required = new Set(stringList(shape.required ?? []));
      const fields = Object.entries(records(shape.properties ?? {})).map(([name, value]) => {
        const code = schema(value, prefix, options);
        return `${JSON.stringify(name)}: ${required.has(name) ? code : `Schema.optionalKey(${code})`}`;
      });
      return `Schema.Struct({ ${fields.join(", ")} })`;
    }
  }
  throw new Error(`Unimplemented JSON Schema shape ${JSON.stringify(node)}`);
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function isEmptyObject(value: unknown): boolean {
  return isRecord(value) && Object.keys(value).length === 0;
}

function patternFilter(pattern: unknown): string | undefined {
  if (typeof pattern !== "string") return undefined;
  if (pattern === String.raw`^[^\u0000]+$` || pattern === "^[^\\u0000]+$") {
    return "Schema.makeFilter((value: string) => value.length > 0 && !value.includes(String.fromCodePoint(0)))";
  }
  return `Schema.isPattern(new RegExp(${JSON.stringify(pattern)}))`;
}

// Convert a Rust-exported JSON Schema definition from local-frames.json into a portable
// effect-free TypeScript type declaration for OpenCode TUI plugins (R25).
function jsonSchemaToTsType(node: unknown, defs: Readonly<Record<string, unknown>>): string {
  const shape = records(node);
  const reference = shape["$ref"];
  if (typeof reference === "string") {
    const name = reference.split("/").at(-1);
    if (!name || !(name in defs)) throw new Error(`Missing $defs entry ${reference}`);
    return name;
  }
  if (Object.hasOwn(shape, "const")) return JSON.stringify(shape.const);
  const choices = shape.oneOf ?? shape.anyOf;
  if (Array.isArray(choices)) {
    return `(${choices.map((choice) => jsonSchemaToTsType(choice, defs)).join(" | ")})`;
  }
  if (Array.isArray(shape.enum)) {
    return `(${shape.enum.map((entry) => JSON.stringify(entry)).join(" | ")})`;
  }
  if (Array.isArray(shape.type)) {
    return `(${stringList(shape.type)
      .map((type) => jsonSchemaToTsType({ ...shape, type }, defs))
      .join(" | ")})`;
  }
  switch (shape.type) {
    case "null":
      return "null";
    case "boolean":
      return "boolean";
    case "integer":
    case "number":
      return "number";
    case "string":
      return "string";
    case "array":
      return `readonly (${jsonSchemaToTsType(shape.items, defs)})[]`;
    case "object": {
      const required = new Set(stringList(shape.required ?? []));
      const props = Object.entries(records(shape.properties ?? {})).map(([name, value]) => {
        const optional = required.has(name) ? "" : "?";
        return `readonly ${JSON.stringify(name)}${optional}: ${jsonSchemaToTsType(value, defs)}`;
      });
      return `{ ${props.join("; ")} }`;
    }
    default:
      return "unknown";
  }
}

function inlinePluginJsonSchema(node: unknown, defs: Readonly<Record<string, unknown>>): unknown {
  if (Array.isArray(node)) return node.map((item) => inlinePluginJsonSchema(item, defs));
  if (!isRecord(node)) return node;
  const reference = node["$ref"];
  if (typeof reference === "string") {
    const name = reference.split("/").at(-1);
    if (!name || !(name in defs)) throw new Error(`Missing $defs entry ${reference}`);
    return inlinePluginJsonSchema(defs[name], defs);
  }
  const out: Record<string, unknown> = {};
  for (const [key, value] of Object.entries(node)) {
    if (key === "$schema" || key === "$defs") continue;
    out[key] = inlinePluginJsonSchema(value, defs);
  }
  return out;
}

const router = source("router-success-schemas.json");
// Only the adopted session address is taken from the Router's inspect schema: it checks every
// target the client sends. The inspect result itself is the Gateway's own (`local-frames.json`).
const sessionTarget = definitionsReachableFrom(records(router.provider_session_inspect), "SessionRef");
const observe = records(router.events_observe);
const local = source("local-frames.json");

const routerItemDoc = routerReadSource("Item.schema.json");
const routerEventRecordDoc = routerReadSource("SessionEventRecord.schema.json");
const routerPageRequestDoc = routerReadSource("PageRequest.schema.json");
const routerPageResponseDoc = routerReadSource("PageResponse.schema.json");
const routerFollowFrameDoc = routerReadSource("FollowFrame.schema.json");
const routerInspectResponseDoc = routerReadSource("InspectResponse.schema.json");
const routerWaitingApprovalsDoc = routerReadSource("WaitingApprovalsResponse.schema.json");

const routerOpts = { useExactU64: false } as const;

const generated = [
  "// Generated by generate-contract.ts from the pinned Router v1-r4 read-slice and local Rust schemas.",
  "// Do not edit by hand; regenerate via `bun packages/agentstudio-gateway-client/scripts/generate-contract.ts --write`.",
  'import { Schema } from "#gateway/effect-runtime";',
  'import { exactU64 } from "#gateway/contract/exact-u64";',
  "const ExactU64 = exactU64;",
  definitionNames(routerItemDoc, "RouterItemDef", routerOpts),
  `export const RouterItem = ${schema(routerItemDoc, "RouterItemDef", routerOpts)};`,
  "export type RouterItem = typeof RouterItem.Type;",
  definitionNames(routerEventRecordDoc, "RouterEventDef", routerOpts),
  `export const RouterSessionEventRecord = ${schema(routerEventRecordDoc, "RouterEventDef", routerOpts)};`,
  definitionNames(routerPageRequestDoc, "RouterPageReqDef", routerOpts),
  `export const RouterPageRequest = ${schema(routerPageRequestDoc, "RouterPageReqDef", routerOpts)};`,
  definitionNames(routerPageResponseDoc, "RouterPageResDef", routerOpts),
  `export const RouterPageResponse = ${schema(routerPageResponseDoc, "RouterPageResDef", routerOpts)};`,
  definitionNames(routerFollowFrameDoc, "RouterFollowDef", routerOpts),
  `export const RouterFollowFrame = ${schema(routerFollowFrameDoc, "RouterFollowDef", routerOpts)};`,
  definitionNames(routerInspectResponseDoc, "RouterInspectResDef", routerOpts),
  `export const RouterInspectResponse = ${schema(routerInspectResponseDoc, "RouterInspectResDef", routerOpts)};`,
  definitionNames(routerWaitingApprovalsDoc, "RouterWaitingDef", routerOpts),
  `export const RouterWaitingApprovalsResponse = ${schema(routerWaitingApprovalsDoc, "RouterWaitingDef", routerOpts)};`,
  definitionNames(sessionTarget, "Target"),
  definitionNames(observe, "Observe"),
  definitionNames(local, "Local", {
    externalRefs: { Item: "RouterItem", FollowFrame: "RouterFollowFrame" },
    useExactU64: true,
  }),
  "export const InspectSession = LocalInspectResult;",
  `export const BoundedObservation = ${schema(observe, "Observe")};`,
  "export const SessionCreateArguments = LocalSessionCreateArguments;",
  "export const SessionCreateReply = LocalSessionCreateReply;",
  "export const SessionCapabilitiesArguments = LocalSessionCapabilitiesArguments;",
  "export const SessionCapabilitiesReply = LocalSessionCapabilitiesReply;",
  "export const SessionCapabilities = LocalSessionCapabilities;",
  "export const SessionSizeBounds = LocalSessionSizeBounds;",
  "export const SessionCreateTarget = LocalSessionCreateTarget;",
  "export const SessionFsFindArguments = LocalSessionFsFindArguments;",
  "export const SessionFsFindReply = LocalSessionFsFindReply;",
  "export const SessionFsEntry = LocalSessionFsEntry;",
  "export const SessionModel = LocalSessionModel;",
  "export const SessionListArguments = LocalSessionListArguments;",
  "export const SessionListReply = LocalSessionListReply;",
  "export const SessionRef = TargetSessionRef;",
  "export const EnvelopeRefusal = LocalEnvelopeRefusal;",
  "export const OrderedRecord = LocalOrderedRecord;",
  "export const ItemFrame = LocalItemFrame;",
  "export const SnapshotEndFrame = LocalSnapshotEndFrame;",
  "export const HeartbeatFrame = LocalHeartbeatFrame;",
  "export const GapFrame = LocalGapFrame;",
  "export const EndedFrame = LocalEndedFrame;",
  "export const LivePieceFrame = LocalLivePieceFrame;",
  "export const ProtocolErrorFrame = LocalProtocolErrorFrame;",
  "export const ReadPageArguments = LocalReadPageArguments;",
  "export const ReadPageReply = LocalReadPageReply;",
  "export const PageSelector = LocalPageSelector;",
  "export const SearchHitRef = LocalSearchHitRef;",
  "export const SearchArguments = LocalSearchArguments;",
  "export const SearchReply = LocalSearchReply;",
  "export const GatewayCounters = LocalGatewayCounters;",
  "export const PluginSearchRequest = LocalPluginSearchRequest;",
  "export const PluginHitContextRequest = LocalPluginHitContextRequest;",
  "export const PluginOpenHitRequest = LocalPluginOpenHitRequest;",
  "export const PluginLinkState = LocalPluginLinkState;",
  "export const PluginApprovalState = LocalPluginApprovalState;",
  "export const PluginStatusRequest = LocalPluginStatusRequest;",
  "export const PluginStatusResponse = LocalPluginStatusResponse;",
  "export const PluginInterruptRequest = LocalPluginInterruptRequest;",
  "export const PluginStaleEvent = LocalPluginStaleEvent;",
  "export const PluginWitnessBeginEvent = LocalPluginWitnessBeginEvent;",
  "export const PluginWitnessAckRequest = LocalPluginWitnessAckRequest;",
  "export const PluginWitnessAckResponse = LocalPluginWitnessAckResponse;",
  "export const PluginWitnessCheckEvent = LocalPluginWitnessCheckEvent;",
  "export const PluginWitnessAnswerRequest = LocalPluginWitnessAnswerRequest;",
  "export const PluginWitnessAnswerResponse = LocalPluginWitnessAnswerResponse;",
  "export const SessionFocusArguments = LocalSessionFocusArguments;",
  "export const SessionFocusResult = LocalSessionFocusResult;",
  "export const PluginFocusRequest = LocalPluginFocusRequest;",
  "export const PluginFocusResponse = LocalPluginFocusResponse;",
  "export const SessionCommandOutcome = LocalSessionCommandOutcome;",
  "export const SessionCommandResult = LocalSessionCommandResult;",
  "export const SessionApprovalsArguments = LocalSessionApprovalsArguments;",
  "export const SessionApprovalsReply = LocalSessionApprovalsReply;",
  "export const GatewayWaitingApproval = LocalGatewayWaitingApproval;",
  "export const GatewayQuestionField = LocalGatewayQuestionField;",
  "export const ApprovalDecideArguments = LocalApprovalDecideArguments;",
  "export const GatewayApprovalAnswer = LocalGatewayApprovalAnswer;",
  "export const ApprovalDecideReply = LocalApprovalDecideReply;",
].join("\n");

// Generate effect-free plugin RPC/event contract from Rust local-frames.json (R25).
const localDefs = records(local["$defs"] ?? {});
const pluginTypeNames = [
  "PluginLinkState",
  "PluginApprovalState",
  "PluginStatusRequest",
  "PluginStatusResponse",
  "PluginDrivingState",
  "PluginSessionDriving",
  "PluginInterruptRequest",
  "PluginInterruptResponse",
  "PluginStaleEvent",
  "PluginLoadKind",
  "PluginWitnessBeginEvent",
  "PluginWitnessAckRequest",
  "PluginWitnessAckResponse",
  "PluginWitnessCheckEvent",
  "PluginWitnessAnswerRequest",
  "PluginWitnessAnswerResponse",
  "PluginFocusRequest",
  "PluginFocusResponse",
  "DecimalPosition",
  "SessionPosition",
  "SearchHitRef",
  "SearchMatchedField",
  "HitMatch",
  "PluginSearchRequest",
  "PluginSearchHit",
  "PluginSearchOutcome",
  "PluginSearchResponse",
  "PluginHitContextRequest",
  "PluginContextRole",
  "PluginContextRow",
  "PluginHitContextOutcome",
  "PluginHitContextResponse",
  "PluginOpenHitRequest",
  "PluginOpenHitOutcome",
  "PluginOpenHitResponse",
  "PluginSearchOpenEvent",
] as const;

const pluginSchemas = Object.fromEntries(
  pluginTypeNames.map((name) => [name, inlinePluginJsonSchema(localDefs[name], localDefs)]),
);

const generatedPluginContract = [
  "// Generated from crates/agentstudio-gateway-contract/contract/local-frames.json by generate-contract.ts.",
  "// Effect-free portable contract for OpenCode TUI plugins (R25). Do not edit by hand.",
  "",
  ...pluginTypeNames.map((name) => `export type ${name} = ${jsonSchemaToTsType(localDefs[name], localDefs)};`),
  "",
  `export const pluginWireSchemas = ${JSON.stringify(pluginSchemas, null, 2)} as const;`,
  "",
  'export const SWITCHBOARD_PLUGIN_RPC_ID = "switchboard.stage1" as const;',
  "",
  "export const switchboardPluginRpcContract = {",
  "  id: SWITCHBOARD_PLUGIN_RPC_ID,",
  "  methods: {",
  "    status: {",
  "      input: pluginWireSchemas.PluginStatusRequest,",
  "      output: pluginWireSchemas.PluginStatusResponse,",
  "    },",
  "    witnessAck: {",
  "      input: pluginWireSchemas.PluginWitnessAckRequest,",
  "      output: pluginWireSchemas.PluginWitnessAckResponse,",
  "    },",
  "    witnessAnswer: {",
  "      input: pluginWireSchemas.PluginWitnessAnswerRequest,",
  "      output: pluginWireSchemas.PluginWitnessAnswerResponse,",
  "    },",
  "    focus: {",
  "      input: pluginWireSchemas.PluginFocusRequest,",
  "      output: pluginWireSchemas.PluginFocusResponse,",
  "    },",
  "    interrupt: {",
  "      input: pluginWireSchemas.PluginInterruptRequest,",
  "      output: pluginWireSchemas.PluginInterruptResponse,",
  "    },",
  "    search: {",
  "      input: pluginWireSchemas.PluginSearchRequest,",
  "      output: pluginWireSchemas.PluginSearchResponse,",
  "    },",
  "    hitContext: {",
  "      input: pluginWireSchemas.PluginHitContextRequest,",
  "      output: pluginWireSchemas.PluginHitContextResponse,",
  "    },",
  "    openHit: {",
  "      input: pluginWireSchemas.PluginOpenHitRequest,",
  "      output: pluginWireSchemas.PluginOpenHitResponse,",
  "    },",
  "  },",
  "  events: {",
  "    statusChanged: { schema: pluginWireSchemas.PluginStatusResponse },",
  "    stale: { schema: pluginWireSchemas.PluginStaleEvent },",
  "    witnessBegin: { schema: pluginWireSchemas.PluginWitnessBeginEvent },",
  "    witnessCheck: { schema: pluginWireSchemas.PluginWitnessCheckEvent },",
  "    searchOpen: { schema: pluginWireSchemas.PluginSearchOpenEvent },",
  "  },",
  "} as const;",
  "",
].join("\n");

const clientContractPath = join(import.meta.dirname, "../src/contract/generated-contract.ts");
const pluginContractPath = join(
  import.meta.dirname,
  "../../../apps/agentswitchboard-tui/src/plugins/generated-plugin-contract.ts",
);

if (process.argv.includes("--write")) {
  writeFileSync(clientContractPath, `${generated}\n`);
  writeFileSync(pluginContractPath, generatedPluginContract);
} else if (process.argv.includes("--check")) {
  const drifted: string[] = [];
  const actualClient = readFileSync(clientContractPath, "utf8");
  if (actualClient !== `${generated}\n`) {
    drifted.push(clientContractPath);
  }
  const actualPlugin = readFileSync(pluginContractPath, "utf8");
  if (actualPlugin !== generatedPluginContract) {
    drifted.push(pluginContractPath);
  }
  if (drifted.length > 0) {
    process.stderr.write(`Generated contract drift detected:\n${drifted.map((p) => `  - ${p}`).join("\n")}\n`);
    process.exit(1);
  }
  process.stdout.write("Generated contracts match schemas (client + plugin).\n");
} else {
  process.stdout.write(`${generated}\n`);
}
