import { afterEach, beforeAll, describe, expect, test } from "bun:test";
import { join } from "node:path";
import { Effect } from "#gateway/effect-runtime";
import { createGatewayClient } from "#gateway/transport/gateway-client";
import { syntheticOrigin } from "#app/launch/launch-transport";
import {
  buildGateway,
  countLines,
  gatewayTarget,
  repoRoot,
  startGateway,
  until,
  userItem,
  type RunningGateway,
} from "./real-gateway.ts";
import { composeScreen, type ScreenComposition } from "./screen-composition.ts";

/**
 * `R51` / `V17` over the real signed Gateway (`--fixture-socket --approvals-fixture`, whose
 * seeded requests stand in for Central's list), the real Gateway client and the shim: approvals
 * allowed and rejected, a question answered and declined, and a second client on the same
 * socket answering first.
 */

const NOT_VERIFIED = "01938a3e-7c2d-7a11-8b22-3344556678a1";
const KEPT_SETTING = "01938a3e-7c2d-7a11-8b22-3344556678a2";
const QUESTION = "01938a3e-7c2d-7a11-8b22-3344556678a3";
const SECOND_CLIENT_OPERATION = "01938a3e-7c2d-7d11-8b22-33445566790f";
const platformFetch = globalThis.fetch;

interface ShimEvent {
  readonly type: string;
  readonly data: Record<string, unknown>;
}

let gateway: RunningGateway | undefined;
let screen: ScreenComposition | undefined;
const streams: AbortController[] = [];

afterEach(async () => {
  for (const stream of streams.splice(0)) stream.abort();
  await screen?.close();
  await gateway?.stop();
  screen = undefined;
  gateway = undefined;
});

/** The real Gateway binary, signed before it is launched directly (AGENTS.md). */
function signedGateway(): void {
  const binary = buildGateway();
  const signer = join(repoRoot, "scripts/tooling/cargo_debug_signing_runner.sh");
  const signed = Bun.spawnSync([signer, "--sign-only", binary], { cwd: repoRoot });
  if (signed.exitCode !== 0) throw new Error(`Gateway signing failed: ${signed.stderr.toString()}`);
}

beforeAll(signedGateway, 600_000);

async function openScreen(): Promise<{ readonly events: ShimEvent[] }> {
  gateway = await startGateway({ items: [userItem("u1", 1, "please run the tests")] }, ["--approvals-fixture"]);
  screen = await composeScreen(gateway, { approvals: true });
  const abort = new AbortController();
  streams.push(abort);
  const body = screen.events.open(abort.signal).body;
  if (!body) throw new Error("The screen's stream has no body");
  const events: ShimEvent[] = [];
  void (async (): Promise<void> => {
    const decoder = new TextDecoder();
    let buffered = "";
    for await (const chunk of body) {
      buffered += decoder.decode(chunk, { stream: true });
      const frames = buffered.split("\n\n");
      buffered = frames.pop() ?? "";
      for (const frame of frames) {
        if (frame.startsWith("data: ")) events.push(JSON.parse(frame.slice("data: ".length)) as ShimEvent);
      }
    }
  })().catch(() => {});
  return { events };
}

const session = `/api/session/${gatewayTarget.sessionId}`;

async function listOf(path: "permission" | "form"): Promise<Record<string, unknown>[]> {
  const response = await fetch(`${syntheticOrigin}${session}/${path}`);
  expect(response.status).toBe(200);
  return ((await response.json()) as { readonly data: Record<string, unknown>[] }).data;
}

function post(path: string, body: unknown, method = "POST"): Promise<Response> {
  return fetch(`${syntheticOrigin}${session}/${path}`, {
    method,
    headers: { "content-type": "application/json" },
    ...(method === "POST" ? { body: JSON.stringify(body) } : {}),
  });
}

function secondClient() {
  if (!gateway) throw new Error("no gateway");
  return createGatewayClient({ socketPath: gateway.socket, platformFetch });
}

describe("approvals and questions through Central over the real Gateway (R51, V17)", () => {
  test("Allow once and Reject are sent as the person, and only those two are offered (no save, no Always)", async () => {
    // Arrange
    const { events } = await openScreen();

    // Act
    const shown = await listOf("permission");
    const allowed = await post(`permission/${NOT_VERIFIED}/reply`, { decision: "once" });
    const rejected = await post(`permission/${KEPT_SETTING}/reply`, { decision: "reject" });
    const left = await listOf("permission");

    // Assert
    // Neither offers "Always" on this screen, and each names what it asks.
    expect(shown.map((request) => [request.id, request.save !== undefined])).toEqual([
      [NOT_VERIFIED, false],
      [KEPT_SETTING, false],
    ]);
    expect(shown.map((request) => request.action)).toEqual([
      "▸ Action: Run the test suite\n▸ Target: crates/agentstudio-gateway\n▸ Description: cargo nextest run --workspace\n▸ Fingerprint: [sha256:08a9eabbf45c]",
      "▸ Action: Edit the agent settings\n▸ Target: .claude/settings.json\n▸ Fingerprint: [sha256:fafc79200f96]",
    ]);
    expect([allowed.status, rejected.status]).toEqual([204, 204]);
    expect(left).toEqual([]);
    const replied = await until("both prompts cleared", () => {
      const cleared = events.filter((event) => event.type === "permission.replied");
      return cleared.length === 2 ? cleared : undefined;
    });
    expect(replied.map((event) => [event.data.requestID, event.data.reply])).toEqual([
      [NOT_VERIFIED, "once"],
      [KEPT_SETTING, "reject"],
    ]);
    expect(countLines(await gateway!.log(), "outcome=savedDecision")).toBe(2);
  });

  test("a question answered does not come back, and a declined one is cancelled", async () => {
    // Arrange
    await openScreen();
    const [form] = await listOf("form");

    // Act
    const answered = await post(`form/${QUESTION}/reply`, {
      answer: { "field-1": "v2.0", "field-2": 7, "field-3": true, "field-4": "1", "field-5": ["2", "3"] },
    });
    const afterAnswer = await listOf("form");

    // Assert: Central's list was read again before the shim answered (R51 case 5).
    expect(form?.id).toBe(QUESTION);
    expect(answered.status).toBe(204);
    expect(afterAnswer).toEqual([]);
    expect(countLines(await gateway!.log(), "outcome=savedDecision")).toBe(1);
  });

  test("a declined question is sent as declined", async () => {
    // Arrange
    await openScreen();
    await listOf("form");

    // Act
    const declined = await post(`form/${QUESTION}`, undefined, "DELETE");

    // Assert
    expect(declined.status).toBe(204);
    expect(await listOf("form")).toEqual([]);
    expect(countLines(await gateway!.log(), "outcome=savedDecision")).toBe(1);
  });

  test("a second client answering first clears the prompt and tells the person", async () => {
    // Arrange
    const { events } = await openScreen();
    await listOf("permission");
    const other = secondClient();

    // Act: the second client answers both approvals; the screen re-reads once and then answers
    // the one it still holds.
    const secondFirst = await Effect.runPromise(
      other.decideApproval(
        gatewayTarget,
        { requestId: NOT_VERIFIED, operationId: SECOND_CLIENT_OPERATION, answer: { kind: "approval", optionId: 3 } },
        AbortSignal.timeout(5_000),
      ),
    );
    const afterSecond = await listOf("permission");
    await Effect.runPromise(
      other.decideApproval(
        gatewayTarget,
        {
          requestId: KEPT_SETTING,
          operationId: "01938a3e-7c2d-7d11-8b22-33445566791f",
          answer: { kind: "approval", optionId: 3 },
        },
        AbortSignal.timeout(5_000),
      ),
    );
    const late = await post(`permission/${KEPT_SETTING}/reply`, { decision: "once" });

    // Assert
    expect(secondFirst).toEqual({ kind: "savedDecision" });
    expect(afterSecond.map((request) => request.id)).toEqual([KEPT_SETTING]);
    expect(late.status).toBe(204);
    const toasts = await until("both answered-elsewhere notices", () => {
      const shown = events.filter((event) => event.type === "tui.toast.show");
      return shown.length === 2 ? shown : undefined;
    });
    expect(toasts.map((toast) => toast.data.title)).toEqual(["Answered elsewhere", "Answered elsewhere"]);
    expect(String(toasts[1]?.data.message)).toContain("already answered");
    expect(
      events.filter((event) => event.type === "permission.replied").map((event) => event.data.requestID),
    ).toEqual([NOT_VERIFIED, KEPT_SETTING]);
    const log = await gateway!.log();
    expect(countLines(log, "outcome=savedDecision")).toBe(2);
    expect(countLines(log, "outcome=alreadyDecided")).toBe(1);
  });

  test("a question a second client answers first leaves the form, and a late answer is told why", async () => {
    // Arrange
    const { events } = await openScreen();
    await listOf("form");
    const other = secondClient();

    // Act: the second client answers the question; the screen answers it too, before re-reading.
    const secondFirst = await Effect.runPromise(
      other.decideApproval(
        gatewayTarget,
        {
          requestId: QUESTION,
          operationId: SECOND_CLIENT_OPERATION,
          answer: { kind: "question", answer: { kind: "declined" } },
        },
        AbortSignal.timeout(5_000),
      ),
    );
    const late = await post(`form/${QUESTION}/reply`, {
      answer: { "field-1": "v2.0", "field-4": "1" },
    });
    const afterLate = await listOf("form");

    // Assert: the form goes, the person is told, and Central decided once.
    expect(secondFirst).toEqual({ kind: "savedDecision" });
    expect(late.status).toBe(204);
    expect(afterLate).toEqual([]);
    const cancelled = await until("the question's form cancelled", () =>
      events.some((event) => event.type === "form.cancelled" && event.data.id === QUESTION) ? true : undefined,
    );
    expect(cancelled).toBe(true);
    const notice = events.find((event) => event.type === "tui.toast.show");
    expect(notice?.data.title).toBe("Answered elsewhere");
    const log = await gateway!.log();
    expect(countLines(log, "outcome=savedDecision")).toBe(1);
    expect(countLines(log, "outcome=alreadyDecided")).toBe(1);
  });

  test("the same answer sent twice returns the saved result and decides once", async () => {
    // Arrange
    await openScreen();
    const client = secondClient();
    const send = () =>
      Effect.runPromise(
        client.decideApproval(
          gatewayTarget,
          { requestId: NOT_VERIFIED, operationId: SECOND_CLIENT_OPERATION, answer: { kind: "approval", optionId: 1 } },
          AbortSignal.timeout(5_000),
        ),
      );

    // Act
    const first = await send();
    const again = await send();

    // Assert
    expect(first).toEqual({ kind: "savedDecision" });
    expect(again).toEqual({ kind: "savedDecision" });
    expect((await listOf("permission")).map((request) => request.id)).toEqual([KEPT_SETTING]);
  });
});
