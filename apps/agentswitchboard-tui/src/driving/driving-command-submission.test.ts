import { test, expect } from "bun:test";
import { promptRequest, slashCommandRequest } from "#app/driving/command-request-builders";
import { SessionDrivingController } from "#app/driving/session-driving-controller";
import { PromptEchoRows } from "#app/driving/prompt-echo-rows";
import type { RouterCommandRequest } from "#gateway/transport/gateway-client";

test("plain text preserves the old request and effort needs an explicit non-default variant", () => {
  const base = { commandId: "id", text: "hello", displayAlias: "row", delivery: "sendNow", nowMs: 0 } as const;
  expect(JSON.stringify(promptRequest(base))).toBe(
    '{"requestId":"id","displayAlias":"row","expiresAtMs":60000,"action":{"kind":"autoPrompt","parts":[{"kind":"text","text":"hello"}],"settings":{}}}',
  );
  for (const [allowed, variant, expected] of [
    [false, "high", {}],
    [true, "default", {}],
    [true, "high", { effort: "high" }],
  ] as const) {
    const selection = { modelId: "sonnet", modeId: "code", supportsEffortInPrompt: allowed, variant };
    const settings = { model: "sonnet", mode: "code", ...expected };
    expect(promptRequest({ ...base, selection }).action.settings).toEqual(settings);
    expect(slashCommandRequest({ ...base, name: "review", selection }).action).toMatchObject({ settings });
  }
});

function recordingController(sent: RouterCommandRequest[]): SessionDrivingController {
  return new SessionDrivingController({
    port: {
      submit: async (_, req) => {
        sent.push(req);
        return { commandId: req.requestId, outcome: { kind: "onRecord", receipt: 1n } };
      },
      status: async () => {
        throw new Error("no status");
      },
      interrupt: async () => {
        throw new Error("no stop");
      },
    },
    echoRows: new PromptEchoRows(),
    lifetime: new AbortController().signal,
    clock: { now: () => 1000, callBoundPassed: () => new Promise(() => {}) },
    randomBytes: (n) => new Uint8Array(n),
    trace: () => {},
    notify: () => {},
  });
}

test("plain text without bounds asks once, while explicit and structured limits still apply", async () => {
  const sent: RouterCommandRequest[] = [];
  const driving = recordingController(sent);
  const text = "a".repeat(400_000);
  const input = {
    sessionId: "s",
    rowId: "msg_large",
    delivery: "sendNow",
    text,
    content: { parts: [{ kind: "text", text }], attachmentBytes: 0 },
    bounds: undefined,
  } as const;

  const first = await driving.sendPrompt(input);
  expect(first.kind).toBe("askBeforeLargeSend");
  expect(sent).toHaveLength(0);
  const confirmed = await driving.sendPrompt(input);
  expect(confirmed).toMatchObject({ kind: "recorded", receipt: 1n });
  expect(sent).toHaveLength(1);
  expect(sent[0].action).toEqual({ kind: "autoPrompt", parts: input.content.parts, settings: {} });
  expect(first).toEqual({ kind: "askBeforeLargeSend", encodedBytes: Buffer.byteLength(JSON.stringify(sent[0])) });

  const structured = await driving.sendPrompt({
    ...input,
    content: { parts: [...input.content.parts, { kind: "skill", name: "review" }], attachmentBytes: 0 },
  });
  const limited = await driving.sendPrompt({
    ...input,
    bounds: { maxPromptBytes: 393216, maxAttachmentBytes: 0, maxParts: 8, allowedMediaTypes: [], measured: true },
  });
  for (const answer of [structured, limited]) {
    expect(answer).toMatchObject({ kind: "refused", reason: expect.stringContaining("393216 byte limit") });
  }
  const over = "x".repeat(4 * 1024 * 1024);
  const oversized = await driving.sendPrompt({
    ...input,
    text: over,
    content: { parts: [{ kind: "text", text: over }], attachmentBytes: 0 },
  });
  expect(oversized).toMatchObject({ kind: "refused", reason: expect.stringContaining("4.0 MiB") });
  expect(sent).toHaveLength(1);
});

test("confirming a large prompt binds the selection, content and delivery but permits a new optimistic row", async () => {
  const sent: RouterCommandRequest[] = [];
  const driving = recordingController(sent);
  const base = {
    sessionId: "s",
    rowId: "a",
    text: "x",
    delivery: "sendNow",
    bounds: {
      maxParts: 8,
      maxPromptBytes: 4194304,
      maxAttachmentBytes: 3000000,
      measured: false,
      allowedMediaTypes: ["image/png"],
    },
  } as const;
  const content = (byte: number) => ({
    attachmentBytes: 300000,
    parts: [
      { kind: "text", text: "x" },
      {
        kind: "inlineAttachment",
        mediaType: "image/png",
        name: "x",
        data: Buffer.alloc(300000, byte).toString("base64"),
      },
    ] as const,
  });
  const first = { ...base, content: content(1) };
  const next = { ...base, content: content(2) };
  const selected = { ...next, selection: { modelId: "m" } };
  const queue = { ...selected, delivery: "queue" } as const;
  for (const input of [first, next, selected, queue])
    expect((await driving.sendPrompt(input)).kind).toBe("askBeforeLargeSend");
  expect(sent).toHaveLength(0);
  expect((await driving.sendPrompt({ ...queue, rowId: "b" })).kind).toBe("recorded");
  expect(sent).toHaveLength(1);
});
