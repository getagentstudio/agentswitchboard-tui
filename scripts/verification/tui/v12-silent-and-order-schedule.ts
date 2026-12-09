import { rmSync } from "node:fs";
import { join } from "node:path";
import {
  appTrace,
  must,
  TerminalHarness,
  until,
  type Executable,
} from "./fixture-terminal.ts";
import {
  makeSimpleHistory,
  startScriptedUnixGateway,
  writeFaultPlugin,
  type ScriptedRecord,
} from "./scripted-unix-gateway.ts";
import { allocateRuntimeDir } from "./v12-compiled-schedules.ts";

/**
 * Compiled Schedule G (F5 / V12):
 * 1. Out-of-order / skipped-middle confirmation refusal: while marker `mk_1_2` (`[20, 40]`) is
 *    open, submit both a future-nonce skipped-range answer (`mk_1_3`, `[40, 60]`) and a wrong-range
 *    answer (`mk_1_2`, `[40, 60]`) and assert BOTH are rejected with `confirmedPosition` still `"20"`.
 * 2. Silent/missing witness recovery: suppress the stock plugin's `witnessAnswer` for `mk_1_2` once
 *    via a test-only extra plugin wrapper (ZERO production flags!), observe the real `WitnessTracker`
 *    600 ms timeout (`witness-stale` reason `"witness-timeout"`), verify `confirmedPosition` never
 *    advanced before timeout, and confirm clean gen-2 repair to `confirmedPosition: "40"`!
 */
export async function runCompiledV12SilentAndOrderSchedule(
  app: Executable,
  outputDir: string,
): Promise<{
  readonly outcomes: readonly string[];
  readonly scheduleGStep: Record<string, unknown>;
}> {
  const temporary = allocateRuntimeDir(outputDir, "v12g-");
  const evidence = join(outputDir, "compiled-v12-g");
  let terminal: TerminalHarness | undefined;
  let gwG: ReturnType<typeof startScriptedUnixGateway> | undefined;

  try {
    terminal = new TerminalHarness(app, temporary, evidence);
    const sockG = join(temporary, "v12g.sock");
    const initialG = makeSimpleHistory();
    gwG = startScriptedUnixGateway({ socketPath: sockG, history: initialG });

    const silentOrderPlugin = writeFaultPlugin(
      join(temporary, "v12-silent-and-order"),
      `export default {
  id: "v12.fault.silentAndOrder",
  setup(ctx) {
    const rawRpc = ctx.client.rpc.bind(ctx.client);
    const directRpc = rawRpc({
      id: "switchboard.stage1",
      methods: { witnessAnswer: { input: {}, output: {} } },
    });
    let suppressedOnce = false;
    ctx.client.rpc = (contract) => {
      const handle = rawRpc(contract);
      if (contract.id !== "switchboard.stage1") return handle;
      return {
        ...handle,
        witnessAnswer(input) {
          if (!suppressedOnce && input.markerNonce === "mk_1_2") {
            suppressedOnce = true;
            // Silence the stock plugin once on mk_1_2 to prove real 600ms timeout + gen-2 repair.
            return new Promise(() => {});
          }
          return handle.witnessAnswer(input);
        },
      };
    };
    let probedOrder = false;
    ctx.data.on("rpc.switchboard.stage1.witnessCheck", (ev) => {
      const c = ev.data;
      if (probedOrder || c.markerNonce !== "mk_1_2") return;
      probedOrder = true;
      const base = {
        sessionId: c.sessionId,
        machineId: c.machineId,
        consumerId: c.consumerId,
        linkId: c.linkId,
        attachmentId: c.attachmentId,
        historyId: c.historyId,
        generation: c.generation,
        matched: true,
        actualDigest: c.expectDigest,
      };
      // 1. Out-of-order future nonce skipping [20, 40] -> [40, 60] MUST be refused.
      void directRpc.witnessAnswer({
        ...base,
        markerNonce: "mk_1_3",
        rangeStart: "40",
        rangeEnd: "60",
        detail: "out-of-order-future-nonce",
      });
      // 2. Active nonce with skipped-middle range [40, 60] MUST be refused.
      void directRpc.witnessAnswer({
        ...base,
        markerNonce: c.markerNonce,
        rangeStart: "40",
        rangeEnd: "60",
        detail: "out-of-order-wrong-range",
      });
    });
  },
};
`,
    );

    const paneG = terminal.launch("v12-schedule-g", sockG, [
      "--extra-plugin",
      silentOrderPlugin,
    ]);
    await terminal.visible(
      paneG,
      "v12-g-initial",
      "V12 witnessed history row",
      "Link: connected",
    );
    await until(
      "compiled V12 Schedule G initial cut-20 witness-answer",
      (): Record<string, unknown> | undefined =>
        appTrace(paneG).find(
          (ev) =>
            ev.kind === "witness-answer" &&
            ev.matched === true &&
            ev.accepted === true &&
            ev.confirmedPosition === "20" &&
            Number(ev.generation ?? 0) === 1,
        ),
    );

    const live40: ScriptedRecord = {
      sequence: 40n,
      event: {
        kind: "sessionItem",
        item: {
          id: "v12g_a2",
          turn: "t2",
          order: "3",
          firstSeenAtMs: 1_700_000_000_010,
          body: {
            kind: "assistant",
            group: { id: "v12g_grp_2", order: "3" },
            body: { kind: "message", text: { cut: false, text: "V12 silent-witness healed row 40" } },
          },
        },
      },
    };
    gwG.setHistory([...initialG, live40]);
    gwG.pushLive(live40);

    const recoveredG = await until(
      "compiled V12 Schedule G gen-2 repair after witness-timeout",
      (): Record<string, unknown> | undefined =>
        appTrace(paneG).find(
          (ev) =>
            ev.kind === "witness-answer" &&
            ev.matched === true &&
            ev.accepted === true &&
            ev.positionFrozen === false &&
            ev.confirmedPosition === "40" &&
            Number(ev.generation ?? 0) >= 2,
        ),
    );
    await terminal.visible(
      paneG,
      "v12-g-healed-40",
      "V12 witnessed history row",
      "V12 silent-witness healed row 40",
    );
    await terminal.detach(paneG);
    gwG.stop();
    gwG = undefined;

    const traceG = appTrace(paneG);
    const outOfOrderNonce = traceG.find(
      (ev) =>
        ev.kind === "witness-answer" &&
        ev.markerNonce === "mk_1_3" &&
        ev.accepted === false &&
        ev.confirmedPosition === "20",
    );
    const outOfOrderRange = traceG.find(
      (ev) =>
        ev.kind === "witness-answer" &&
        ev.markerNonce === "mk_1_2" &&
        ev.accepted === false &&
        ev.confirmedPosition === "20",
    );
    const timeoutStaleIdx = traceG.findIndex(
      (ev) =>
        ev.kind === "witness-stale" &&
        ev.reason === "witness-timeout" &&
        ev.refreshNow === true,
    );
    const healedIdx = traceG.findIndex(
      (ev) =>
        ev.kind === "witness-answer" &&
        ev.matched === true &&
        ev.accepted === true &&
        ev.confirmedPosition === "40" &&
        Number(ev.generation ?? 0) >= 2,
    );
    const errorsG = traceG.filter((ev) => ev.kind === "tui-error");
    must(
      outOfOrderNonce !== undefined && outOfOrderRange !== undefined,
      `Schedule G missing out-of-order refusals: ${JSON.stringify(traceG)}`,
    );
    must(
      timeoutStaleIdx >= 0 && healedIdx > timeoutStaleIdx,
      `Schedule G missing witness-timeout -> gen-2 recovery order: timeout=${timeoutStaleIdx} healed=${healedIdx}`,
    );
    must(
      errorsG.length === 0,
      `Schedule G emitted unexpected tui-error(s): ${JSON.stringify(errorsG)}`,
    );

    const scheduleGStep = {
      step: "compiled-v12-schedule-g-silent-timeout-and-out-of-order",
      outOfOrderNonce,
      outOfOrderRange,
      timeoutStaleIdx,
      healedIdx,
      recoveredG,
    };
    return {
      outcomes: [
        `V12 compiled Schedule G (F5): refused out-of-order future nonce & skipped-middle range at pos=20, silent witness timed out (${timeoutStaleIdx}<${healedIdx}), gen=${String(recoveredG.generation)} healed to confirmedPosition=40`,
      ],
      scheduleGStep,
    };
  } finally {
    gwG?.stop();
    try {
      terminal?.stop();
    } finally {
      rmSync(temporary, { recursive: true, force: true });
    }
  }
}
