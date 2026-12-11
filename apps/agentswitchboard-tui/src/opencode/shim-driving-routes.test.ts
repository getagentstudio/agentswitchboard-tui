import { describe, expect, test } from "bun:test";
import { OpenCode } from "#opencode-client";
import type {
  GatewayCommandResult,
  RouterCommandRequest,
} from "#gateway/transport/gateway-client";
import { PromptEchoRows } from "#app/driving/prompt-echo-rows";
import {
  SessionDrivingController,
  type SessionDrivingPort,
} from "#app/driving/session-driving-controller";
import { installLaunchTransport, syntheticOrigin } from "#app/launch/launch-transport";
import { fakeGatewayPages } from "#app/opencode/fake-gateway-pages";
import { createOpenCodeShimWithController } from "#app/opencode/open-code-shim";
import { OpenCodeStream } from "#app/opencode/open-code-stream";
import { SessionPublicationGate } from "#app/opencode/publication-gate";
import { fixtureDirectory, fixtureSession, fixtureSessionId } from "#app/session/fixture-display";

type Outcome = GatewayCommandResult["outcome"];

interface StreamEvent {
  readonly type: string;
  readonly data: Record<string, unknown>;
}

/** The shim with real driving over a scripted Gateway port, read through OpenCode's own client. */
async function drivenScreen(outcomes: Outcome[]): Promise<{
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
    return Promise.resolve({ commandId: request.requestId, outcome: outcomes.shift() ?? { kind: "unreachable" } });
  };
  const port: SessionDrivingPort = {
    submit: (_sessionId, request) => answer(request),
    interrupt: (_sessionId, request) => answer(request),
    status: () => Promise.reject(new Error("no status in these cases")),
  };
  const echoRows = new PromptEchoRows();
  const events = new OpenCodeStream((): void => {}, { directory: fixtureDirectory }, [], { echoRows });
  const driving = new SessionDrivingController({
    port,
    clock: { now: () => 1_765_000_000_000, callBoundPassed: () => new Promise((): void => {}) },
    randomBytes: (count) => new Uint8Array(count).fill(7),
    echoRows,
    notify: (notice) => events.showNotice(notice, 0),
    trace: (): void => {},
    lifetime: new AbortController().signal,
  });
  const gate = new SessionPublicationGate({
    now: () => 0,
    sessionId: fixtureSessionId,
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

  test("a fork on record is never answered with a session this screen cannot open (R57)", async (): Promise<void> => {
    // Arrange
    const screen = await drivenScreen([{ kind: "onRecord", receipt: 3n }]);
    try {
      // Act
      const failure = await screen.api.session.fork({ sessionID: fixtureSessionId, before: "msg_1" }).then(
        () => "answered with a session",
        (error: unknown) => String(error),
      );

      // Assert
      expect(failure).toContain("The Router has the fork on record (event 3)");
      expect(screen.requests.map((request) => request.action)).toEqual([
        { kind: "forkSession", beforeItemId: "msg_1" },
      ]);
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
