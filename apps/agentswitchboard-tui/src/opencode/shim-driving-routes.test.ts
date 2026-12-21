import { ManualClockScheduler } from "../../tests/support/manual-clock-scheduler.ts";
import { describe, expect, test } from "bun:test";
import { OpenCode } from "#opencode-client";
import type {
  GatewayCommandResult,
  RouterCommandRequest,
} from "#gateway/transport/gateway-client";
import type { GatewayRecord } from "#gateway/transport/gateway-frames";
import { PromptEchoRows } from "#app/driving/prompt-echo-rows";
import {
  SessionDrivingController,
  type SessionDrivingPort,
} from "#app/driving/session-driving-controller";
import { installLaunchTransport, syntheticOrigin } from "#app/launch/launch-transport";
import { fakeGatewayPages } from "#app/opencode/fake-gateway-pages";
import { createOpenCodeShimWithController, type ForkedSessionOpener } from "#app/opencode/open-code-shim";
import { OpenCodeStream } from "#app/opencode/open-code-stream";
import { SessionPublicationGate } from "#app/opencode/publication-gate";
import { fixtureDirectory, fixtureSession, fixtureSessionId } from "#app/session/fixture-display";

type Outcome = GatewayCommandResult["outcome"];

interface StreamEvent {
  readonly type: string;
  readonly data: Record<string, unknown>;
}

/** One scripted Gateway answer: an outcome alone, or with the Router's own reply beneath it. */
type ScriptedAnswer = Outcome | { readonly outcome: Outcome; readonly routerReply: unknown };

/** The shim with real driving over a scripted Gateway port, read through OpenCode's own client. */
async function drivenScreen(
  answers: ScriptedAnswer[],
  pageRecords: readonly GatewayRecord[] = [],
  openForkedSession?: ForkedSessionOpener,
): Promise<{
  readonly api: ReturnType<typeof OpenCode.make>;
  readonly requests: RouterCommandRequest[];
  readonly events: OpenCodeStream;
  readonly driving: SessionDrivingController;
  readonly refusedWrites: () => number;
  streamed(): Promise<readonly StreamEvent[]>;
  close(): void;
}> {
  const requests: RouterCommandRequest[] = [];
  const answer = (request: RouterCommandRequest): Promise<GatewayCommandResult> => {
    requests.push(request);
    const next = answers.shift() ?? { kind: "unreachable" };
    return Promise.resolve(
      "outcome" in next
        ? { commandId: request.requestId, outcome: next.outcome, routerReply: next.routerReply }
        : { commandId: request.requestId, outcome: next },
    );
  };
  const port: SessionDrivingPort = {
    submit: (_sessionId, request) => answer(request),
    interrupt: (_sessionId, request) => answer(request),
    // A status question takes the next scripted answer too; it is recorded under the id it asks about.
    status: (_sessionId, commandId) => answer({ requestId: commandId, statusQuestion: true }),
  };
  const echoRows = new PromptEchoRows();
  let draws = 0;
  const events = new OpenCodeStream((): void => {}, { directory: fixtureDirectory }, [], { echoRows });
  const driving = new SessionDrivingController({
    port,
    clock: { now: () => 1_765_000_000_000, callBoundPassed: () => new Promise((): void => {}) },
    randomBytes: (count) => new Uint8Array(count).fill((draws += 1)),
    echoRows,
    notify: (notice) => events.showNotice(notice, 0),
    trace: (): void => {},
    lifetime: new AbortController().signal,
  });
  const gate = new SessionPublicationGate({ scheduler: new ManualClockScheduler(),
    now: () => 0,
    sessionId: fixtureSessionId,
    sessionTitle: fixtureSession.title,
    binding: { machineId: "m", consumerId: "c", linkId: "l", attachmentId: "a", historyId: "h" },
    pageReader: fakeGatewayPages(pageRecords).reader,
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
    ...(openForkedSession === undefined ? {} : { openForkedSession }),
  });
  const transport = installLaunchTransport(shim.fetch, (): void => {});
  const stream = new AbortController();
  const body = events.open(stream.signal).body;
  if (body === null) throw new Error("the shim's event stream has no body");
  const reader = body.getReader();
  const decoder = new TextDecoder();
  let buffered = "";
  return {
    api: OpenCode.make({ baseUrl: syntheticOrigin, fetch: globalThis.fetch }),
    requests,
    events,
    driving,
    refusedWrites: () => shim.status.getRefusedWriteCount(),
    async streamed(): Promise<readonly StreamEvent[]> {
      stream.abort();
      for (let next = await reader.read(); !next.done; next = await reader.read()) {
        buffered += decoder.decode(next.value);
      }
      return buffered
        .split("\n\n")
        .filter((frame) => frame.startsWith("data: "))
        .map((frame): StreamEvent => JSON.parse(frame.slice("data: ".length)))
        .filter((event) => event.type !== "server.connected");
    },
    close: (): void => {
      stream.abort();
      transport.close();
    },
  };
}

const prompt = (text: string, id: string, delivery?: "queue") =>
  ({ sessionID: fixtureSessionId, id, text, ...(delivery ? { delivery } : {}) }) as const;

describe("the shim's driving routes (M4: R44, R46-R48, R56-R59)", () => {
  test("a sent prompt answers with the TUI's row, says it is queued, and gives way to the Router's row when it lands", async (): Promise<void> => {
    // Arrange
    const screen = await drivenScreen([{ kind: "onRecord", receipt: 11n }]);
    try {
      // Act
      const answer = await screen.api.session.prompt(prompt("hello router", "msg_tui_row"));
      screen.events.publish(fixtureSessionId, {
        kind: "entry",
        entry: { id: "msg_router_row", kind: "user", created: 1, text: "hello router" },
        cursor: { epoch: 1n, sequence: 11n },
      });
      const streamed = await screen.streamed();

      // Assert
      expect(answer).toMatchObject({ id: "msg_tui_row", type: "user", payload: { text: "hello router" } });
      expect(screen.requests).toHaveLength(1);
      expect(streamed.map((event) => [event.type, event.data.inboxID])).toEqual([
        ["session.inbox.enqueued", "msg_tui_row"],
        ["session.inbox.cancelled", "msg_tui_row"],
        ["session.inbox.enqueued", "msg_router_row"],
        ["session.inbox.delivered", "msg_router_row"],
      ]);
    } finally {
      screen.close();
    }
  });

  test("a refused prompt fails with the reason the TUI shows itself, so it puts the text back (R44)", async (): Promise<void> => {
    // Arrange
    const screen = await drivenScreen([{ kind: "refused", reason: "noRoom" }]);
    try {
      // Act
      const failure = await screen.api.session.prompt(prompt("no room", "msg_r")).then(
        () => undefined,
        (error: unknown) => error,
      );

      // Assert
      expect(failure).toBeInstanceOf(Error);
      expect(String(failure)).toContain("Not sent: there is no room for it on the session's Mac");
      expect((await screen.streamed()).map((event) => event.type)).toEqual([]);
    } finally {
      screen.close();
    }
  });

  test("a stop before the turn is named is refused with a notice; once named it goes up naming that turn (R46)", async (): Promise<void> => {
    // Arrange
    const screen = await drivenScreen([{ kind: "onRecord", receipt: 4n }]);
    try {
      // Act
      const refused = await screen.api.session.interrupt({ sessionID: fixtureSessionId }).then(
        () => "answered",
        (error: unknown) => String(error),
      );
      screen.driving.noteTurn(fixtureSessionId, "busy", "turn-7");
      const stopped = await screen.api.session.interrupt({ sessionID: fixtureSessionId });
      const streamed = await screen.streamed();

      // Assert
      expect(refused).toContain("The running turn is not known yet; no stop was sent");
      expect(stopped).toEqual({ interrupted: true });
      expect(screen.requests.map((request) => request.action)).toEqual([
        { kind: "interruptTurn", targetTurnId: "turn-7" },
      ]);
      expect(streamed.filter((event) => event.type === "tui.toast.show").map((event) => event.data.title)).toEqual([
        "Refused on this screen",
        "Stop sent",
      ]);
    } finally {
      screen.close();
    }
  });

  test("a rename on record changes the shim's title and tells the screen; an empty title is refused (R56)", async (): Promise<void> => {
    // Arrange
    const screen = await drivenScreen([{ kind: "onRecord", receipt: 2n }]);
    try {
      // Act
      const empty = await screen.api.session.update({ sessionID: fixtureSessionId, title: "" }).then(
        () => "answered",
        (error: unknown) => String(error),
      );
      await screen.api.session.update({ sessionID: fixtureSessionId, title: "Renamed by the Router" });
      const info = await screen.api.session.get({ sessionID: fixtureSessionId });
      const streamed = await screen.streamed();

      // Assert
      expect(empty).toContain("An empty title is refused");
      expect(info.title).toBe("Renamed by the Router");
      expect(screen.requests.map((request) => request.action)).toEqual([
        { kind: "renameSession", title: "Renamed by the Router" },
      ]);
      expect(streamed.filter((event) => event.type === "session.renamed").map((event) => event.data.title)).toEqual([
        "Renamed by the Router",
      ]);
    } finally {
      screen.close();
    }
  });

  test("a fork cuts at the Router item behind the selected row, never the row's own id, and is never answered with a session this screen cannot open (R57)", async (): Promise<void> => {
    // Arrange: the Router's item id has no `msg_` prefix, so the row the TUI shows is derived.
    const routerItemId = "01936b2e-1a2b-7c3d-8e4f-5a6b7c8d9e0f";
    const screen = await drivenScreen(
      [{ kind: "onRecord", receipt: 3n }],
      [
        {
          sequence: 1n,
          event: { kind: "itemStarted", item: { itemId: routerItemId, kind: { kind: "userMessage" }, text: "fork here" } },
        },
      ],
    );
    try {
      const page = await screen.api.message.list({ sessionID: fixtureSessionId, order: "desc", limit: 10 });
      const shownRow = page.data.find((message) => message.type === "user")?.id;

      // Act
      const unloaded = await screen.api.session.fork({ sessionID: fixtureSessionId, before: "msg_never_loaded" }).then(
        () => "answered with a session",
        (error: unknown) => String(error),
      );
      const requestsAfterUnloaded = screen.requests.length;
      const failure = await screen.api.session.fork({ sessionID: fixtureSessionId, before: shownRow }).then(
        () => "answered with a session",
        (error: unknown) => String(error),
      );

      // Assert
      expect(shownRow).toBe(`msg_${routerItemId}`);
      expect(unloaded).toContain("The selected message is not one this screen loaded from the Router; nothing was sent");
      expect(requestsAfterUnloaded).toBe(0);
      expect(failure).toContain("The Router has the fork on record (event 3)");
      expect(screen.requests.map((request) => request.action)).toEqual([
        { kind: "forkSession", cutItemId: routerItemId },
      ]);
    } finally {
      screen.close();
    }
  });

  test("a fork whose new session opens is answered with that session; one that cannot open is refused (R57)", async (): Promise<void> => {
    // Arrange
    const forked = (sessionId: string) =>
      ({
        outcome: { kind: "onRecord", receipt: 5n },
        routerReply: { kind: "answered", ending: { kind: "forked", eventNumber: 5, child: { sessionId } } },
      }) as const;
    const opened: string[] = [];
    const screen = await drivenScreen([forked("ses_child"), forked("ses_unopenable")], [], async (sessionId) => {
      opened.push(sessionId);
      // The opened session as the shim would serve it: the parent's info under the child's id.
      const parent = await screen.api.session.get({ sessionID: fixtureSessionId });
      return sessionId === "ses_child" ? { ...parent, id: sessionId } : undefined;
    });
    try {
      // Act
      const child = await screen.api.session.fork({ sessionID: fixtureSessionId });
      const unopenable = await screen.api.session.fork({ sessionID: fixtureSessionId }).then(
        () => "answered with a session",
        (error: unknown) => String(error),
      );

      // Assert
      expect(child.id).toBe("ses_child");
      expect(unopenable).toContain("could not open the new session ses_unopenable");
      expect(opened).toEqual(["ses_child", "ses_unopenable"]);
    } finally {
      screen.close();
    }
  });

  test("the queue bar lists this screen's waiting prompt; steer sends it now and delete deletes it, each naming its entry and version (R48)", async (): Promise<void> => {
    // Arrange
    const queued = (version: number) =>
      ({
        outcome: { kind: "onRecord", receipt: 1n },
        routerReply: { kind: "answered", ending: { kind: "queued", eventNumber: 1, order: 1, version } },
      }) as const;
    const changed = (kind: "released" | "deleted") =>
      ({
        outcome: { kind: "onRecord", receipt: 2n },
        routerReply: { kind: "answered", ending: { kind: "queueChanged", eventNumber: 2, change: { kind } } },
      }) as const;
    const refusedChange = {
      outcome: { kind: "onRecord", receipt: 3n },
      routerReply: { kind: "answered", ending: { kind: "refused", reason: "versionMismatch", next: "refreshAndResend" } },
    } as const;
    const screen = await drivenScreen([queued(1), queued(4), refusedChange, changed("released"), changed("deleted")]);
    const sessionID = fixtureSessionId;
    try {
      await screen.api.session.prompt(prompt("first", "msg_q1", "queue"));
      await screen.api.session.prompt(prompt("second", "msg_q2", "queue"));
      const [steerTarget, deleteTarget] = screen.requests.map((request) => request.requestId);

      // Act
      const listed = await screen.api.session.inbox.list({ sessionID });
      const refused = await screen.api.session.inbox.update({ sessionID, inboxID: "msg_q1", delivery: "steer" }).then(
        () => "answered",
        (error: unknown) => String(error),
      );
      await screen.api.session.inbox.update({ sessionID, inboxID: "msg_q1", delivery: "steer" });
      await screen.api.session.inbox.cancel({ sessionID, inboxID: "msg_q2" });
      const listedAfter = await screen.api.session.inbox.list({ sessionID });
      const streamed = await screen.streamed();

      // Assert
      expect(listed.map((entry) => [entry.id, entry.type === "user" ? entry.payload.text : ""])).toEqual([
        ["msg_q1", "first"],
        ["msg_q2", "second"],
      ]);
      expect(refused).toContain("versionMismatch");
      expect(screen.requests.slice(2).map((request) => request.action)).toEqual([
        { kind: "sendQueuedNow", targetRequestId: steerTarget, expectedVersion: 1 },
        { kind: "sendQueuedNow", targetRequestId: steerTarget, expectedVersion: 1 },
        { kind: "deleteQueued", targetRequestId: deleteTarget, expectedVersion: 4 },
      ]);
      expect(listedAfter).toEqual([]);
      expect(streamed.filter((event) => event.type === "session.inbox.cancelled").map((event) => event.data.inboxID)).toEqual([
        "msg_q2",
      ]);
    } finally {
      screen.close();
    }
  });

  test("a delete whose answer was lost leaves the queue bar once the status question finds it on record (R43, R48)", async (): Promise<void> => {
    // Arrange
    const screen = await drivenScreen([
      {
        outcome: { kind: "onRecord", receipt: 1n },
        routerReply: { kind: "answered", ending: { kind: "queued", eventNumber: 1, order: 1, version: 1 } },
      },
      { kind: "unreachable" },
      {
        outcome: { kind: "onRecord", receipt: 2n },
        routerReply: { kind: "answered", ending: { kind: "queueChanged", eventNumber: 2, change: { kind: "deleted" } } },
      },
    ]);
    const sessionID = fixtureSessionId;
    try {
      await screen.api.session.prompt(prompt("drop me", "msg_q", "queue"));

      // Act
      const lost = await screen.api.session.inbox.cancel({ sessionID, inboxID: "msg_q" }).then(
        () => "answered",
        (error: unknown) => String(error),
      );
      const listedWhileUnknown = await screen.api.session.inbox.list({ sessionID });
      await screen.driving.recheckUnknownCommands();
      const listedAfter = await screen.api.session.inbox.list({ sessionID });
      const streamed = await screen.streamed();

      // Assert
      expect(lost).toContain("May have been sent");
      expect(listedWhileUnknown.map((entry) => entry.id)).toEqual(["msg_q"]);
      expect(listedAfter).toEqual([]);
      expect(streamed.filter((event) => event.type === "session.inbox.cancelled").map((event) => event.data.inboxID)).toEqual([
        "msg_q",
      ]);
      expect(screen.requests.map((request) => (request.statusQuestion === true ? "status" : request.action))).toEqual([
        expect.objectContaining({ kind: "queuePrompt" }),
        expect.objectContaining({ kind: "deleteQueued" }),
        "status",
      ]);
    } finally {
      screen.close();
    }
  });

  test("a Router row carrying the sender's alias is the TUI's own row landing: nothing is retracted (R47)", async (): Promise<void> => {
    // Arrange
    const screen = await drivenScreen([{ kind: "onRecord", receipt: 11n }]);
    try {
      await screen.api.session.prompt(prompt("hello alias", "msg_tui_row"));

      // Act: the Router's row arrives shown under its display alias, the TUI's row id.
      screen.events.publish(fixtureSessionId, {
        kind: "entry",
        entry: { id: "msg_tui_row", kind: "user", created: 1, text: "hello alias", routerItemId: "router-item-1" },
        cursor: { epoch: 1n, sequence: 11n },
      });
      const streamed = await screen.streamed();

      // Assert
      expect(streamed.map((event) => [event.type, event.data.inboxID])).toEqual([
        ["session.inbox.enqueued", "msg_tui_row"],
        ["session.inbox.enqueued", "msg_tui_row"],
        ["session.inbox.delivered", "msg_tui_row"],
      ]);
    } finally {
      screen.close();
    }
  });

  test("a refusal the Router recorded is a refusal: the prompt fails with its reason and the rename changes nothing (R43, R44, R56)", async (): Promise<void> => {
    // Arrange: the Gateway answers "on record" for a recorded refusal, the Router's reply says why.
    const recordedRefusal = (eventNumber: number) => ({
      outcome: { kind: "onRecord", receipt: BigInt(eventNumber) },
      routerReply: {
        kind: "answered",
        requestId: "ignored",
        ending: { kind: "refused", reason: "requestExpired", next: "newRequestId", eventNumber },
      },
    }) as const;
    const screen = await drivenScreen([recordedRefusal(42), recordedRefusal(43)]);
    try {
      // Act
      const prompted = await screen.api.session.prompt(prompt("too late", "msg_late")).then(
        () => "answered",
        (error: unknown) => String(error),
      );
      const renamed = await screen.api.session.update({ sessionID: fixtureSessionId, title: "refused rename" }).then(
        () => "answered",
        (error: unknown) => String(error),
      );
      const info = await screen.api.session.get({ sessionID: fixtureSessionId });
      const streamed = await screen.streamed();

      // Assert
      expect(prompted).toContain("Not sent: the Router refused it (requestExpired); send it again as a new request");
      expect(renamed).toContain("The rename was refused: the Router refused it (requestExpired)");
      expect(info.title).toBe(fixtureSession.title);
      expect(streamed.map((event) => event.type)).toEqual([]);
      expect(screen.driving.commandStates().map((command) => command.state)).toEqual(["refused", "refused"]);
    } finally {
      screen.close();
    }
  });

  test("rewind and every dangerous write are refused with a notice and nothing goes to the Gateway (R58, R59)", async (): Promise<void> => {
    // Arrange
    const screen = await drivenScreen([]);
    const sessionID = fixtureSessionId;
    const attempts: readonly (() => Promise<unknown>)[] = [
      () => screen.api.session.revert.stage({ sessionID, messageID: "msg_1" }),
      () => screen.api.session.revert.clear({ sessionID }),
      () => screen.api.session.revert.commit({ sessionID }),
      () => screen.api.session.remove({ sessionID }),
      () => screen.api.session.shell({ sessionID, command: "rm -rf /" }),
      () => screen.api.session.command({ sessionID, name: "init", text: "" }),
      () => screen.api.session.move({ sessionID, directory: "/elsewhere" }),
      () => screen.api.session.inbox.cancel({ sessionID, inboxID: "msg_q" }),
      () => fetch(`${syntheticOrigin}/api/pty`, { method: "POST" }).then((response) => {
        if (!response.ok) throw new Error(String(response.status));
      }),
    ];
    try {
      // Act
      const outcomes = await Promise.all(
        attempts.map((attempt) => attempt().then(() => "succeeded", () => "refused")),
      );
      const streamed = await screen.streamed();

      // Assert
      expect(outcomes).toEqual(attempts.map(() => "refused"));
      expect(screen.refusedWrites()).toBe(attempts.length);
      expect(screen.requests).toHaveLength(0);
      expect(streamed.filter((event) => event.type === "tui.toast.show")).toHaveLength(attempts.length);
    } finally {
      screen.close();
    }
  });

  test("the TUI's own agent and model selection is answered only for Switchboard's", async (): Promise<void> => {
    // Arrange
    const screen = await drivenScreen([]);
    try {
      // Act
      const sameModel = await screen.api.session
        .switchModel({ sessionID: fixtureSessionId, model: { id: "switchboard", providerID: "switchboard" } })
        .then(() => "answered", () => "refused");
      const otherModel = await screen.api.session
        .switchModel({ sessionID: fixtureSessionId, model: { id: "gpt", providerID: "openai" } })
        .then(() => "answered", () => "refused");
      const otherAgent = await screen.api.session
        .switchAgent({ sessionID: fixtureSessionId, agent: "build" })
        .then(() => "answered", () => "refused");

      // Assert
      expect([sameModel, otherModel, otherAgent]).toEqual(["answered", "refused", "refused"]);
      expect(screen.requests).toHaveLength(0);
    } finally {
      screen.close();
    }
  });
});
