import type { SessionInfo, AgentInfo, ModelInfo, ProviderInfo } from "#opencode-client";
import { Schema } from "#gateway/effect-runtime";
import type { GatewayTarget } from "#gateway/transport/gateway-frames";
import type { WorkspaceExt } from "#app/session/session-attachment";
import type { OpenCodeStream } from "#app/opencode/open-code-stream";
import type { SessionAliasMap } from "#app/opencode/shim-session-aliases";
import type { CompositionTrace } from "#app/launch/launch-transport";
import { refuse } from "#app/opencode/shim-plugin-rpc";
import { SAFE_CAPABILITY_NAME, safeCommand, type Capabilities } from "#app/driving/prompt-parts-validation";
import type { PromptSelection } from "#app/driving/command-request-builders";
export const switchboardModel = { id: "switchboard", providerID: "switchboard" };
const switchboardAgent = {
  id: "switchboard",
  name: "Switchboard",
  model: switchboardModel,
  request: { settings: {}, headers: {}, body: {} },
  mode: "primary",
  hidden: false,
  permissions: [],
} satisfies AgentInfo;
const switchboardCatalog = [
  {
    ...switchboardModel,
    modelID: switchboardModel.id,
    name: "Switchboard model",
    status: "active",
    enabled: true,
    capabilities: { tools: false, input: ["text"], output: ["text"] },
    limit: { context: 4096, output: 1024 },
    time: { released: 1_700_000_000_000 },
    variants: [],
    cost: [],
  },
] satisfies ModelInfo[];
const switchboardProviders = [
  {
    id: switchboardModel.providerID,
    name: "Switchboard Gateway",
    activation: "enabled",
    package: "switchboard",
  },
] satisfies ProviderInfo[];

const modelRef = Schema.Struct({
  id: Schema.String,
  providerID: Schema.String,
  variant: Schema.optionalKey(Schema.String),
});
const creation = Schema.Struct({
  id: Schema.String,
  location: Schema.optionalKey(
    Schema.Struct({ directory: Schema.String, workspaceID: Schema.optionalKey(Schema.String) }),
  ),
  agent: Schema.optionalKey(Schema.String),
  model: Schema.optionalKey(modelRef),
  title: Schema.optionalKey(Schema.String),
});
export type OpenCreatedSession = (target: GatewayTarget, screenId: string) => Promise<SessionInfo | undefined>;
interface DailyOptions {
  readonly sessions: Map<string, SessionInfo>;
  readonly aliases: SessionAliasMap;
  readonly workspace?: WorkspaceExt;
  readonly openCreatedSession?: OpenCreatedSession;
  readonly events: OpenCodeStream;
  readonly defaultDirectory: string;
  readonly now: () => number;
  readonly trace: CompositionTrace;
  readonly countRefusal: () => void;
  readonly created: (id: string, signal: AbortSignal) => Promise<void>;
}

function catalog(cap?: Capabilities): ModelInfo[] {
  if (!cap?.models.length) return switchboardCatalog;
  return cap.models.map((model) => ({
    ...switchboardCatalog[0],
    id: model.id,
    modelID: model.id,
    name: model.id,
    capabilities: {
      tools: false,
      input: cap.supportsAttachments ? ["text", "image", "pdf"] : ["text"],
      output: ["text"],
    },
    variants: cap.supportsEffortInPrompt ? model.efforts.map((id) => ({ id })) : [],
  }));
}

function sanitized(cap: Capabilities): Capabilities {
  return {
    ...cap,
    models: cap.models
      .filter((m) => SAFE_CAPABILITY_NAME.test(m.id))
      .map((m) => ({ ...m, efforts: m.efforts.filter((e) => SAFE_CAPABILITY_NAME.test(e)) })),
    modes: cap.modes.filter((mode) => SAFE_CAPABILITY_NAME.test(mode)),
    skills:
      cap.supportsSkills && cap.supportsStructuredStaging
        ? cap.skills.filter((name) => SAFE_CAPABILITY_NAME.test(name))
        : [],
    commands: cap.supportsSlashCommands ? cap.commands.filter(safeCommand) : [],
  };
}

export class DailyRoutes {
  private readonly loaded = new Map<string, Capabilities | undefined>();
  private readonly pending = new Map<string, Promise<void>>();
  private readonly opening = new Map<string, Promise<SessionInfo | undefined>>();
  private readonly warned = new Set<string>();
  private readonly lifetime = new AbortController();
  constructor(private readonly options: DailyOptions) {
    options.workspace?.useAliases?.(options.aliases);
  }
  close(): void {
    this.lifetime.abort();
  }
  load(id: string): Promise<void> {
    const { workspace, events, sessions, now } = this.options;
    if (!workspace || this.loaded.has(id)) return Promise.resolve();
    const pending = this.pending.get(id);
    if (pending) return pending;
    const directory = sessions.get(id)?.location.directory;
    if (!directory) return Promise.resolve();
    const reading = workspace
      .capabilities(id, this.lifetime.signal)
      .then((reply) => (reply.status === "ready" ? sanitized(reply.capabilities) : undefined))
      .catch(() => undefined)
      .then((cap) => {
        if (this.lifetime.signal.aborted) return;
        this.loaded.set(id, cap);
        const info = sessions.get(id);
        if (info && cap) {
          const model = cap.models.find((m) => m.id === cap.currentModel) ?? cap.models[0];
          const agent = cap.modes.find((mode) => mode === cap.currentMode) ?? cap.modes[0];
          sessions.set(id, {
            ...info,
            agent: agent ?? info.agent,
            model: model ? { id: model.id, providerID: "switchboard" } : info.model,
          });
        }
        this.pending.delete(id);
        events.publishCatalogUpdated(directory, now());
      });
    this.pending.set(id, reading);
    return reading;
  }
  private async resolve(directory: string): Promise<{ id: string; cap: Capabilities } | undefined> {
    const ids = [...this.options.sessions.values()]
      .filter((row) => row.location.directory === directory)
      .map((row) => row.id);
    if (!ids.some((id) => this.loaded.has(id))) await Promise.all(ids.map((id) => this.pending.get(id)));
    const ready = ids.filter((id) => this.loaded.has(id));
    const id = ready[0];
    if (!id) return undefined;
    const cap = this.loaded.get(id);
    if (!cap || ready.some((key) => JSON.stringify(this.loaded.get(key)) !== JSON.stringify(cap))) return undefined;
    return { id, cap };
  }
  capabilities(id: string): Capabilities | undefined {
    return this.loaded.get(id);
  }
  selection(id: string): PromptSelection {
    const info = this.options.sessions.get(id);
    return {
      modelId: info?.model?.id === "switchboard" ? undefined : info?.model?.id,
      modeId: info?.agent === "switchboard" ? undefined : info?.agent,
      variant: info?.model?.variant,
      supportsEffortInPrompt: this.loaded.get(id)?.supportsEffortInPrompt,
    };
  }
  chooseAgent(id: string, agent: string): boolean {
    const session = this.options.sessions.get(id);
    const modes = this.loaded.get(id)?.modes;
    if (!session || !(modes?.length ? modes.includes(agent) : agent === "switchboard")) return false;
    this.options.sessions.set(id, { ...session, agent });
    return true;
  }
  chooseModel(id: string, model: typeof modelRef.Type): boolean {
    const session = this.options.sessions.get(id);
    const match = catalog(this.loaded.get(id)).find((m) => m.id === model.id && m.providerID === model.providerID);
    if (
      !session ||
      !match ||
      (model.variant && model.variant !== "default" && !match.variants.some((v) => v.id === model.variant))
    )
      return false;
    this.options.sessions.set(id, { ...session, model });
    return true;
  }
  async get(path: string, query: URLSearchParams, signal: AbortSignal): Promise<Response> {
    const directory = query.get("location[directory]") ?? this.options.defaultDirectory;
    const workspaceID = query.get("location[workspaceID]");
    const location = { directory, ...(workspaceID === null ? {} : { workspaceID }) };
    const source = await this.resolve(directory);
    const cap = source?.cap;
    const models = catalog(cap);
    const active = source ? this.options.sessions.get(source.id)?.model?.id : undefined;
    const current = models.find((model) => model.id === active) ?? models[0];
    const answer = (data: unknown): Response => Response.json({ location, data });
    switch (path) {
      case "/api/provider":
        return answer(switchboardProviders);
      case "/api/model":
        return answer(models);
      case "/api/model/default":
        this.options.trace({ kind: "model-default", directory, model: current?.id ?? "" });
        return answer(current ?? null);
      case "/api/agent":
        return answer(
          cap?.modes.length
            ? cap.modes.map((id) => ({
                ...switchboardAgent,
                id,
                name: id,
                model: { id: current.id, providerID: "switchboard" },
              }))
            : [switchboardAgent],
        );
      case "/api/command":
        return answer(cap?.commands.map((name) => ({ name })) ?? []);
      case "/api/skill":
        return answer(
          cap?.skills.map((name) => ({ name, id: name, path: cap.remoteWorkingDirectory, content: "" })) ?? [],
        );
      case "/api/fs/find": {
        const type = query.get("type"),
          limit = Number(query.get("limit") ?? 20),
          words = query.get("query") ?? "";
        if (
          source &&
          cap?.supportsFileSearch &&
          this.options.workspace &&
          (!type || type === "file" || type === "directory") &&
          Number.isInteger(limit) &&
          limit >= 1 &&
          limit <= 100
        ) {
          const result = await this.options.workspace
            .fsFind(
              source.id,
              { query: words, limit, ...(type === "file" || type === "directory" ? { entryType: type } : {}) },
              signal,
            )
            .catch(() => undefined);
          if (result?.status === "ready") {
            this.options.trace({
              kind: "remote-files",
              directory,
              remoteDirectory: cap.remoteWorkingDirectory,
              count: result.entries.length,
            });
            return Response.json({
              location: { directory: cap.remoteWorkingDirectory },
              data: result.entries.map(({ path, entryType }) => ({ path, type: entryType })),
            });
          }
        }
        const key =
          [...this.options.sessions.values()].find((row) => row.location.directory === directory)?.id ?? directory;
        const message = "Remote file search unavailable for this session";
        if (!this.warned.has(key)) {
          this.warned.add(key);
          this.warn(message);
        }
        return refuse(400, "BadRequest", message);
      }
      default:
        return refuse(404, "NotFound", "Unknown catalog");
    }
  }
  private warn(message: string): void {
    this.options.events.showNotice(
      { title: "Refused on this screen", message, variant: "warning" },
      this.options.now(),
    );
  }
  async create(request: Request): Promise<Response> {
    const fail = (message: string): Response => {
      this.options.countRefusal();
      this.warn(message);
      return refuse(400, "BadRequest", message);
    };
    let input: typeof creation.Type;
    try {
      input = Schema.decodeUnknownSync(creation, { onExcessProperty: "error" })(await request.json());
    } catch {
      return fail("Invalid new session request. Permissions and parent sessions are not accepted.");
    }
    const { id, agent, model } = input;
    const { aliases, sessions, workspace, openCreatedSession } = this.options;
    if (!/^ses_[A-Za-z0-9_-]+$/.test(id) || (sessions.has(id) && !aliases.targetFor(id)))
      return fail("Invalid new session identity");
    const source = await this.resolve(input.location?.directory ?? this.options.defaultDirectory);
    const cap = source?.cap,
      target = cap?.createTarget;
    if (
      !source ||
      !workspace ||
      !openCreatedSession ||
      !cap?.supportsCreate ||
      !target ||
      !target.defaultWorkingDirectory.startsWith("/") ||
      target.defaultWorkingDirectory === "/" ||
      target.defaultWorkingDirectory.includes("\0") ||
      target.defaultWorkingDirectory.split("/").includes("..")
    )
      return fail("Select an attached session that supports creating sessions");
    const selected = model && cap.models.find((item) => item.id === model.id);
    if (
      (agent && agent !== "switchboard" && !cap.modes.includes(agent)) ||
      (model && (model.providerID !== "switchboard" || !selected))
    )
      return fail("Unknown model or agent for this location");
    const effort = model?.variant === "default" ? undefined : model?.variant;
    if (effort && (!cap.supportsEffortInPrompt || !selected?.efforts.includes(effort)))
      return fail("Unsupported model effort");
    const operationId = aliases.operationIdForClient(id);
    const result = await workspace
      .createSession(
        {
          operationId,
          endpoint: target.endpoint,
          targetMachineId: target.targetMachineId,
          ...(target.workspaceId ? { workspaceId: target.workspaceId } : {}),
          workingDirectory: target.defaultWorkingDirectory,
          agentProgram: target.agentProgram,
          access: target.defaultAccess,
          mode: agent && agent !== "switchboard" ? agent : target.defaultMode,
          ...(model ? { model: model.id } : {}),
          ...(effort ? { effort } : {}),
          delegate: false,
          workRoots: [],
        },
        request.signal,
      )
      .catch(() => undefined);
    if (!result) return fail("The create outcome is unknown. Check the session list before starting again.");
    if (result.status === "refused") return fail("Session creation refused: " + result.reason);
    if (sessions.has(result.target.sessionId) && result.target.sessionId !== id)
      return fail("Created session conflicts with an existing session");
    try {
      aliases.bind(id, result.target);
    } catch {
      return fail("Conflicting session identity");
    }
    const open = async (): Promise<SessionInfo | undefined> => {
      const opened = await openCreatedSession(result.target, id);
      if (!opened || opened.id !== id) return undefined;
      await this.load(id);
      if (agent && agent !== "switchboard") this.chooseAgent(id, agent);
      if (model) this.chooseModel(id, model);
      await this.options.created(id, request.signal);
      this.options.trace({ kind: "daily-created", sessionId: id, parent: source.id, operationId });
      return sessions.get(id);
    };
    let pending = this.opening.get(id);
    if (!pending && !sessions.has(id)) {
      pending = open()
        .catch(() => undefined)
        .finally(() => this.opening.delete(id));
      this.opening.set(id, pending);
    }
    const info = pending ? await pending : sessions.get(id);
    return info
      ? Response.json({ data: info })
      : fail("Session created but could not be opened. Check the session list.");
  }
}
