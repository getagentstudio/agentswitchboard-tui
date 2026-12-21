import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import {
  computeOwnedProjection,
  readStoreOwnedProjection,
} from "#app/plugins/canonical-projection";
import {
  attachStage1Plugin,
  attachStage1PluginWithHandle,
} from "#app/plugins/switchboard-stage1/plugin-logic";
import {
  formatApprovalStatusLine,
  formatLinkStatusLine,
} from "#app/plugins/switchboard-stage1/status-line-format";
import { stage1PluginSourceFiles } from "#app/plugins/plugin-materializer";

describe("Step 5: Effect-free Stage 1 OpenCode plugin (R24-R28, R53)", () => {
  test("plugin sources contain zero imports of host `effect` or `@opencode/plugin` (R25)", (): void => {
    // Every file the plugin loads, as the materializer and the compiled build ship it.
    expect(stage1PluginSourceFiles).toContain("switchboard-stage1/interrupt-key-layer.ts");
    for (const rel of stage1PluginSourceFiles) {
      const source = readFileSync(new URL(`./${rel}`, import.meta.url), "utf8");
      expect(source).not.toMatch(/from\s+["']effect["']/);
      expect(source).not.toMatch(/from\s+["']@opencode\/plugin["']/);
    }
  });

  test("R53 complete projection rejects reversed rows, extra rows, same-length wrong tool body, and unknown store parts", (): void => {
    const msgA = {
      id: "msg_a",
      type: "assistant",
      agent: "switchboard",
      model: { id: "switchboard", providerID: "switchboard" },
      time: { created: 1 },
      content: [
        {
          type: "tool",
          id: "t1",
          name: "shell",
          state: { status: "completed", input: { command: "ls" }, content: [{ type: "text", text: "ok!!" }] },
          time: { created: 1 },
        },
      ],
    };
    const msgB = { id: "msg_b", type: "user", time: { created: 2 }, text: "hello" };

    const baseline = computeOwnedProjection({
      messages: [msgA, msgB],
      more: false,
      status: "idle",
      pending: [],
      sessionInfo: { id: "ses_1", title: "Demo", revert: null },
      permissions: [],
      forms: [],
    });
    expect(baseline.ok).toBe(true);
    if (!baseline.ok) return;

    // Reversed order must yield a different digest.
    const reversed = computeOwnedProjection({
      messages: [msgB, msgA],
      more: false,
      status: "idle",
      pending: [],
      sessionInfo: { id: "ses_1", title: "Demo", revert: null },
      permissions: [],
      forms: [],
    });
    expect(reversed.ok && reversed.digest !== baseline.digest).toBe(true);

    // Extra row must yield a different digest.
    const extra = computeOwnedProjection({
      messages: [msgA, msgB, { id: "msg_extra", type: "synthetic", time: { created: 3 }, text: "x" }],
      more: false,
      status: "idle",
      pending: [],
      sessionInfo: { id: "ses_1", title: "Demo", revert: null },
      permissions: [],
      forms: [],
    });
    expect(extra.ok && extra.digest !== baseline.digest).toBe(true);

    // Same-length wrong tool body ("no!!" vs "ok!!") must yield a different digest.
    const sameLengthWrong = computeOwnedProjection({
      messages: [
        {
          ...msgA,
          content: [
            {
              ...msgA.content[0]!,
              state: { status: "completed", input: { command: "ls" }, content: [{ type: "text", text: "no!!" }] },
            },
          ],
        },
        msgB,
      ],
      more: false,
      status: "idle",
      pending: [],
      sessionInfo: { id: "ses_1", title: "Demo", revert: null },
      permissions: [],
      forms: [],
    });
    expect(sameLengthWrong.ok && sameLengthWrong.digest !== baseline.digest).toBe(true);

    // Unknown store message part fails closed (`ok: false`, never "yes").
    const unknownPart = computeOwnedProjection({
      messages: [{ id: "msg_u", type: "future_unknown_part", time: { created: 1 } }],
      more: false,
      status: "idle",
      pending: [],
      sessionInfo: { id: "ses_1", title: "Demo", revert: null },
      permissions: [],
      forms: [],
    });
    expect(unknownPart.ok).toBe(false);
  });

  test("R26/R28: link status and approvals status lines keep unavailable distinct from none", (): void => {
    expect(formatLinkStatusLine({ kind: "connected" })).toContain("connected");
    expect(formatLinkStatusLine({ kind: "reconnecting", asOfMs: 1_700_000_000_000 })).toContain(
      "reconnecting",
    );
    expect(formatLinkStatusLine({ kind: "catchingUp", asOfMs: 1_700_000_000_000 })).toContain(
      "catching up",
    );
    expect(
      formatLinkStatusLine({
        kind: "lost",
        reason: "other Mac unreachable",
        asOfMs: 1_700_000_000_000,
      }),
    ).toContain("other Mac unreachable");

    expect(formatApprovalStatusLine({ kind: "none" })).toBe("");
    expect(
      formatApprovalStatusLine({ kind: "unavailable", reason: "Central unreachable" }),
    ).toContain("unavailable");
    expect(
      formatApprovalStatusLine({
        kind: "waitingApproval",
        count: 1,
        message: "waiting for an approval; answer it in Central",
      }),
    ).toContain("waiting for an approval; answer it in Central");
  });

  test("R25/A30: registers global palette command opening our plugin page and declines older loads when A30 loading/more are missing", async (): Promise<void> => {
    const acks: Record<string, unknown>[] = [];
    const routes: string[] = [];
    const navigated: unknown[] = [];
    const listeners = new Map<string, (ev: { readonly data: unknown }) => void>();
    const layers: Record<string, unknown>[] = [];

    const dispose = attachStage1Plugin(
      {
        client: {
          rpc: () => ({
            status: async () => ({
              link: { kind: "connected" },
              approval: { kind: "unavailable", reason: "offline" },
              staleSessionIds: [],
            }),
            witnessAck: async (input) => {
              acks.push(input);
              return { recorded: true };
            },
            witnessAnswer: async () => ({ accepted: true }),
            search: () => Promise.reject(new Error("search is not part of this check")),
            hitContext: () => Promise.reject(new Error("search is not part of this check")),
            openHit: () => Promise.reject(new Error("search is not part of this check")),
          }),
        },
        data: {
          on: (event, fn) => {
            listeners.set(event, fn);
            return () => listeners.delete(event);
          },
          session: {
            message: {
              list: () => [],
              // Intentionally omit `loading` and `more` to test A30 fail-closed guard!
            },
            status: () => "idle",
            pending: { list: () => [] },
          },
        },
        keymap: {
          layer: (factory) => {
            layers.push(factory());
            return () => {};
          },
        },
        ui: {
          slot: () => () => {},
          router: {
            register: (page) => {
              routes.push(page.name);
              return () => {};
            },
            navigate: (dest) => {
              navigated.push(dest);
            },
          },
        },
      },
      {
        onStatus: () => {},
        onStaleAdded: () => {},
        onStaleCleared: () => {},
        watchLoadingEnd: () => {},
        renderFooter: () => null,
        renderSearchPage: () => null,
      },
    );

    // Global palette command opens our plugin "search" page.
    expect(routes).toEqual(["search"]);
    expect(layers[0]?.mode).toBe("global");
    const commands = layers[0]?.commands as readonly { readonly run: () => void }[];
    commands[0]?.run();
    expect(navigated).toEqual([{ type: "plugin", name: "search" }]);

    // A30 fail-closed: older-load begin is declined cleanly when loading()/more() are missing.
    listeners.get("rpc.switchboard.stage1.witnessBegin")?.({
      data: {
        groupId: "G1",
        kind: "older",
        sessionId: "ses_1",
        machineId: "m1",
        consumerId: "c1",
        linkId: "l1",
        attachmentId: "a1",
        historyId: "h1",
        generation: 1,
      },
    });
    await new Promise<void>((resolve) => setImmediate(resolve));
    expect(acks).toHaveLength(1);
    expect(acks[0]?.accepted).toBe(false);
    expect(acks[0]?.reason).toBe("a30-older-load-capabilities-missing");

    // Verify readStoreOwnedProjection works with store shape.
    const cap = readStoreOwnedProjection(
      {
        session: {
          get: () => ({ id: "ses_1", title: "T", revert: null }),
          message: { list: () => [], more: () => false },
          status: () => "idle",
          pending: { list: () => [] },
        },
      },
      "ses_1",
    );
    expect(cap.ok).toBe(true);
    dispose();
  });

  test("R39: a stale tab's reload runs only while the screen still shows it, not after a later switch left it", async (): Promise<void> => {
    // Arrange: the shim's answer to each focus is held until the test hands it out.
    const focusAnswers = new Map<string, (answer: { switchNumber: number; staleReload: boolean }) => void>();
    const synced: string[] = [];
    const handle = attachStage1PluginWithHandle(
      {
        client: {
          rpc: () => ({
            status: () => new Promise<never>(() => {}),
            witnessAck: async () => ({ recorded: true }),
            witnessAnswer: async () => ({ accepted: true }),
            focus: ({ sessionId }) =>
              new Promise((resolve) => {
                focusAnswers.set(sessionId, resolve);
              }),
            search: () => Promise.reject(new Error("search is not part of this check")),
            hitContext: () => Promise.reject(new Error("search is not part of this check")),
            openHit: () => Promise.reject(new Error("search is not part of this check")),
          }),
        },
        data: {
          on: () => () => {},
          session: {
            message: {
              list: () => [],
              sync: async (sessionId: string): Promise<void> => {
                synced.push(sessionId);
              },
            },
            status: () => "idle",
            pending: { list: () => [] },
          },
        },
        keymap: { layer: () => () => {} },
        ui: { slot: () => () => {}, router: { register: () => () => {}, navigate: () => {} } },
      },
      {
        onStatus: () => {},
        onStaleAdded: () => {},
        onStaleCleared: () => {},
        watchLoadingEnd: () => {},
        renderFooter: () => null,
        renderSearchPage: () => null,
      },
    );

    // Act: the screen shows B, then C before B's focus is answered; B's answer then says stale.
    const reportOfB = handle.reportScreenSession("ses_b");
    const reportOfC = handle.reportScreenSession("ses_c");
    focusAnswers.get("ses_c")?.({ switchNumber: 2, staleReload: true });
    await reportOfC;
    focusAnswers.get("ses_b")?.({ switchNumber: 1, staleReload: true });
    await reportOfB;

    // Assert: C, still on the screen, reloads; B, which the screen left, waits for its return.
    expect(synced).toEqual(["ses_c"]);
    handle.dispose();
  });
});
