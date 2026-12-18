#!/usr/bin/env bun
import assert from "node:assert/strict";
import { Effect } from "#gateway/effect-runtime";
import { createGatewayClient } from "#gateway/transport/gateway-client";
import { fixtureSessionId as sessionId, fixtureEndpoint as endpoint } from "#app/session/fixture-display";
import { createGatewayAttachment } from "#app/session/gateway-attachment";
import { createScreenDriving } from "#app/driving/session-driving-controller";
import { PromptEchoRows } from "#app/driving/prompt-echo-rows";
import { promptRequest, encodedRequestBytes } from "#app/driving/command-request-builders";
import { validatePromptParts } from "#app/driving/prompt-parts-validation";
import { checkPromptAgainstSizeBounds } from "#app/driving/agent-size-bounds";
import { signedRun, withFixture } from "./daily-fixture-run.ts";

const inline = 384 * 1024;
const now = (): number => 1_800_000_000_000;
const commandId = "01938a3e-7c2d-7a11-8b22-334455667742";
const file = (mime: string, bytes: number): { uri: string; name: string } => ({
  uri: "data:" + mime + ";base64," + Buffer.alloc(bytes, 97).toString("base64"),
  name: "probe." + mime.split("/")[1],
});

await signedRun("agent-size-bounds", async (run) => {
  await withFixture(run, "sizes", "daily", async (socket) => {
    const sent: number[] = [];
    const platformFetch = Object.assign(
      async (url: Parameters<typeof fetch>[0], init?: Parameters<typeof fetch>[1]): Promise<Response> => {
        const envelope = JSON.parse(String(init?.body));
        if (envelope.params.name === "session_command_submit")
          sent.push(Buffer.byteLength(JSON.stringify(envelope.params.arguments.request)));
        return fetch(url, init);
      },
      fetch,
    );
    const client = createGatewayClient({ kind: "unixSocket", socketPath: socket, platformFetch });
    const life = new AbortController();
    const reply = await Effect.runPromise(client.sessionCapabilities({ sessionId, endpoint }, life.signal));
    assert(reply.status === "ready" && reply.capabilities.sizeBounds);
    const cap = reply.capabilities,
      bounds = reply.capabilities.sizeBounds;
    assert.equal(bounds.measured, false);
    const port = createGatewayAttachment(client, endpoint);
    const driving = createScreenDriving({
      port: port.driving,
      now,
      echoRows: new PromptEchoRows(),
      trace: () => {},
      lifetime: life.signal,
      showNotice: () => {},
    });
    const samples: Record<string, unknown>[] = [];
    run.evidence.samples = samples;
    try {
      for (const [name, size, attachments] of [
        ["inline", inline, []],
        ["one-over", inline + 1, []],
        ["png-pdf", 0, [file("image/png", 256), file("application/pdf", 512)]],
        ["one-mib", 0, [file("image/png", 1048576)]],
        ["ceiling", 0, [file("image/png", 3_000_000)]],
      ] as const) {
        const rowId = "msg_" + name;
        const request = { commandId, delivery: "sendNow" as const, displayAlias: rowId, nowMs: now() };
        const text = size
          ? "x".repeat(size - encodedRequestBytes(promptRequest({ ...request, text: "" })))
          : "fixture probe";
        const start = performance.now(),
          rss = process.memoryUsage().rss;
        const content = validatePromptParts({ text, files: attachments }, cap);
        const encodedBytes = encodedRequestBytes(promptRequest({ ...request, text, parts: content.parts }));
        if (size) assert.equal(encodedBytes, size);
        assert(encodedBytes <= 4194304);
        assert.equal(
          checkPromptAgainstSizeBounds(
            { encodedBytes, partCount: content.parts.length, attachmentBytes: content.attachmentBytes },
            bounds,
          ),
          undefined,
        );
        const input = { sessionId, rowId, text, delivery: request.delivery, content, bounds };
        const before = sent.length;
        let answer = await driving.sendPrompt(input);
        const first = answer.kind;
        if (encodedBytes > inline) {
          assert.equal(answer.kind, "askBeforeLargeSend");
          assert.equal(sent.length, before);
          answer = await driving.sendPrompt(input);
        }
        assert.equal(answer.kind, "recorded");
        assert.deepEqual(sent.slice(before), [encodedBytes]);
        samples.push({
          name,
          encodedBytes,
          rawBytes: content.attachmentBytes,
          first,
          receipt: answer.receipt.toString(),
          elapsedMs: performance.now() - start,
          rssBefore: rss,
          rssAfter: process.memoryUsage().rss,
        });
      }
      const before = sent.length;
      for (const mime of ["image/avif", "image/svg+xml", "application/x-sh"]) {
        assert.throws(
          () => validatePromptParts({ text: "x", files: [file(mime, 4)] }, cap),
          /Unsupported attachment type/,
        );
      }
      assert.throws(() => validatePromptParts({ text: "x", files: [file("image/png", 3000001)] }, cap), /limit/);
      assert.match(
        checkPromptAgainstSizeBounds({ encodedBytes: 4194305, partCount: 1, attachmentBytes: 0 }, bounds) ?? "",
        /limit/,
      );
      const oversized = await driving.sendPrompt({
        sessionId,
        rowId: "msg_over",
        text: "x".repeat(4194304),
        delivery: "sendNow",
        bounds,
      });
      assert.equal(oversized.kind, "refused");
      assert.equal(sent.length, before);
      run.evidence.refusals = ["image/avif", "image/svg+xml", "application/x-sh", "3000001 raw", "over 4 MiB encoded"];
    } finally {
      life.abort();
    }
  });
});
