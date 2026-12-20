import { ManualClockScheduler } from "../support/manual-clock-scheduler.ts";
import { expect, test } from "bun:test";
import { OpenCode } from "#opencode-client";
import { PromptEchoRows } from "#app/driving/prompt-echo-rows";
import { SessionDrivingController } from "#app/driving/session-driving-controller";
import { installLaunchTransport, syntheticOrigin } from "#app/launch/launch-transport";
import { openExtraSession } from "#app/opencode/extra-session-opening";
import { createOpenCodeShimWithController, type OpenCodeShimHandle } from "#app/opencode/open-code-shim";
import { OpenCodeStream } from "#app/opencode/open-code-stream";
import { SessionPublicationGate, type GatewayPageReader } from "#app/opencode/publication-gate";
import { fixtureDirectory, fixtureSession } from "#app/session/fixture-display";
import { createGatewayAttachment } from "#app/session/gateway-attachment";
import type { AttachedSession } from "#app/session/session-attachment";
import { countLines, startGateway, until, userItem } from "./real-gateway.ts";

/**
 * M4 driving's queue, fork and plugin stop through the real shim, the real Gateway client and the
 * real signed `agentstudio-gateway --fixture-socket`, whose fixture decides each command as the
 * Router would (R46, R48, R57): queue changes name the entry and its version, a fork makes a new
 * session the screen opens and reads, and our plugin's stop names the turn it counted.
 */
test("queue, send now, delete, fork-and-open and the plugin's named stop each reach the real Gateway once, as named", async (): Promise<void> => {
  // Arrange: an earlier prompt the Router recorded with the sending screen's row id (R47).
  const aliased = userItem("u1", 1, "earlier");
  const aliasedBody = aliased.body as { body: Record<string, unknown> };
  aliasedBody.body.displayAlias = "msg_sender_row";
  const gateway = await startGateway({ items: [aliased] }, ["--endpoint-scope"]);
  const port = createGatewayAttachment(gateway.client, {
    serviceId: "00000000-0000-4000-8000-000000000001",
    endpointId: "claude-local",
  });
  const drivingPort = port.driving;
  if (drivingPort === undefined) throw new Error("the Gateway attachment drives no session");
  const echoRows = new PromptEchoRows();
  const events = new OpenCodeStream((): void => {}, { directory: fixtureDirectory }, [], { echoRows });
  const lifetime = new AbortController();
  const driving = new SessionDrivingController({
    port: drivingPort,
    clock: { now: () => 1_765_000_000_000, callBoundPassed: () => new Promise((): void => {}) },
    randomBytes: (count) => crypto.getRandomValues(new Uint8Array(count)),
    echoRows,
    notify: (notice) => events.showNotice(notice, 0),
    trace: (): void => {},
    lifetime: lifetime.signal,
  });
  const gateFor = (session: AttachedSession, _epoch: bigint, pageReader: GatewayPageReader): SessionPublicationGate =>
    new SessionPublicationGate({ scheduler: new ManualClockScheduler(),
      now: () => 0,
      sessionId: session.id,
      sessionTitle: session.title,
      binding: { machineId: "m", consumerId: "c", linkId: "l", attachmentId: `a-${session.id}`, historyId: "h" },
      pageReader,
      channel: {
        enabled: () => false,
        emitBegin: () => {},
        emitCheck: () => {},
        emitStale: () => {},
        publishLiveEvent: (sessionId, event) => events.publish(sessionId, event),
      },
      fallbackPauseMs: 0,
    });
  const main = await openExtraSession(port, fixtureSession.id, gateFor);
  const opened: { close(): void }[] = [main.state.attachment];
  let shim: OpenCodeShimHandle | undefined;
  shim = createOpenCodeShimWithController({
    attached: main.session,
    temporaryDirectory: "/fixture",
    publicationGate: main.gate,
    events,
    trace: (): void => {},
    driving,
    now: () => 1_765_000_000_000,
    openForkedSession: async (sessionId) => {
      const child = await openExtraSession(port, sessionId, gateFor).catch((): undefined => undefined);
      if (child === undefined || shim === undefined) return undefined;
      opened.push(child.state.attachment);
      return shim.registerAttachedSession(child.session, child.gate);
    },
  });
  const transport = installLaunchTransport(shim.fetch, (): void => {});
  const api = OpenCode.make({ baseUrl: syntheticOrigin, fetch: globalThis.fetch });
  const sessionID = fixtureSession.id;
  const pluginInterrupt = (turnId: string): Promise<unknown> =>
    fetch(`${syntheticOrigin}/api/rpc/switchboard.stage1/interrupt`, {
      method: "POST",
      body: JSON.stringify({ input: { sessionId: sessionID, turnId } }),
    }).then((response) => response.json());

  try {
    // Act: two queued prompts; a send now and a delete, each naming its entry.
    const replayed = await api.message.list({ sessionID, order: "desc", limit: 10 });
    await api.session.prompt({ sessionID, id: "msg_q1", text: "queued one", delivery: "queue" });
    await api.session.prompt({ sessionID, id: "msg_q2", text: "queued two", delivery: "queue" });
    const listed = await api.session.inbox.list({ sessionID });
    await api.session.inbox.update({ sessionID, inboxID: "msg_q1", delivery: "steer" });
    await api.session.inbox.cancel({ sessionID, inboxID: "msg_q2" });
    const deletedAgain = await api.session.inbox.cancel({ sessionID, inboxID: "msg_q2" }).then(
      () => "answered",
      (error: unknown) => String(error),
    );
    const listedAfter = await api.session.inbox.list({ sessionID });

    // Act: the plugin's stop for a turn that is no longer running, then for the running one.
    driving.noteTurn(sessionID, "busy", "turn-1");
    driving.noteTurn(sessionID, "busy", "turn-2");
    const staleStop = await pluginInterrupt("turn-1");
    const namedStop = await pluginInterrupt("turn-2");

    // Act: a fork the Router makes, opened and read as its own session.
    const forked = await api.session.fork({ sessionID });
    const childInfo = await api.session.get({ sessionID: forked.id });
    const childPage = await api.message.list({ sessionID: forked.id, order: "desc", limit: 20 });
    const log = await gateway.log();

    // Assert: the Router's row replays under the sender's row id (R47).
    expect(replayed.data.find((message) => message.type === "user")?.id).toBe("msg_sender_row");
    // R48: the waiting list, and each change naming its entry; a deleted entry is gone.
    expect(listed.map((entry) => entry.id)).toEqual(["msg_q1", "msg_q2"]);
    expect(deletedAgain).toContain("not one this screen holds");
    expect(listedAfter).toEqual([]);
    expect(countLines(log, "action=queuePrompt")).toBe(2);
    expect(countLines(log, "action=sendQueuedNow")).toBe(1);
    expect(countLines(log, "action=deleteQueued")).toBe(1);
    expect(countLines(log, "fixture refused")).toBe(0);
    // R46: no stop for the earlier turn; one stop naming the running one.
    expect(staleStop).toEqual({
      output: { kind: "refused", message: "The running turn changed between the presses; no stop was sent" },
    });
    expect(namedStop).toEqual({ output: { kind: "stopRecorded" } });
    expect(countLines(log, "action=interruptTurn")).toBe(1);
    // R57: the TUI is answered with the session the Router made, which this screen now serves.
    expect(forked.id).toMatch(/^ses_fixture_fork_\d+$/);
    expect(childInfo.id).toBe(forked.id);
    expect(childPage.data.some((message) => message.type === "user" && message.id === "msg_sender_row")).toBe(true);
    expect(countLines(log, `fixture-forked child=${forked.id}`)).toBe(1);
    expect(countLines(log, `fixture-inspect session=${forked.id}`)).toBe(1);
  } finally {
    transport.close();
    lifetime.abort();
    for (const attachment of opened) attachment.close();
    await gateway.stop();
  }
});

test("a prompt past the call bound and a change to an entry the screen does not hold fail with our words, never success (R44)", async (): Promise<void> => {
  // Arrange
  const gateway = await startGateway({ items: [userItem("u1", 1, "earlier")] });
  const port = createGatewayAttachment(gateway.client, {
    serviceId: "00000000-0000-4000-8000-000000000001",
    endpointId: "claude-local",
  });
  const drivingPort = port.driving;
  if (drivingPort === undefined) throw new Error("the Gateway attachment drives no session");
  const echoRows = new PromptEchoRows();
  const events = new OpenCodeStream((): void => {}, { directory: fixtureDirectory }, [], { echoRows });
  const lifetime = new AbortController();
  // The bound passes for every call made once `boundPassed` is set: the screen's clock, by hand.
  let boundPassed = false;
  const driving = new SessionDrivingController({
    port: drivingPort,
    clock: {
      now: () => 1_765_000_000_000,
      callBoundPassed: () => (boundPassed ? Promise.resolve() : new Promise((): void => {})),
    },
    randomBytes: (count) => crypto.getRandomValues(new Uint8Array(count)),
    echoRows,
    notify: (notice) => events.showNotice(notice, 0),
    trace: (): void => {},
    lifetime: lifetime.signal,
  });
  const main = await openExtraSession(port, fixtureSession.id, (session, _epoch, pageReader) =>
    new SessionPublicationGate({ scheduler: new ManualClockScheduler(),
      now: () => 0,
      sessionId: session.id,
      sessionTitle: session.title,
      binding: { machineId: "m", consumerId: "c", linkId: "l", attachmentId: "a", historyId: "h" },
      pageReader,
      channel: { enabled: () => false, emitBegin: () => {}, emitCheck: () => {}, emitStale: () => {}, publishLiveEvent: () => {} },
      fallbackPauseMs: 0,
    }),
  );
  const shim = createOpenCodeShimWithController({
    attached: main.session,
    temporaryDirectory: "/fixture",
    publicationGate: main.gate,
    events,
    trace: (): void => {},
    driving,
    now: () => 1_765_000_000_000,
  });
  const transport = installLaunchTransport(shim.fetch, (): void => {});
  const api = OpenCode.make({ baseUrl: syntheticOrigin, fetch: globalThis.fetch });
  const sessionID = fixtureSession.id;

  try {
    // Act
    boundPassed = true;
    const pastBound = await api.session.prompt({ sessionID, id: "msg_slow", text: "slow" }).then(
      () => "answered",
      (error: unknown) => String(error),
    );
    boundPassed = false;
    const unknownEntry = await api.session.inbox.update({ sessionID, inboxID: "msg_gone", delivery: "steer" }).then(
      () => "answered",
      (error: unknown) => String(error),
    );
    // The late answer arrives after the bound: it is recorded and told, never sent again.
    await until("the late answer", () =>
      driving.commandStates().every((command) => command.state === "recorded") ? true : undefined,
    );
    const log = await gateway.log();

    // Assert: both fail with a status the TUI shows our words for, so the text returns (R44).
    expect(pastBound).toContain("May have been sent: no answer within 10 s");
    expect(unknownEntry).toContain("That queued prompt is not one this screen holds");
    expect(countLines(log, "action=autoPrompt")).toBe(1);
    expect(countLines(log, "action=sendQueuedNow")).toBe(0);
    expect(driving.commandStates().map((command) => [command.purpose, command.state])).toEqual([["prompt", "recorded"]]);
  } finally {
    transport.close();
    lifetime.abort();
    main.state.attachment.close();
    await gateway.stop();
  }
});
