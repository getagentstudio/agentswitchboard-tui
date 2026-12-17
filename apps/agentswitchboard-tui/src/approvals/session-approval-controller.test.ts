import { describe, expect, test } from "bun:test";
import type { WaitingRequest } from "#app/approvals/central-approval-mapping";
import {
  createSessionApprovalController,
  type ApprovalGatewayPort,
  type ApprovalPromptEvents,
} from "#app/approvals/session-approval-controller";
import type { ApprovalDecisionQuery, GatewayDecideReply } from "#gateway/transport/gateway-client";

const SESSION = "ses_1";

const runTests: WaitingRequest = {
  kind: "providerApproval",
  requestId: "req-a",
  title: "Run the tests",
  description: null,
  subject: "crates",
  options: [
    { id: 1, label: "Allow once", effect: "allow", lasts: "thisRequest", allowAlways: false },
    { id: 2, label: "Always allow", effect: "allow", lasts: "notVerified", allowAlways: false },
    { id: 3, label: "Reject", effect: "decline", lasts: "thisRequest", allowAlways: false },
  ],
};

const releaseQuestion: WaitingRequest = {
  kind: "providerQuestion",
  requestId: "req-q",
  prompt: "Release name?",
  fields: [{ kind: "text", fieldId: 1, label: "Name", description: null, required: true }],
};

/** Central behind the Gateway: first answer wins, an operation id replays its saved reply. */
class FakeCentral implements ApprovalGatewayPort {
  waiting: WaitingRequest[];
  readonly log: string[] = [];
  readonly decisions: ApprovalDecisionQuery[] = [];
  private readonly saved = new Map<string, GatewayDecideReply>();
  loseReply = false;
  failNextDecide = false;
  refuseWith?: GatewayDecideReply;
  /** While set, every list read waits for it. */
  listGate?: Promise<void>;

  constructor(waiting: WaitingRequest[]) {
    this.waiting = [...waiting];
  }

  async list(): Promise<{ readonly status: "ready"; readonly items: readonly WaitingRequest[] }> {
    this.log.push("list-start");
    await this.listGate;
    this.log.push("list-end");
    return { status: "ready", items: [...this.waiting] };
  }

  async decide(_sessionId: string, decision: ApprovalDecisionQuery): Promise<GatewayDecideReply> {
    this.log.push("decide");
    this.decisions.push(decision);
    if (this.failNextDecide) {
      this.failNextDecide = false;
      throw new Error("the Gateway socket closed");
    }
    const replayed = this.saved.get(decision.operationId);
    if (replayed) return replayed;
    const reply: GatewayDecideReply =
      this.refuseWith ??
      (this.waiting.some((item) => item.requestId === decision.requestId)
        ? { kind: "savedDecision" }
        : { kind: "alreadyDecided", reason: "Answered elsewhere: a person answered this request" });
    if (reply.kind === "savedDecision") this.settle(decision.requestId);
    this.saved.set(decision.operationId, reply);
    if (this.loseReply) throw new Error("reply lost after settlement");
    return reply;
  }

  /** Another client's answer lands at Central. */
  settle(requestId: string): void {
    this.waiting = this.waiting.filter((item) => item.requestId !== requestId);
  }
}

interface Recorded {
  readonly events: string[];
  readonly toasts: { readonly title: string; readonly message: string }[];
}

function compose(central: FakeCentral) {
  const recorded: Recorded = { events: [], toasts: [] };
  const events: ApprovalPromptEvents = {
    permissionAsked: (request) => recorded.events.push(`asked ${request.id} save=${request.save !== undefined}`),
    permissionReplied: (_sessionId, requestId, reply) => recorded.events.push(`replied ${requestId} ${reply}`),
    formCreated: (form) => recorded.events.push(`form ${form.id}`),
    formReplied: (_sessionId, formId) => recorded.events.push(`form-replied ${formId}`),
    formCancelled: (_sessionId, formId) => recorded.events.push(`form-cancelled ${formId}`),
    toast: (title, message) => recorded.toasts.push({ title, message }),
  };
  const indicators: string[] = [];
  let minted = 0;
  const controller = createSessionApprovalController({
    gateway: central,
    setApprovalState: (state) => indicators.push(state.kind),
    events,
    trace: () => {},
    mintOperationId: () => `op-${++minted}`,
  });
  return { controller, recorded, indicators };
}

const signal = new AbortController().signal;

function reply(path: string, body: unknown, method = "POST"): Request {
  return new Request(`http://shim.invalid${path}`, {
    method,
    headers: { "content-type": "application/json" },
    body: JSON.stringify(body),
  });
}

async function listed(response: Response): Promise<unknown[]> {
  return ((await response.json()) as { readonly data: unknown[] }).data;
}

describe("the session approval controller (R51)", () => {
  test("a waiting approval is listed from Central and Allow once is sent and cleared", async () => {
    // Arrange
    const central = new FakeCentral([runTests]);
    const { controller, recorded } = compose(central);

    // Act
    const permissions = await listed(await controller.permissions(SESSION, signal));
    const answered = await controller.replyPermission(
      SESSION,
      "req-a",
      reply(`/api/session/${SESSION}/permission/req-a/reply`, { decision: "once" }),
    );

    // Assert
    expect(permissions).toHaveLength(1);
    expect(answered.status).toBe(204);
    expect(central.decisions).toEqual([
      { requestId: "req-a", operationId: "op-1", answer: { kind: "approval", optionId: 1 } },
    ]);
    expect(recorded.events).toEqual(["asked req-a save=false", "replied req-a once"]);
    expect(await listed(await controller.permissions(SESSION, signal))).toHaveLength(0);
  });

  test("a retry of the same answer keeps its operation id, so Central decides once (approvals/R2)", async () => {
    // Arrange: the first send never reaches an answer.
    const central = new FakeCentral([runTests]);
    const { controller } = compose(central);
    await controller.permissions(SESSION, signal);
    central.failNextDecide = true;
    const send = () =>
      controller.replyPermission(SESSION, "req-a", reply(`/api/session/${SESSION}/permission/req-a/reply`, { decision: "reject" }));

    // Act
    const failed = await send();
    const retried = await send();

    // Assert
    expect(failed.status).toBe(409);
    expect(retried.status).toBe(204);
    expect(central.decisions.map((decision) => decision.operationId)).toEqual(["op-1", "op-1"]);
  });

  /**
   * Sends one question reply while Central's list read after the decision is held open, and says
   * whether the shim answered before that read finished (`R51` case 5).
   */
  async function replyWhileListHeld(
    central: FakeCentral,
    send: () => Promise<Response>,
  ): Promise<{ readonly answeredBeforeRead: boolean; readonly response: Response }> {
    let release!: () => void;
    central.listGate = new Promise((resolve) => (release = resolve));
    let answered = false;
    const pending = send().then((response) => {
      answered = true;
      return response;
    });
    while (central.log.at(-1) !== "list-start") await Promise.resolve();
    for (let turn = 0; turn < 20; turn += 1) await Promise.resolve();
    const answeredBeforeRead = answered;
    release();
    const response = await pending;
    central.listGate = undefined;
    return { answeredBeforeRead, response };
  }

  test("a question answered is gone from Central's list before the shim answers (R51 case 5)", async () => {
    // Arrange
    const central = new FakeCentral([releaseQuestion]);
    const { controller } = compose(central);
    await controller.forms(SESSION, signal);

    // Act
    const { answeredBeforeRead, response } = await replyWhileListHeld(central, () =>
      controller.replyForm(SESSION, "req-q", reply(`/api/session/${SESSION}/form/req-q/reply`, { answer: { "field-1": "v2" } })),
    );

    // Assert: the reply waited for the list read that followed the decision.
    expect(answeredBeforeRead).toBe(false);
    expect(response.status).toBe(204);
    expect(central.log.slice(-3)).toEqual(["decide", "list-start", "list-end"]);
    expect(await listed(await controller.forms(SESSION, signal))).toHaveLength(0);
  });

  test("a question declined is gone from Central's list before the shim answers (R51 case 5)", async () => {
    // Arrange
    const central = new FakeCentral([releaseQuestion]);
    const { controller, recorded } = compose(central);
    await controller.forms(SESSION, signal);

    // Act
    const { answeredBeforeRead, response } = await replyWhileListHeld(central, () =>
      controller.cancelForm(SESSION, "req-q", signal),
    );

    // Assert
    expect(answeredBeforeRead).toBe(false);
    expect(response.status).toBe(204);
    expect(central.decisions.at(-1)?.answer).toEqual({ kind: "question", answer: { kind: "declined" } });
    expect(central.log.slice(-3)).toEqual(["decide", "list-start", "list-end"]);
    expect(recorded.events.at(-1)).toBe("form-cancelled req-q");
    expect(await listed(await controller.forms(SESSION, signal))).toHaveLength(0);
  });

  test("a question reply Central refuses is answered 409 only after Central's list was read again (R51 case 5)", async () => {
    // Arrange
    const central = new FakeCentral([releaseQuestion]);
    const { controller, recorded } = compose(central);
    await controller.forms(SESSION, signal);
    central.refuseWith = { kind: "invalid", reason: "Central refused the answer: a required field is missing" };

    // Act
    const { answeredBeforeRead, response } = await replyWhileListHeld(central, () =>
      controller.replyForm(SESSION, "req-q", reply(`/api/session/${SESSION}/form/req-q/reply`, { answer: {} })),
    );

    // Assert: refused, still waiting, and the person told why.
    expect(answeredBeforeRead).toBe(false);
    expect(response.status).toBe(409);
    expect(central.log.slice(-3)).toEqual(["decide", "list-start", "list-end"]);
    expect(recorded.toasts.at(-1)?.message).toBe("Central refused the answer: a required field is missing");
    expect(await listed(await controller.forms(SESSION, signal))).toHaveLength(1);
  });

  test("an answer after the deadline clears the prompt and says it was too late (approvals/R3)", async () => {
    // Arrange
    const central = new FakeCentral([runTests]);
    const { controller, recorded } = compose(central);
    await controller.permissions(SESSION, signal);
    central.refuseWith = { kind: "tooLate", reason: "Too late: the request ended before this answer" };

    // Act
    const response = await controller.replyPermission(
      SESSION,
      "req-a",
      reply(`/api/session/${SESSION}/permission/req-a/reply`, { decision: "once" }),
    );

    // Assert
    expect(response.status).toBe(204);
    expect(recorded.events.at(-1)).toBe("replied req-a once");
    expect(recorded.toasts.at(-1)?.message).toBe("Too late: the request ended before this answer");
  });

  test("a second client answering first clears the prompt and says so (R51 case 4)", async () => {
    // Arrange
    const central = new FakeCentral([runTests, releaseQuestion]);
    const { controller, recorded } = compose(central);
    await controller.permissions(SESSION, signal);
    await controller.forms(SESSION, signal);

    // Act
    central.settle("req-a");
    central.settle("req-q");
    await controller.sync(SESSION, signal);

    // Assert
    expect(recorded.events.slice(-2)).toEqual(["replied req-a reject", "form-cancelled req-q"]);
    expect(recorded.toasts.map((toast) => toast.title)).toEqual(["Answered elsewhere", "Answered elsewhere"]);
  });

  test("an answer Central refuses as already decided clears the prompt with Central's reason (R51 case 7)", async () => {
    // Arrange: the list still shows the request when this client answers.
    const central = new FakeCentral([runTests]);
    const { controller, recorded } = compose(central);
    await controller.permissions(SESSION, signal);
    central.refuseWith = { kind: "alreadyDecided", reason: "Answered elsewhere: a person answered this request at 10:05" };

    // Act
    const response = await controller.replyPermission(
      SESSION,
      "req-a",
      reply(`/api/session/${SESSION}/permission/req-a/reply`, { decision: "once" }),
    );

    // Assert: the prompt goes and the reason is shown, not OpenCode's bare 409.
    expect(response.status).toBe(204);
    expect(recorded.events.at(-1)).toBe("replied req-a once");
    expect(recorded.toasts).toEqual([
      { title: "Answered elsewhere", message: "Answered elsewhere: a person answered this request at 10:05" },
    ]);
  });

  test("any other refusal keeps the prompt and shows Central's reason with 409", async () => {
    // Arrange
    const central = new FakeCentral([runTests]);
    const { controller, recorded } = compose(central);
    await controller.permissions(SESSION, signal);
    central.refuseWith = { kind: "operationConflict", reason: "This decision's id was already used" };

    // Act
    const response = await controller.replyPermission(
      SESSION,
      "req-a",
      reply(`/api/session/${SESSION}/permission/req-a/reply`, { decision: "once" }),
    );

    // Assert
    expect(response.status).toBe(409);
    expect(recorded.events).toEqual(["asked req-a save=false"]);
    expect(recorded.toasts).toEqual([{ title: "Answer not saved", message: "This decision's id was already used" }]);
  });

  test("the prompts OpenCode's store holds follow what the screen was told, in the order it was told (R53)", async () => {
    // Arrange: OpenCode's store takes the served list, appends each asked request, and drops
    // each replied or cancelled one (`data.ts` permission.asked, form.created, removePermission).
    const deployCheck: WaitingRequest = { ...runTests, requestId: "req-b", title: "Deploy" };
    const central = new FakeCentral([runTests, releaseQuestion]);
    const { controller } = compose(central);
    const shown = (): readonly string[][] => [
      controller.shownPermissions(SESSION).map((request) => request.id),
      controller.shownForms(SESSION).map((form) => form.id),
    ];
    const answer = (requestId: string, decision: "once" | "reject") =>
      controller.replyPermission(
        SESSION,
        requestId,
        reply(`/api/session/${SESSION}/permission/${requestId}/reply`, { decision }),
      );

    // Act
    const beforeRead = shown();
    const served = await listed(await controller.permissions(SESSION, signal));
    const heldAfterServing = controller.shownPermissions(SESSION);
    await controller.forms(SESSION, signal);
    const afterRead = shown();
    central.waiting = [deployCheck, ...central.waiting];
    await controller.sync(SESSION, signal);
    const afterAsked = shown();
    central.refuseWith = { kind: "operationConflict", reason: "This decision's id was already used" };
    await answer("req-a", "once");
    const afterRefused = shown();
    central.refuseWith = undefined;
    await answer("req-a", "reject");
    const afterAnswered = shown();
    central.settle("req-q");
    await controller.sync(SESSION, signal);
    const afterElsewhere = shown();

    // Assert
    expect(beforeRead).toEqual([[], []]);
    // OpenCode's store holds exactly the list it was served.
    expect(heldAfterServing).toEqual(served as never);
    expect(afterRead).toEqual([["req-a"], ["req-q"]]);
    // A request asked after the list was read is appended, not put in Central's order.
    expect(afterAsked).toEqual([["req-a", "req-b"], ["req-q"]]);
    expect(afterRefused).toEqual([["req-a", "req-b"], ["req-q"]]);
    expect(afterAnswered).toEqual([["req-b"], ["req-q"]]);
    expect(afterElsewhere).toEqual([["req-b"], []]);
  });

  test("a waiting approval is never answered without a person's reply (R51 case 8)", async () => {
    // Arrange
    const central = new FakeCentral([runTests]);
    const { controller } = compose(central);

    // Act: the screen reads and re-reads the list; nobody answers.
    await controller.permissions(SESSION, signal);
    for (let tick = 0; tick < 5; tick += 1) await controller.sync(SESSION, signal);

    // Assert
    expect(central.decisions).toEqual([]);
    expect(central.waiting).toHaveLength(1);
  });
});

for (const item of [runTests, releaseQuestion]) {
  for (const elsewhere of [false, true]) {
    test(`lost ${item.kind} reply replays the original operation after list removal (elsewhere=${elsewhere})`, async () => {
      const central = new FakeCentral([item]);
      const { controller, recorded, indicators } = compose(central);
      const permission = item.kind === "providerApproval";
      const refresh = () => permission ? controller.permissions(SESSION, signal) : controller.forms(SESSION, signal);
      const shown = () => permission ? controller.shownPermissions(SESSION) : controller.shownForms(SESSION);
      const answer = () => permission
        ? controller.replyPermission(SESSION, item.requestId, reply("/", { decision: "once" }))
        : controller.cancelForm(SESSION, item.requestId, signal);
      await refresh();
      if (elsewhere) central.settle(item.requestId);
      central.loseReply = true;

      expect((await answer()).status).toBe(409);
      expect(central.waiting).toHaveLength(0);
      expect(shown()).toHaveLength(1);
      expect(await listed(await refresh())).toHaveLength(1);
      expect(shown()).toHaveLength(1);
      expect(indicators.at(-1)).toBe(permission ? "waitingApproval" : "waitingQuestion");

      expect((await answer()).status).toBe(204);
      expect(central.decisions.map((decision) => decision.operationId)).toEqual(["op-1", "op-1"]);
      expect(shown()).toHaveLength(0);
      expect(indicators.at(-1)).toBe("none");
      expect(recorded.toasts.some((toast) => toast.title === "Answered elsewhere")).toBe(elsewhere);
    });
  }
}

test("a missing previously shown request cannot be acknowledged on an unreadable list", async () => {
  const central = new FakeCentral([runTests]);
  const { controller, recorded } = compose(central);
  await controller.permissions(SESSION, signal);
  central.settle(runTests.requestId);
  await controller.sync(SESSION, signal);
  central.list = async () => { throw new Error("offline"); };
  const response = await controller.replyPermission(SESSION, runTests.requestId, reply("/", { decision: "once" }));
  expect(response.status).toBe(409);
  expect(recorded.toasts.at(-1)).toEqual({ title: "Answer not saved", message: "Approvals service is unavailable" });
  expect(central.decisions).toHaveLength(0);
});

test("an unreadable retry list keeps the prompt held while the original reply is in flight", async () => {
  const central = new FakeCentral([runTests]);
  const { controller } = compose(central);
  const admitted = Promise.withResolvers<void>();
  const outcome = Promise.withResolvers<GatewayDecideReply>();
  central.decide = async () => {
    central.settle(runTests.requestId);
    admitted.resolve();
    return outcome.promise;
  };
  await controller.permissions(SESSION, signal);
  const send = () => controller.replyPermission(SESSION, runTests.requestId, reply("/", { decision: "once" }));
  const first = send();
  await admitted.promise;
  await controller.sync(SESSION, signal);
  central.list = async () => { throw new Error("offline"); };

  expect((await send()).status).toBe(409);
  expect(controller.shownPermissions(SESSION).map((item) => item.id)).toEqual([runTests.requestId]);
  outcome.resolve({ kind: "savedDecision" });
  expect((await first).status).toBe(204);
  expect(controller.shownPermissions(SESSION)).toEqual([]);
});
