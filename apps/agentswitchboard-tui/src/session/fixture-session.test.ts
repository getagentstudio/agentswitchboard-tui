import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { createData } from "../../../../vendors/opencode/packages/client/src/solid/data.ts";
import { OpenCode, type SessionMessageInfo } from "#opencode-client";
import { Schema } from "#gateway/effect-runtime";
import { parseWireJson } from "#gateway/contract/exact-u64";
import { RouterItem } from "#gateway/contract/generated-contract";
import { SessionMessage } from "../../../../vendors/opencode/packages/schema/src/session-message.ts";
import { sessionTodos } from "../../../../vendors/opencode/packages/tui/src/util/todo.ts";
import { syntheticOrigin } from "#app/launch/launch-transport";
import { createOpenCodeShim } from "#app/opencode/open-code-shim";
import { OpenCodeStream } from "#app/opencode/open-code-stream";
import { SessionPublicationGate } from "#app/opencode/publication-gate";
import { FixtureSession } from "#app/session/fixture-session";
import { fixtureSessionId } from "#app/session/fixture-display";
import {
  NO_OUTPUT_FALLBACK,
  projectRouterItemsToOpenCodeMessages,
  stableMessageId,
} from "#app/session/item-mapping";
import type { SessionAttachment } from "#app/session/session-attachment";
import { SessionProjection } from "#app/session/session-projection";

async function openFixture(fixture: FixtureSession): Promise<SessionAttachment> {
  const result = await fixture.open(fixtureSessionId);
  if (result.kind !== "attached") throw new Error("Expected the selected fixture session");
  return result.attachment;
}

describe("fixture attachment", () => {
  test("atomically captures history and follows updates exactly once", async (): Promise<void> => {
    const fixture = new FixtureSession();
    fixture.appendNotice("Before cut");
    const attachment = await openFixture(fixture);
    const observations = attachment.observations.getReader();

    fixture.appendNotice("After cut");
    const initial = (await observations.read()).value;
    const update = (await observations.read()).value;
    if (initial?.kind !== "snapshot" || update?.kind !== "event") {
      throw new Error("Expected the complete snapshot before the next event");
    }
    const projection = new SessionProjection(initial.snapshot);
    expect(initial.snapshot.entries.map((entry): string => entry.text)).toEqual([
      "Fixture history before attachment",
      "Before cut",
    ]);
    expect(projection.apply(update.event).kind).toBe("accepted");
    expect(projection.apply(update.event).kind).toBe("duplicate");
    expect(projection.apply({ ...update.event, cursor: { epoch: 0n, sequence: 10n } }).kind).toBe(
      "duplicate",
    );
    if (update.event.kind !== "entry") {
      throw new Error(`expected entry event, got ${update.event.kind}`);
    }
    // Sparse strictly-increasing sequence in same epoch is accepted (R1/R4).
    expect(
      projection.apply({
        ...update.event,
        cursor: { epoch: 1n, sequence: 8n },
        entry: { ...update.event.entry, id: "msg_sparse_8", text: "Sparse update" },
      }).kind,
    ).toBe("accepted");
    // Epoch jump invalidates.
    expect(projection.apply({ ...update.event, cursor: { epoch: 2n, sequence: 1n } }).kind).toBe(
      "invalidated",
    );
    expect(projection.history().map((entry): string => entry.text)).toEqual([
      "Fixture history before attachment",
      "Before cut",
      "After cut",
      "Sparse update",
    ]);
    attachment.close();
    expect(await observations.read()).toEqual({ done: true, value: undefined });
  });

  test("terminates lag and refreshes the atomic cut under a new epoch", async (): Promise<void> => {
    const fixture = new FixtureSession(1);
    const lagging = await openFixture(fixture);
    fixture.appendNotice("Unconsumed before epoch reset");
    const lagged = lagging.observations.getReader();
    expect((await lagged.read()).value?.kind).toBe("snapshot");
    expect((await lagged.read()).value).toEqual({ kind: "gap", reason: "lag" });
    expect((await lagged.read()).done).toBe(true);

    const active = (await openFixture(fixture)).observations.getReader();
    await active.read();
    fixture.resetEpoch();
    expect((await active.read()).value).toEqual({ kind: "gap", reason: "epoch" });
    expect((await active.read()).done).toBe(true);

    const replacement = await openFixture(fixture);
    const recovered = replacement.observations.getReader();
    expect((await recovered.read()).value).toMatchObject({
      kind: "snapshot",
      snapshot: {
        cursor: { epoch: 2n, sequence: 1n },
        entries: [{ text: "Fixture history from replacement snapshot" }],
      },
    });
    fixture.disconnect();
    expect((await recovered.read()).value).toEqual({ kind: "ended", reason: "closed" });
    expect((await recovered.read()).done).toBe(true);
    expect(await fixture.open("ses_denied")).toEqual({ kind: "denied" });
  });
});

describe("V3: Router v1-r4 Item -> OpenCode 521ceac schema and part mapping", () => {
  const decodeOpenCodeMessage = Schema.decodeUnknownSync(SessionMessage.Info);

  test("maps all recorded 3-provider turns and validates every row against vendored OpenCode 521ceac schema", (): void => {
    const raw = JSON.parse(
      readFileSync(
        new URL(
          "../../../../crates/agentstudio-gateway-contract/contract/router-read-contract/recorded-turns.json",
          import.meta.url,
        ),
        "utf8",
      ),
    ) as { readonly turns: readonly { readonly item: unknown }[] };
    const items = raw.turns.map((turn) =>
      Schema.decodeUnknownSync(RouterItem, { onExcessProperty: "error" })(turn.item),
    );
    const messages = projectRouterItemsToOpenCodeMessages(items);

    // Every mapped message must validate cleanly against OpenCode 521ceac's real schema.
    for (const message of messages) {
      decodeOpenCodeMessage(message);
    }

    // Claude assistant group: thinking + shell + read(no output -> fallback) + message.
    const claudeAssistant = messages.find(
      (msg) => msg.type === "assistant" && msg.id === stableMessageId("grp_claude_1"),
    );
    expect(claudeAssistant?.type).toBe("assistant");
    if (claudeAssistant?.type === "assistant") {
      const shellPart = claudeAssistant.content.find(
        (part) => part.type === "tool" && part.name === "shell",
      );
      expect(shellPart?.type).toBe("tool");
      if (shellPart?.type === "tool" && shellPart.state.status === "completed") {
        expect(shellPart.state.input).toEqual({
          command: "cargo test -p agentstudio-gateway",
          workdir: "/work/agentswitchboard-tui",
        });
        expect(shellPart.state.content[0]).toEqual({
          type: "text",
          text: "test result: ok. 14 passed; 0 failed\nExit code: 0",
        });
      }
      const emptyReadPart = claudeAssistant.content.find(
        (part) => part.type === "tool" && part.name === "read",
      );
      expect(emptyReadPart?.type).toBe("tool");
      if (emptyReadPart?.type === "tool" && emptyReadPart.state.status === "completed") {
        expect(emptyReadPart.state.input).toEqual({ path: "README.md", offset: 1, limit: 25 });
        expect(emptyReadPart.state.content).toEqual([{ type: "text", text: NO_OUTPUT_FALLBACK }]);
      }
    }

    // Cursor assistant group: multi-file patch (both files with counts) + todowrite with in_progress.
    const cursorAssistant = messages.find(
      (msg) => msg.type === "assistant" && msg.id === stableMessageId("grp_cursor_1"),
    );
    expect(cursorAssistant?.type).toBe("assistant");
    if (cursorAssistant?.type === "assistant") {
      const patchPart = cursorAssistant.content.find(
        (part) => part.type === "tool" && part.name === "patch",
      );
      expect(patchPart?.type).toBe("tool");
      if (patchPart?.type === "tool" && patchPart.state.status === "completed") {
        const files = (patchPart.state.metadata as { readonly files?: readonly Record<string, unknown>[] } | undefined)?.files;
        expect(files).toHaveLength(2);
        expect(files?.[0]).toMatchObject({
          type: "update",
          relativePath: "src/alpha.ts",
          additions: 1,
          deletions: 1,
        });
        expect(files?.[1]).toMatchObject({
          type: "add",
          relativePath: "src/beta.ts",
          additions: 2,
          deletions: 0,
        });
      }
      // Verify real vendored OpenCode 521ceac `sessionTodos` reads our todowrite part with in_progress!
      const todos = sessionTodos([cursorAssistant]);
      expect(todos).toEqual([
        { content: "Verify patch diff rendering", status: "completed" },
        { content: "Confirm publication gate", status: "in_progress" },
        { content: "Run compiled PTY proof", status: "pending" },
      ]);
    }

    // Antigravity assistant group: subagent with child sessionID metadata + raw numeric tool input + other fallback.
    const agAssistant = messages.find(
      (msg) => msg.type === "assistant" && msg.id === stableMessageId("grp_antigravity_1"),
    );
    expect(agAssistant?.type).toBe("assistant");
    if (agAssistant?.type === "assistant") {
      const subagent = agAssistant.content.find(
        (part) => part.type === "tool" && part.name === "subagent",
      );
      expect(subagent?.type).toBe("tool");
      if (subagent?.type === "tool" && subagent.state.status === "completed") {
        expect(subagent.state.input).toMatchObject({ description: "Audit frame boundaries" });
        expect(subagent.state.metadata).toMatchObject({ sessionID: "ses_child_antigravity" });
      }
      const rawTool = agAssistant.content.find(
        (part) => part.type === "tool" && part.name === "custom_probe",
      );
      expect(rawTool?.type).toBe("tool");
      if (rawTool?.type === "tool" && rawTool.state.status === "completed") {
        expect(rawTool.state.input).toEqual({
          epoch: 7,
          sequence: 9007199254740991,
          afterSequence: 42,
        });
      }
      const otherRow = agAssistant.content.find(
        (part) => part.type === "text" && part.text.includes("future_provider_card"),
      );
      expect(otherRow).toBeDefined();
    }
  });

  test("maps all 53 official Router Item.fixtures.json examples cleanly through real shim + OpenCode 521ceac reducer and rejects empty completed tool content", async (): Promise<void> => {
    const raw = JSON.parse(
      readFileSync(
        new URL(
          "../../../../crates/agentstudio-gateway-contract/contract/router-read-contract/Item.fixtures.json",
          import.meta.url,
        ),
        "utf8",
      ),
    ) as { readonly examples: readonly { readonly name: string; readonly value: unknown }[] };
    expect(raw.examples.length).toBe(53);

    const precedingAssistant = Schema.decodeUnknownSync(RouterItem, { onExcessProperty: "error" })({
      id: "000_usage_host_msg",
      turn: "t_usage_host",
      order: "0",
      firstSeenAtMs: 1_700_000_000_000,
      body: {
        kind: "assistant",
        group: { id: "grp_usage_host", order: "0" },
        body: { kind: "message", text: { cut: false, text: "Usage carrier" } },
      },
    });

    const recordsForShim: {
      readonly sequence: bigint;
      readonly event: { readonly kind: "sessionItem"; readonly item: typeof RouterItem.Type };
    }[] = [];
    let projectedExamples = 0;
    let seq = 1n;

    for (const example of raw.examples) {
      const item = Schema.decodeUnknownSync(RouterItem, { onExcessProperty: "error" })(
        example.value,
      );
      if (item.body.kind === "session" && item.body.body.kind === "usage") {
        const projected = projectRouterItemsToOpenCodeMessages([precedingAssistant, item]);
        expect(projected.length).toBe(1);
        const carrier = projected[0];
        expect(carrier?.type).toBe("assistant");
        if (carrier?.type === "assistant") {
          decodeOpenCodeMessage(carrier);
          expect(carrier.cost !== undefined || carrier.tokens !== undefined).toBe(true);
        }
        projectedExamples += 1;
      } else {
        const projected = projectRouterItemsToOpenCodeMessages([item]);
        expect(projected.length).toBeGreaterThan(0);
        for (const message of projected) decodeOpenCodeMessage(message);
        projectedExamples += 1;
      }
      const uniqueOrder = seq.toString();
      const uniqueBody =
        item.body.kind === "assistant"
          ? { ...item.body, group: { id: `v3_grp_${example.name}`, order: uniqueOrder } }
          : item.body;
      recordsForShim.push({
        sequence: seq,
        event: {
          kind: "sessionItem",
          item: { ...item, id: `v3_${example.name}`, order: uniqueOrder, body: uniqueBody },
        },
      });
      seq += 1n;
    }
    expect(projectedExamples).toBe(53);
    const rawPatchExample = raw.examples.find((e) => e.name === "file-patch-and-move");
    const patchItem = Schema.decodeUnknownSync(RouterItem)(rawPatchExample?.value);
    if (patchItem.body.kind === "assistant" && patchItem.body.body.kind === "toolCall") {
      recordsForShim.push({
        sequence: seq,
        event: {
          kind: "sessionItem",
          item: {
            ...patchItem,
            id: "v3_file-patch-completed",
            order: seq.toString(),
            body: {
              ...patchItem.body,
              group: { id: "v3_grp_file-patch-completed", order: seq.toString() },
              body: { ...patchItem.body.body, call: { ...patchItem.body.body.call, state: { kind: "completed" } } },
            },
          },
        },
      });
      seq += 1n;
    }

    // Feed all 53 official variants through REAL OpenCode shim -> REAL OpenCode 521ceac `createData` reducer!
    const dir = "/v3-all-variants";
    const events = new OpenCodeStream((): void => {}, { directory: dir });
    const gate = new SessionPublicationGate({
      sessionId: "ses_v3",
      sessionTitle: "V3 All Variants",
      binding: { machineId: "local", consumerId: "v3-test", linkId: "unix", attachmentId: "att-v3", historyId: "epoch-1" },
      fallbackPauseMs: 0,
      pageReader: {
        async readPage() {
          return {
            target: { endpoint: { serviceId: "svc", endpointId: "ep" }, sessionId: "ses_v3" },
            epoch: 1n,
            asOfSequence: seq - 1n,
            items: recordsForShim,
            hasMore: false,
            oldestSequence: 1n,
            newestSequence: seq - 1n,
          };
        },
      },
      channel: { enabled: () => false, emitBegin: () => {}, emitCheck: () => {}, emitStale: () => {}, publishLiveEvent: () => {} },
    });
    const shimFetch = createOpenCodeShim({
      attached: { id: "ses_v3", title: "V3 All Variants", workspace: { directory: dir, projectId: "prj_v3", name: "v3" }, created: 1_700_000_000_000 },
      temporaryDirectory: "/tmp",
      publicationGate: gate,
      events,
      trace: (): void => {},
    });
    const api = OpenCode.make({
      baseUrl: syntheticOrigin,
      fetch: ((input: RequestInfo | URL, init?: RequestInit) =>
        shimFetch(new Request(input, init))) as typeof fetch,
    });
    const data = createData({
      api: () => api,
      directory: dir,
      initialMessageLimit: () => 200,
      event: { on: () => () => {}, listen: () => () => {} },
    });
    await data.session.message.sync("ses_v3");
    const stored: readonly SessionMessageInfo[] = [...data.session.message.list("ses_v3")];
    expect(stored.length).toBeGreaterThanOrEqual(50);
    const assistants = stored.filter((m) => m.type === "assistant");
    const allParts = assistants.flatMap((m) => m.content);
    const toolParts = allParts.filter((p) => p.type === "tool");
    const toolNames = new Set(toolParts.map((p) => p.name));
    expect(stored.some((m) => m.type === "user" && m.text.length > 0)).toBe(true);
    expect(stored.some((m) => m.type === "synthetic" && m.text.includes("Item omitted"))).toBe(true);
    expect(stored.some((m) => m.type === "synthetic" && m.description === "Setting changed")).toBe(true);
    expect(allParts.some((p) => p.type === "text" && p.text.includes("[truncated;"))).toBe(true);
    expect(allParts.some((p) => p.type === "reasoning" && p.text.length > 0)).toBe(true);
    expect(toolParts.some((p) => p.state.status === "streaming")).toBe(true);
    expect(toolParts.some((p) => p.state.status === "running")).toBe(true);
    expect(toolParts.some((p) => p.state.status === "error" && p.state.error.type === "tool_failed")).toBe(true);
    expect(toolParts.some((p) => p.state.status === "error" && p.state.error.type === "tool_declined")).toBe(true);
    for (const name of ["shell", "patch", "read", "grep", "glob", "websearch", "webfetch", "subagent", "todowrite"]) {
      expect(toolNames.has(name)).toBe(true);
    }
    expect(assistants.some((m) => m.cost !== undefined || m.tokens !== undefined)).toBe(true);

    // F7 concrete fixture-specific readback assertions in OpenCode's real Solid store:
    const shellMsg = assistants.find((m) => m.id === stableMessageId("v3_grp_shell-completed"));
    const shellPart = shellMsg?.content.find((p) => p.type === "tool" && p.name === "shell");
    expect(shellPart?.type === "tool" && shellPart.state.status === "completed").toBe(true);
    if (shellPart?.type === "tool" && shellPart.state.status === "completed") {
      expect(shellPart.state.input).toEqual({ command: "pwd", workdir: "/work" });
      expect(shellPart.state.content).toEqual([{ type: "text", text: "/work\nExit code: 0" }]);
    }
    const patchDone = assistants.find((m) => m.id === stableMessageId("v3_grp_file-patch-completed"))?.content.find((p) => p.type === "tool" && p.name === "patch");
    expect(patchDone?.type === "tool" && "metadata" in patchDone.state ? patchDone.state.metadata : undefined).toMatchObject({
      files: [
        { type: "update", relativePath: "notes.txt", patch: "-before\n+after", additions: 1, deletions: 1 },
        { type: "move", relativePath: "old.txt", movePath: "new.txt" },
      ],
    });
    const grepPart = assistants.find((m) => m.id === stableMessageId("v3_grp_search-file-contents"))?.content.find((p) => p.type === "tool" && p.name === "grep");
    expect(grepPart?.type === "tool" ? grepPart.state.input : undefined).toBe('{"pattern":"router"}');
    const subagentPart = assistants.find((m) => m.id === stableMessageId("v3_grp_sub-agent-with-child"))?.content.find((p) => p.type === "tool" && p.name === "subagent");
    expect(subagentPart?.type === "tool" ? subagentPart.state.input : undefined).toBe('{"description":"Read notes","agent":"subagent","prompt":"Read notes"}');
    const planMsg = assistants.find((m) => m.id === stableMessageId("v3_grp_ordered-plan"));
    expect(sessionTodos(planMsg ? [planMsg] : [])).toEqual([
      { content: "read", status: "completed" },
      { content: "edit", status: "in_progress" },
      { content: "check", status: "pending" },
    ]);

    // Negative control (V3): a wrong build emitting empty content for a completed tool fails OpenCode 521ceac's schema.
    expect(() =>
      decodeOpenCodeMessage({
        id: "msg_wrong_empty",
        type: "assistant",
        agent: "switchboard",
        model: { id: "switchboard", providerID: "switchboard" },
        time: { created: 1700000000000 },
        content: [{ type: "tool", id: "tool_empty", name: "shell", state: { status: "completed", input: { command: "true" }, content: [] }, time: { created: 1700000000000 } }],
      }),
    ).toThrow();
  });

  test("maps search (grep/glob/websearch), fetch, failed/declined tools, cut/unreported file diffs, and usage", (): void => {
    const items = [
      {
        id: "item_grep",
        turn: "t1",
        order: "1",
        firstSeenAtMs: 1700000000000,
        body: {
          kind: "assistant",
          group: { id: "grp_misc", order: "1" },
          body: {
            kind: "toolCall",
            call: {
              kind: "search",
              action: { kind: "search", over: "fileContents", query: "SessionSource" },
              locations: [{ path: { cut: false, text: "crates/" } }],
              state: { kind: "completed" },
            },
          },
        },
      },
      {
        id: "item_glob",
        turn: "t1",
        order: "2",
        firstSeenAtMs: 1700000000001,
        body: {
          kind: "assistant",
          group: { id: "grp_misc", order: "1" },
          body: {
            kind: "toolCall",
            call: {
              kind: "search",
              action: { kind: "search", over: "fileNames", query: "*.rs" },
              locations: [],
              state: { kind: "completed" },
            },
          },
        },
      },
      {
        id: "item_websearch",
        turn: "t1",
        order: "3",
        firstSeenAtMs: 1700000000002,
        body: {
          kind: "assistant",
          group: { id: "grp_misc", order: "1" },
          body: {
            kind: "toolCall",
            call: {
              kind: "search",
              action: { kind: "search", over: "web", query: "opencode tui" },
              locations: [],
              state: { kind: "completed" },
            },
          },
        },
      },
      {
        id: "item_fetch",
        turn: "t1",
        order: "4",
        firstSeenAtMs: 1700000000003,
        body: {
          kind: "assistant",
          group: { id: "grp_misc", order: "1" },
          body: {
            kind: "toolCall",
            call: {
              kind: "fetch",
              action: { kind: "fetch", url: "https://example.invalid/spec" },
              locations: [],
              state: { kind: "failed", exitCode: 1, message: { cut: false, text: "HTTP 502" } },
            },
          },
        },
      },
      {
        id: "item_declined",
        turn: "t1",
        order: "5",
        firstSeenAtMs: 1700000000004,
        body: {
          kind: "assistant",
          group: { id: "grp_misc", order: "1" },
          body: {
            kind: "toolCall",
            call: {
              kind: "execute",
              action: { kind: "shell", command: { cut: false, text: "rm -rf /tmp/x" } },
              locations: [],
              state: { kind: "declined", message: { cut: false, text: "Owner denied" } },
            },
          },
        },
      },
      {
        id: "item_cut_diff",
        turn: "t1",
        order: "6",
        firstSeenAtMs: 1700000000005,
        body: {
          kind: "assistant",
          group: { id: "grp_misc", order: "1" },
          body: {
            kind: "toolCall",
            call: {
              kind: "edit",
              action: {
                kind: "fileChange",
                changes: [
                  {
                    path: { cut: false, text: "big.bin" },
                    change: { kind: "changed" },
                    diff: { kind: "cut", bytes: "99999" },
                  },
                ],
              },
              locations: [],
              state: { kind: "completed" },
            },
          },
        },
      },
      {
        id: "item_usage",
        turn: "t1",
        order: "7",
        firstSeenAtMs: 1700000000006,
        body: {
          kind: "session",
          body: {
            kind: "usage",
            reading: {
              scope: "turn",
              metric: { kind: "inputTokens" },
              amount: { kind: "count", value: "420" },
            },
          },
        },
      },
    ].map((raw) => Schema.decodeUnknownSync(RouterItem, { onExcessProperty: "error" })(raw));

    const messages = projectRouterItemsToOpenCodeMessages(items);
    for (const msg of messages) decodeOpenCodeMessage(msg);
    const assistant = messages[0];
    expect(assistant?.type).toBe("assistant");
    if (assistant?.type === "assistant") {
      expect(assistant.tokens?.input).toBe(420);
      const names = assistant.content.map((part) => (part.type === "tool" ? part.name : part.type));
      expect(names).toEqual(["grep", "glob", "websearch", "webfetch", "shell", "patch"]);
      const failed = assistant.content[3];
      const declined = assistant.content[4];
      expect(failed?.type === "tool" && failed.state.status === "error").toBe(true);
      expect(declined?.type === "tool" && declined.state.status === "error").toBe(true);
    }
    // Cut diff produces a synthetic transcript line naming the file and cut size.
    const synth = messages[1];
    expect(synth?.type).toBe("synthetic");
    if (synth?.type === "synthetic") {
      expect(synth.text).toContain("big.bin");
      expect(synth.text).toContain("99999");
    }
  });

  test("F3 (R4 / V1): preserves 9007199254740993 end-to-end from parseWireJson through item-mapping into visible tool input", (): void => {
    const rawItemJson =
      '{"id":"item_f3_unsafe","turn":"t_f3","order":"1","firstSeenAtMs":1700000000000,"body":{"kind":"assistant","group":{"id":"grp_f3","order":"1"},"body":{"kind":"toolCall","call":{"kind":"other","sourceName":{"cut":false,"text":"id_lookup"},"action":{"kind":"other","input":{"kind":"value","value":{"recordId":9007199254740993,"nested":{"cursorId":9007199254740995}}}},"locations":[],"state":{"kind":"completed","output":{"cut":false,"text":"matched"}}}}}}';
    const parsed = parseWireJson(rawItemJson);
    const decoded = Schema.decodeUnknownSync(RouterItem, { onExcessProperty: "error" })(parsed);
    const messages = projectRouterItemsToOpenCodeMessages([decoded]);
    for (const msg of messages) decodeOpenCodeMessage(msg);
    const serialized = JSON.stringify(messages);
    expect(serialized).toContain("9007199254740993");
    expect(serialized).toContain("9007199254740995");
    expect(serialized).not.toContain("9007199254740992");
    expect(serialized).not.toContain("9007199254740996");
  });
});
