import { ManualClockScheduler } from "../support/manual-clock-scheduler.ts";
import { expect, test } from "bun:test";
import { Effect } from "#gateway/effect-runtime";
import { OpenCode } from "#opencode-client";
import { PromptEchoRows } from "#app/driving/prompt-echo-rows";
import { SessionDrivingController } from "#app/driving/session-driving-controller";
import { installLaunchTransport, syntheticOrigin } from "#app/launch/launch-transport";
import { fakeGatewayPages } from "#app/opencode/fake-gateway-pages";
import { createOpenCodeShimWithController } from "#app/opencode/open-code-shim";
import { OpenCodeStream } from "#app/opencode/open-code-stream";
import { SessionPublicationGate } from "#app/opencode/publication-gate";
import { fixtureDirectory, fixtureSession } from "#app/session/fixture-display";
import { createGatewayAttachment } from "#app/session/gateway-attachment";
import { countLines, gatewayTarget, startGateway, userItem } from "./real-gateway.ts";

/**
 * M4 driving through the real shim, the real Gateway client and the real `agentstudio-gateway
 * --fixture-socket`: the TUI's prompt, stop and rename each reach the Gateway once and are
 * decided there, the prompt lands in the session's live history, and the status question answers
 * the saved answer. The fixture emits no turn events, so the test names the running turn the way
 * the observation would (R46).
 */
test("the TUI's prompt, stop and rename reach the real Gateway once each, the prompt lands live, and undo sends nothing", async (): Promise<void> => {
  // Arrange
  const gateway = await startGateway({ items: [userItem("u1", 1, "earlier")] });
  const port = createGatewayAttachment(gateway.client, gatewayTarget.endpoint);
  const drivingPort = port.driving;
  if (drivingPort === undefined) throw new Error("the Gateway attachment drives no session");
  const echoRows = new PromptEchoRows();
  const events = new OpenCodeStream((): void => {}, { directory: fixtureDirectory }, [], { echoRows });
  const lifetime = new AbortController();
  const driving = new SessionDrivingController({
    port: drivingPort,
    // The bound never passes here: every call is answered by the fixture at once.
    clock: { now: () => 1_765_000_000_000, callBoundPassed: () => new Promise((): void => {}) },
    randomBytes: (count) => crypto.getRandomValues(new Uint8Array(count)),
    echoRows,
    notify: (notice) => events.showNotice(notice, 0),
    trace: (): void => {},
    lifetime: lifetime.signal,
  });
  const gate = new SessionPublicationGate({ scheduler: new ManualClockScheduler(),
    now: () => 0,
    sessionId: fixtureSession.id,
    sessionTitle: fixtureSession.title,
    binding: { machineId: "m", consumerId: "c", linkId: "l", attachmentId: "a", historyId: "h" },
    pageReader: fakeGatewayPages([]).reader,
    channel: {
      enabled: () => false,
      emitBegin: () => {},
      emitCheck: () => {},
      emitStale: () => {},
      publishLiveEvent: (sessionId, event) => events.publish(sessionId, event),
    },
    fallbackPauseMs: 0,
  });
  const shim = createOpenCodeShimWithController({
    attached: fixtureSession,
    temporaryDirectory: "/fixture",
    publicationGate: gate,
    events,
    trace: (): void => {},
    driving,
    now: () => 1_765_000_000_000,
  });
  const admission = await port.open(fixtureSession.id);
  if (admission.kind !== "attached") throw new Error("the fixture session was not admitted");
  const observation = admission.attachment.observations.getReader();
  const transport = installLaunchTransport(shim.fetch, (): void => {});
  const api = OpenCode.make({ baseUrl: syntheticOrigin, fetch: globalThis.fetch });

  try {
    const snapshot = await observation.read();
    expect(snapshot.value?.kind).toBe("snapshot");

    // Act
    const sent = await api.session.prompt({ sessionID: fixtureSession.id, id: "msg_tui_row", text: "drive me" });
    const live = await observation.read();
    const stopBeforeNamed = await api.session.interrupt({ sessionID: fixtureSession.id }).then(
      () => "answered",
      (error: unknown) => String(error),
    );
    driving.noteTurn(fixtureSession.id, "busy", "turn-1");
    const stopped = await api.session.interrupt({ sessionID: fixtureSession.id });
    await api.session.update({ sessionID: fixtureSession.id, title: "Driven" });
    const renamed = await api.session.get({ sessionID: fixtureSession.id });
    const undo = await api.session.revert.stage({ sessionID: fixtureSession.id, messageID: "msg_tui_row" }).then(
      () => "answered",
      (error: unknown) => String(error),
    );
    const promptCommand = driving.commandStates().find((command) => command.purpose === "prompt");
    if (promptCommand === undefined) throw new Error("no prompt command was tracked");
    const asked = await Effect.runPromise(
      gateway.client.commandStatus(gatewayTarget, promptCommand.commandId, AbortSignal.timeout(5_000)),
    );
    const log = await gateway.log();

    // Assert
    expect(sent).toMatchObject({ id: "msg_tui_row", payload: { text: "drive me" } });
    expect(live.value).toMatchObject({ kind: "event", event: { kind: "entry", entry: { kind: "user", text: "drive me" } } });
    expect(stopBeforeNamed).toContain("The running turn is not known yet");
    expect(stopped).toEqual({ interrupted: true });
    expect(renamed.title).toBe("Driven");
    expect(undo).toContain("Rewind (undo, redo and \"revert to here\") is refused in M4");
    expect(driving.commandStates().map((command) => [command.purpose, command.state])).toEqual([
      ["prompt", "recorded"],
      ["stop", "recorded"],
      ["rename", "recorded"],
    ]);
    expect(asked.outcome.kind).toBe("onRecord");
    expect(countLines(log, `fixture-command id=${promptCommand.commandId} action=autoPrompt`)).toBe(1);
    expect(countLines(log, "action=interruptTurn")).toBe(1);
    expect(countLines(log, "action=renameSession")).toBe(1);
    expect(countLines(log, "fixture-command ")).toBe(3);
  } finally {
    transport.close();
    lifetime.abort();
    await observation.cancel().catch((): void => {});
    admission.attachment.close();
    await gateway.stop();
  }
});
