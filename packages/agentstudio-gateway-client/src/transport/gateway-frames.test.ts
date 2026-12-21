import { isDeepStrictEqual } from "node:util";
import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { Schema } from "#gateway/effect-runtime";
import { decodeDecimalCursor, parseWireJson } from "#gateway/contract/exact-u64";
import { OrderedRecord, RouterFollowFrame, RouterPageResponse } from "#gateway/contract/generated-contract";
import {
  deepStrictWireEqual,
  receiveGatewayFrames,
  type GatewayFrame,
  type GatewayTarget,
} from "#gateway/transport/gateway-frames";

const target: GatewayTarget = {
  endpoint: { serviceId: "00000000-0000-4000-8000-000000000001", endpointId: "claude-local" },
  sessionId: "ses_fixture",
};
const requestId = "contract-test";

function isInputObject(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

function record(sequence: bigint, text = "text"): string {
  return `{"sequence":${sequence},"event":{"kind":"itemStarted","item":{"itemId":"msg_${sequence}","kind":{"kind":"notice"},"text":${JSON.stringify(text)}}}}`;
}

function frame(event: string, data: string): string {
  return `event: ${event}\ndata: ${data}\n\n`;
}

function cursor(sequence: bigint, epoch = 1n): string {
  return JSON.stringify({ epoch: epoch.toString(), sequence: sequence.toString() });
}

function item(phase: "history" | "live", sequence: bigint, text?: string): string {
  return frame(
    "item",
    `{"phase":"${phase}","cursor":${cursor(sequence)},"record":${record(sequence, text)}}`,
  );
}

function result(...events: readonly string[]): string {
  const body = `{"target":${JSON.stringify(target)},"generation":{"serviceEpoch":"00000000-0000-4000-8000-000000000002","generation":1},"attached":true,"events":[${events.join(",")}],"endReason":"deadlineReached","continuationGap":true,"epoch":1}`;
  const content = [{ type: "text", text: body }];
  return frame(
    "result",
    `{"jsonrpc":"2.0","id":"${requestId}","result":{"content":${JSON.stringify(content)},"isError":false,"structuredContent":${body}}}`,
  );
}

function frames(...chunks: readonly string[]): AsyncGenerator<GatewayFrame> {
  const encoder = new TextEncoder();
  return receiveGatewayFrames(
    new ReadableStream({
      start(controller): void {
        for (const chunk of chunks) controller.enqueue(encoder.encode(chunk));
        controller.close();
      },
    }),
    requestId,
    target,
  );
}

test("reads original Router Rust serde witnesses without JS integer rounding", (): void => {
  const raw = readFileSync(
    new URL(
      "../../../../crates/agentstudio-gateway-contract/contract/router-event-witnesses.json",
      import.meta.url,
    ),
    "utf8",
  );
  const witnesses = Schema.decodeUnknownSync(Schema.Array(OrderedRecord), {
    onExcessProperty: "error",
  })(parseWireJson(raw));
  expect(witnesses.map((entry) => entry.event.kind)).toEqual([
    "itemStarted",
    "turnStarted",
    "itemStarted",
    "itemUpdated",
    "itemCompleted",
    "turnEnded",
    "itemStarted",
    "resyncRequired",
  ]);
  expect(witnesses.slice(0, 3).map((entry) => entry.sequence)).toEqual([
    9_007_199_254_740_991n,
    9_007_199_254_740_992n,
    9_007_199_254_740_993n,
  ]);
  expect(witnesses.at(-1)).toEqual({
    sequence: 18_446_744_073_709_551_615n,
    event: { kind: "resyncRequired", replayEpoch: 18_446_744_073_709_551_615n },
  });
  for (const invalid of ["-1", "1.0", "1e2", "18446744073709551616"]) {
    expect(() => parseWireJson(`{"sequence":${invalid}}`)).toThrow();
    expect(() => decodeDecimalCursor(invalid)).toThrow();
  }
});

test("only the explicit marker completes history and a result-only suffix is published once", async (): Promise<void> => {
  const beforeCut = await Array.fromAsync(frames(item("history", 99n), result(record(99n))));
  const afterCut = await Array.fromAsync(
    frames(
      item("history", 99n),
      frame("snapshotEnd", `{"cursor":${cursor(99n)}}`),
      item("live", 100n),
      result(record(99n), record(100n), record(101n), record(102n)),
    ),
  );

  expect(beforeCut.map((entry) => entry.kind)).toEqual(["history", "ended"]);
  expect(afterCut.map((entry) => entry.kind)).toEqual([
    "history",
    "snapshotEnd",
    "live",
    "resultSuffix",
    "ended",
  ]);
  expect(afterCut.at(3)).toMatchObject({ records: [{ sequence: 101n }, { sequence: 102n }] });
});

test("rejects an entire terminal suffix if its replay diverges, rewinds cursor or contains malformed data", async (): Promise<void> => {
  for (const [final, reason] of [
    [result(record(99n, "different")), "Divergent terminal replay"],
    [result(record(100n), record(98n)), "unordered or divergent"],
    [
      result(record(100n), '{"sequence":101,"event":{"kind":"unknown"}}'),
      "Malformed Gateway terminal record",
    ],
  ] as const) {
    const seen: GatewayFrame[] = [];
    const read = async (): Promise<void> => {
      for await (const observed of frames(
        item("history", 99n),
        frame("snapshotEnd", `{"cursor":${cursor(99n)}}`),
        final,
      )) {
        seen.push(observed);
      }
    };
    await expect(read()).rejects.toThrow(reason);
    expect(seen.map((entry) => entry.kind)).toEqual(["history", "snapshotEnd"]);
  }
});

test("R1/R4: accepts sparse strictly-increasing sequences while preserving nested tool input numbers untouched", async (): Promise<void> => {
  const routerItemJson = JSON.stringify({
    id: "item_raw_num",
    turn: "turn-1",
    order: "9007199254740993",
    firstSeenAtMs: 1700000000000,
    body: {
      kind: "assistant",
      group: { id: "grp-1", order: "9007199254740993" },
      body: {
        kind: "toolCall",
        call: {
          sourceName: { cut: false, text: "probe" },
          kind: "other",
          action: {
            kind: "other",
            input: {
              kind: "value",
              value: { epoch: 7, sequence: 9007199254740991, afterSequence: 42 },
            },
          },
          state: { kind: "completed", output: { cut: false, text: "ok" } },
          locations: [],
        },
      },
    },
  });
  const sparseFirst = frame(
    "item",
    `{"phase":"history","cursor":${cursor(9_007_199_254_740_992n)},"record":{"sequence":9007199254740992,"event":{"kind":"sessionItem","item":${routerItemJson}}}}`,
  );
  const sparseSecond = item("history", 9_007_199_254_741_005n, "after sparse gap");
  const observed = await Array.fromAsync(
    frames(
      sparseFirst,
      sparseSecond,
      frame("snapshotEnd", `{"cursor":${cursor(9_007_199_254_741_005n)}}`),
      item("live", 9_007_199_254_741_020n, "sparse live"),
      frame("ended", '{"reason":"completed"}'),
    ),
  );
  expect(observed.map((entry) => entry.kind)).toEqual([
    "history",
    "history",
    "snapshotEnd",
    "live",
    "ended",
  ]);
  const first = observed[0];
  expect(first?.kind).toBe("history");
  if (first?.kind === "history" && first.record.event.kind === "sessionItem") {
    const body = first.record.event.item.body;
    expect(body.kind).toBe("assistant");
    if (
      body.kind === "assistant" &&
      body.body.kind === "toolCall" &&
      body.body.call.action.kind === "other" &&
      body.body.call.action.input.kind === "value"
    ) {
      const value = body.body.call.action.input.value;
      if (!isInputObject(value)) throw new Error("Expected a tool input object");
      expect(typeof value.epoch).toBe("number");
      expect(value.epoch).toBe(7);
      expect(typeof value.sequence).toBe("number");
      expect(value.sequence).toBe(9007199254740991);
      expect(typeof value.afterSequence).toBe("number");
      expect(value.afterSequence).toBe(42);
    }
  }
  // Divergent replay at an existing sparse position must still fail.
  await expect(
    Array.fromAsync(
      frames(
        item("history", 10n, "original"),
        item("history", 25n, "next"),
        item("history", 10n, "mutated"),
        frame("ended", '{"reason":"completed"}'),
      ),
    ),
  ).rejects.toThrow("Divergent replay");
  // Out-of-order backwards sequence must still fail.
  await expect(
    Array.fromAsync(
      frames(
        item("history", 10n, "first"),
        item("history", 25n, "second"),
        item("history", 18n, "backwards"),
        frame("ended", '{"reason":"completed"}'),
      ),
    ),
  ).rejects.toThrow("cursor ordering");
});

test("gw/DEL-02: a live piece after the cut and each honest ending decode as their own frames", async (): Promise<void> => {
  const piece =
    '{"fromByte":3,"itemId":"item-b","kind":"textAddition","ordinal":3,"partId":"part-1","partRevision":3,"text":"lo"}';
  for (const reason of ["continue", "startAgain", "stop", "notAdmitted", "lost"] as const) {
    const observed = await Array.fromAsync(
      frames(
        frame("snapshotEnd", `{"cursor":${cursor(0n)}}`),
        frame("livePiece", `{"frame":${piece}}`),
        frame("ended", `{"reason":"${reason}"}`),
      ),
    );
    expect(observed.map((entry) => entry.kind)).toEqual(["snapshotEnd", "livePiece", "ended"]);
    const shown = observed[1];
    if (shown?.kind !== "livePiece") throw new Error("Expected the live piece");
    expect(shown.frame).toEqual(JSON.parse(piece));
    expect(observed.at(-1)).toEqual({ kind: "ended", reason });
  }
  await expect(
    Array.fromAsync(
      frames(frame("livePiece", `{"frame":${piece}}`), frame("ended", '{"reason":"stop"}')),
    ),
  ).rejects.toThrow("before the cut");
});

test("R5: rejects protocolError SSE frames and frames exceeding 512 KiB with zero partial output", async (): Promise<void> => {
  await expect(
    Array.fromAsync(
      frames(
        frame("protocolError", '{"code":"frameTooLarge","message":"Item exceeded 512 KiB limit"}'),
      ),
    ),
  ).rejects.toThrow("ProtocolError");
  const over512KiB = "a".repeat(512 * 1024 + 1);
  await expect(Array.fromAsync(frames(frame("heartbeat", over512KiB)))).rejects.toThrow(
    "too large",
  );
});

test("rejects early EOF, byte overflow and out-of-phase items, and accepts one explicit gap", async (): Promise<void> => {
  await expect(Array.fromAsync(frames(item("history", 99n)))).rejects.toThrow("ConnectionLost");
  await expect(Array.fromAsync(frames(item("live", 100n)))).rejects.toThrow("phase");
  await expect(Array.fromAsync(frames(frame("heartbeat", "é".repeat(524_289))))).rejects.toThrow(
    "too large",
  );
  const gap = frame("gap", `{"cursor":${cursor(99n)},"reason":"lag"}`);
  await expect(Array.fromAsync(frames(gap, gap))).rejects.toThrow("after its terminal frame");
  expect(await Array.fromAsync(frames(gap))).toEqual([
    { kind: "gap", cursor: { epoch: 1n, sequence: 99n }, reason: "lag" },
  ]);
});

test("accepts a required null cursor only for an oversized gap before the first position", async (): Promise<void> => {
  const unpositioned = frame("gap", '{"cursor":null,"reason":"eventTooLarge"}');
  expect(await Array.fromAsync(frames(unpositioned))).toEqual([
    { kind: "gap", cursor: null, reason: "eventTooLarge" },
  ]);
  await expect(Array.fromAsync(frames(frame("gap", '{"reason":"eventTooLarge"}')))).rejects.toThrow(
    "cursor",
  );
  await expect(
    Array.fromAsync(frames(frame("gap", '{"cursor":null,"reason":"lag"}'))),
  ).rejects.toThrow("invalid reason");
  await expect(Array.fromAsync(frames(item("history", 99n), unpositioned))).rejects.toThrow(
    "established position",
  );
  await expect(
    Array.fromAsync(frames(frame("snapshotEnd", `{"cursor":${cursor(99n)}}`), unpositioned)),
  ).rejects.toThrow("established position");
  expect(
    await Array.fromAsync(
      frames(
        item("history", 99n),
        frame("gap", `{"cursor":${cursor(99n)},"reason":"eventTooLarge"}`),
      ),
    ),
  ).toMatchObject([
    { kind: "history" },
    { kind: "gap", cursor: { epoch: 1n, sequence: 99n }, reason: "eventTooLarge" },
  ]);
});

test("F3 (R4): preserves raw nested integer literals beyond MAX_SAFE_INTEGER losslessly while keeping wire u64 paths bigint", async (): Promise<void> => {
  const payload = `{"cursor":{"epoch":"1","sequence":"9007199254740993"},"phase":"history","record":{"sequence":9007199254740993,"event":{"kind":"sessionItem","item":{"id":"item_unsafe_num","turn":"t1","order":"1","firstSeenAtMs":1700000000000,"body":{"kind":"assistant","group":{"id":"grp_unsafe","order":"1"},"body":{"kind":"toolCall","call":{"kind":"other","sourceName":{"cut":false,"text":"raw_id_tool"},"action":{"kind":"other","input":{"kind":"value","value":{"sequence":9007199254740993,"negativeUnsafe":-9007199254740993,"safeMax":9007199254740991}}},"locations":[],"state":{"kind":"completed"}}}}}}}}`;
  const decoded = await Array.fromAsync(
    frames(
      frame("item", payload),
      frame("snapshotEnd", '{"cursor":{"epoch":"1","sequence":"9007199254740993"}}'),
      frame("ended", '{"reason":"completed"}'),
    ),
  );
  const first = decoded[0];
  expect(first?.kind).toBe("history");
  if (first?.kind === "history" && first.record.event.kind === "sessionItem") {
    // Wire u64 sequence is exact bigint.
    expect(first.cursor.sequence).toBe(9007199254740993n);
    expect(first.record.sequence).toBe(9007199254740993n);
    // Nested tool input beyond MAX_SAFE_INTEGER preserves exact digits (never rounded to 9007199254740992!).
    const body = first.record.event.item.body;
    expect(body.kind).toBe("assistant");
    if (body.kind === "assistant" && body.body.kind === "toolCall" && body.body.call.action.kind === "other" && body.body.call.action.input.kind === "value") {
      const value = body.body.call.action.input.value;
      if (!isInputObject(value)) throw new Error("Expected a tool input object");
      expect(value.sequence).toBe("9007199254740993");
      expect(value.negativeUnsafe).toBe("-9007199254740993");
      expect(value.safeMax).toBe(9007199254740991);
    }
  }
});

test("page and saved follow event retain the sender alias and large message reference", () => {
  // Arrange
  const fields = {
    displayAlias: "msg_sender",
    bodyRef: {
      blobId: "01890f2e-7b4c-7cc0-98c4-000000000006",
      fullBytes: "8192",
      mediaType: "text/plain",
      name: "prompt.txt",
      partOrder: 0,
      sha256Hex: "a".repeat(64),
    },
  };
  const directory = new URL(
    "../../../../crates/agentstudio-gateway-contract/contract/router-read-contract/",
    import.meta.url,
  );
  function drivenExample(file: string, name: string): unknown {
    const raw = readFileSync(new URL(file, directory), "utf8");
    const examples = Schema.decodeUnknownSync(
      Schema.Struct({ examples: Schema.Array(Schema.Struct({ name: Schema.String, value: Schema.Unknown })) }),
    )(JSON.parse(raw)).examples;
    const example = examples.find((entry) => entry.name === name);
    if (!example) throw new Error(`Missing Router example ${name}`);
    return JSON.parse(JSON.stringify(example.value), (key, value) =>
      key === "body" && value?.kind === "message" ? { ...value, ...fields } : value,
    );
  }

  // Act
  const page = Schema.decodeUnknownSync(RouterPageResponse, { onExcessProperty: "error" })(
    drivenExample("PageResponse.fixtures.json", "newest-page"),
  );
  const follow = Schema.decodeUnknownSync(RouterFollowFrame, { onExcessProperty: "error" })(
    drivenExample("FollowFrame.fixtures.json", "saved-event"),
  );

  // Assert
  const item = { body: { kind: "user", body: fields } };
  expect(page).toMatchObject({ kind: "ok", body: { items: [item] } });
  expect(follow).toMatchObject({ kind: "event", record: { payload: { item } } });
});

test("wire comparison matches strict equality on plain records, primitives and sparse arrays", (): void => {
  const cases: readonly [unknown, unknown][] = [
    [null, null], [undefined, null], [false, false], [0, -0], [NaN, NaN], [1n, 1], [1n, 1n],
    [[], {}], [[1], [1, 2]], [Array(1), [undefined]], [Array(2), Array(2)],
    [{}, { more: undefined }], [{ a: 1 }, { b: 1 }], [{}, Object.create(null)],
    [{ sequence: 5n, text: ["a"] }, { text: ["a"], sequence: 5n }],
    [{ nested: [{ text: "a" }] }, { nested: [{ text: "b" }] }],
  ];
  for (const [left, right] of cases)
    expect(deepStrictWireEqual(left, right)).toBe(isDeepStrictEqual(left, right));
});

test("distinct exotic objects fail closed even with identical contents", (): void => {
  for (const make of [() => new Date(0), () => new Map(), () => new Set(), () => /x/, () => Uint8Array.of(1)])
    expect(deepStrictWireEqual(make(), make())).toBe(false);
});

test("two independently decoded OrderedRecord copies are a legitimate replay", (): void => {
  const decode = Schema.decodeUnknownSync(OrderedRecord);
  const wire = record(9_007_199_254_740_993n);
  const first = decode(parseWireJson(wire));
  const replay = decode(parseWireJson(wire));
  expect(first).not.toBe(replay);
  expect(deepStrictWireEqual(first, replay)).toBe(true);
});
