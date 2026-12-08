import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { Schema } from "#gateway/effect-runtime";
import { parseWireJson } from "#gateway/contract/exact-u64";
import { RouterItem } from "#gateway/contract/generated-contract";
import { SessionMessage } from "../../../../vendors/opencode/packages/schema/src/session-message.ts";
import { sessionTodos } from "../../../../vendors/opencode/packages/tui/src/util/todo.ts";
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

  test("maps all 53 official Router Item.fixtures.json examples cleanly and rejects empty completed tool content in OpenCode schema", (): void => {
    const raw = JSON.parse(
      readFileSync(
        new URL(
          "../../../../crates/agentstudio-gateway-contract/contract/router-read-contract/Item.fixtures.json",
          import.meta.url,
        ),
        "utf8",
      ),
    ) as { readonly examples: readonly { readonly name: string; readonly value: unknown }[] };
    for (const example of raw.examples) {
      const item = Schema.decodeUnknownSync(RouterItem, { onExcessProperty: "error" })(
        example.value,
      );
      const projected = projectRouterItemsToOpenCodeMessages([item]);
      for (const message of projected) {
        decodeOpenCodeMessage(message);
      }
    }

    // Negative control (V3): a wrong build emitting empty content for a completed tool fails OpenCode 521ceac's schema.
    expect(() =>
      decodeOpenCodeMessage({
        id: "msg_wrong_empty",
        type: "assistant",
        agent: "switchboard",
        model: { id: "switchboard", providerID: "switchboard" },
        time: { created: 1700000000000 },
        content: [
          {
            type: "tool",
            id: "tool_empty",
            name: "shell",
            state: { status: "completed", input: { command: "true" }, content: [] },
            time: { created: 1700000000000 },
          },
        ],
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
