//! Route-level assertions for inputs that the stock composer cannot express (e.g. forged viewer URIs).
import assert from "node:assert/strict";
import { createGatewayClient } from "#gateway/transport/gateway-client";
import { createGatewayAttachment } from "#app/session/gateway-attachment";
import { fixtureEndpoint, fixtureSessionId } from "#app/session/fixture-display";
import { createOpenCodeShimWithController } from "#app/opencode/open-code-shim";
import { renderSessionGate } from "#app/opencode/render-session-gate";
import { OpenCodeStream } from "#app/opencode/open-code-stream";
import { syntheticOrigin } from "#app/launch/launch-transport";
import { createScreenDriving } from "#app/driving/session-driving-controller";
import { PromptEchoRows } from "#app/driving/prompt-echo-rows";

export async function dailyRouteProbes(socketPath: string, enabled: boolean): Promise<readonly string[]> {
  const tools: string[] = [];
  const client = createGatewayClient({
    kind: "unixSocket",
    socketPath,
    trace: (e) => {
      if (e.kind === "gateway-request") tools.push(e.tool);
    },
  });
  const port = createGatewayAttachment(client, fixtureEndpoint);
  const admission = await port.open(fixtureSessionId);
  assert(admission.kind === "attached");
  const { attachment } = admission;
  const reader = attachment.observations.getReader();
  const lifetime = new AbortController();
  try {
    const first = await reader.read();
    assert(!first.done && first.value.kind === "snapshot" && attachment.pageReader);
    const { session, cursor } = first.value.snapshot;
    const trace: Record<string, unknown>[] = [];
    const now = (): number => 1000;
    const events = new OpenCodeStream((event) => trace.push(event), { directory: session.workspace.directory });
    const gate = renderSessionGate({ events, trace: (e) => trace.push(e), now, witness: () => false })(
      session,
      cursor.epoch,
      attachment.pageReader,
    );
    const driving = createScreenDriving({
      port: port.driving,
      echoRows: new PromptEchoRows(),
      now,
      trace: (e) => trace.push(e),
      showNotice: (n, t) => events.showNotice(n, t),
      lifetime: lifetime.signal,
    });
    const shim = createOpenCodeShimWithController({
      attached: session,
      events,
      publicationGate: gate,
      driving,
      workspaceExt: port.workspaceExt,
      now,
      trace: (e) => trace.push(e),
      temporaryDirectory: "/fixture",
    });
    const request = async (path: string, body?: unknown): Promise<Response> =>
      shim.fetch(
        new Request(
          syntheticOrigin + "/api/" + path,
          body === undefined ? {} : { method: "POST", body: JSON.stringify(body) },
        ),
      );
    const prefix = "session/" + session.id + "/";
    const checked: string[] = [];
    try {
      const model = await (await request("model/default")).json();
      assert.equal(model.data.id, enabled ? "claude-sonnet-4" : "switchboard");
      const mark = tools.length;
      if (enabled) {
        assert.equal(
          (await request(prefix + "model", { model: { providerID: "switchboard", id: "gpt-5", variant: "high" } }))
            .status,
          204,
        );
        assert.equal((await request(prefix + "agent", { agent: "plan" })).status, 204);
        assert.equal((await (await request("model/default")).json()).data.id, "gpt-5");
        assert.equal(tools.length, mark);
        assert(!trace.some((row) => row.kind === "selection-event"));
        checked.push("shim-local pickers and model default");
      } else {
        assert.deepEqual(model.data.variants, []);
        assert.equal(
          (
            await request("session", {
              id: "ses_new",
              location: session.workspace.directory ? { directory: session.workspace.directory } : undefined,
            })
          ).status,
          400,
        );
        assert.equal(
          (await request(prefix + "prompt", { id: "msg_bad", text: "use skill", skills: [{ id: "code-review" }] }))
            .status,
          400,
        );
        for (let i = 0; i < 2; i++) assert.equal((await request("fs/find?query=src")).status, 400);
        assert.equal(
          trace.filter((e) => e.kind === "driving-notice" && String(e.message).includes("Remote file search")).length,
          1,
        );
        checked.push("no capability create, skills, variants and rate-limited search");
      }
      for (const name of ["not-advertised", "shell", ...(enabled ? [] : ["review-diff"])]) {
        assert.equal((await request(prefix + "command", { name, text: "probe" })).status, 400);
        checked.push("refused command " + name);
      }
      for (const uri of [
        "file:///private/viewer.png",
        "data:image/avif;base64,YQ==",
        "data:image/svg+xml;base64,YQ==",
      ]) {
        assert.equal(
          (await request(prefix + "prompt", { id: "msg_refusal", text: "reject", files: [{ uri }] })).status,
          400,
        );
        checked.push("refused " + uri.split(";")[0]);
      }
      assert.equal((await request(prefix + "compact", {})).status, 409);
      assert.equal((await request("experimental/session/" + session.id + "/export")).status, 400);
      assert(!tools.slice(mark).some((tool) => tool === "session_create" || tool === "session_command_submit"));
      if (!enabled) {
        const beforePrompt = tools.length;
        const body = { id: "msg_large_plain", text: "a".repeat(400_000) };
        const ask = await request(prefix + "prompt", body);
        assert.equal(ask.status, 409);
        const refusal = await ask.json();
        assert.equal(refusal._tag, "LargePrompt");
        assert.match(refusal.message, /in pieces.*Press Enter again/);
        assert.equal(tools.length, beforePrompt);

        // The OpenCode prompt route returns its admitted inbox row. The fixture accepts it directly.
        const confirmed = await request(prefix + "prompt", body);
        assert.equal(confirmed.status, 200);
        const { data } = await confirmed.json();
        assert.equal(data.id, body.id);
        assert.equal(data.sessionID, session.id);
        assert.equal(data.type, "user");
        assert.deepEqual(tools.slice(beforePrompt), ["session_command_submit"]);
        assert(trace.some((e) => e.kind === "prompt-recorded" && e.sessionId === session.id));
        checked.push("none-mode large plain-text ask-then-stage");
      }
      return checked;
    } finally {
      shim.dispose();
    }
  } finally {
    lifetime.abort();
    attachment.close();
    await reader.cancel().catch(() => {});
  }
}
