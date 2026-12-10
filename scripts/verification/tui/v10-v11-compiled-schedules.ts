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
  type ScriptedRecord,
} from "./scripted-unix-gateway.ts";
import { allocateRuntimeDir } from "./v12-compiled-schedules.ts";

function makeFollowupRow(sequence: bigint, id: string, text: string): ScriptedRecord {
  return {
    sequence,
    event: {
      kind: "sessionItem",
      item: {
        id,
        turn: "t2",
        order: "3",
        firstSeenAtMs: 1_700_000_000_010,
        body: {
          kind: "assistant",
          group: { id: `${id}_grp`, order: "3" },
          body: { kind: "message", text: { cut: false, text } },
        },
      },
    },
  };
}

function extractLinkFooterLine(screen: string): string {
  const line = screen
    .split("\n")
    .map((entry) => entry.trim())
    .find((entry) => entry.includes("Link:"));
  return line ?? "";
}

/**
 * Compiled V10 (Schedule E: screen SSE stream drop -> open-tab reload & gen-2 witness)
 * and compiled V11 (Schedule F: Link footer transitions connected -> reconnecting ->
 * catching up -> connected -> lost with retained rows).
 */
export async function runCompiledV10AndV11Schedules(
  app: Executable,
  outputDir: string,
): Promise<{
  readonly outcomes: readonly string[];
  readonly v10v11Steps: readonly Record<string, unknown>[];
}> {
  const outcomes: string[] = [];
  const v10v11Steps: Record<string, unknown>[] = [];
  const temporary = allocateRuntimeDir(outputDir, "v10-");
  const evidence = join(outputDir, "compiled-v10-v11");
  let terminal: TerminalHarness | undefined;
  let gwE: ReturnType<typeof startScriptedUnixGateway> | undefined;
  let gwF: ReturnType<typeof startScriptedUnixGateway> | undefined;

  try {
    terminal = new TerminalHarness(app, temporary, evidence);

    // Schedule E (R27 / V10): TWO open session tabs (ses_fixture + ses_second).
    // Drop compiled agstui's OWN screen SSE stream (NOT gateway) via SIGUSR2
    // -> verify same PID stays alive, OpenCode reconnects /api/event, voids gen-1 on BOTH tabs,
    // reloads BOTH open tabs via GET /api/session/:id/message (pageRequests 1 -> 2 on each),
    // and confirms fresh gen-2 digests at pos=30 on BOTH tabs with 0 tui-errors!
    const sockE = join(temporary, "v10e.sock");
    const initialTab1 = makeSimpleHistory();
    const initialTab2: ScriptedRecord[] = [
      {
        sequence: 10n,
        event: {
          kind: "sessionItem",
          item: {
            id: "tab2_u1",
            turn: "t_tab2",
            order: "1",
            firstSeenAtMs: 1_700_000_000_000,
            body: {
              kind: "user",
              body: { kind: "message", sender: "", text: { cut: false, text: "Tab 2 initial prompt" } },
            },
          },
        },
      },
      {
        sequence: 20n,
        event: {
          kind: "sessionItem",
          item: {
            id: "tab2_a1",
            turn: "t_tab2",
            order: "2",
            firstSeenAtMs: 1_700_000_000_001,
            body: {
              kind: "assistant",
              group: { id: "tab2_grp_1", order: "2" },
              body: { kind: "message", text: { cut: false, text: "Tab 2 initial assistant row" } },
            },
          },
        },
      },
    ];
    gwE = startScriptedUnixGateway({
      socketPath: sockE,
      history: initialTab1,
      sessionHistories: {
        ses_fixture: initialTab1,
        ses_second: initialTab2,
      },
    });
    const paneE = terminal.launch("v10-schedule-e", sockE, ["--extra-session", "ses_second"]);
    await terminal.visible(
      paneE,
      "v10-initial-cut20",
      "V12 witnessed history row",
      "Link: connected",
    );
    const initialAnswerTab1 = await until(
      "compiled V10 Schedule E tab-1 initial gen-1 cut-20 witness-answer",
      (): Record<string, unknown> | undefined =>
        appTrace(paneE).find(
          (ev) =>
            ev.kind === "witness-answer" &&
            ev.sessionId === "ses_fixture" &&
            ev.matched === true &&
            ev.accepted === true &&
            ev.positionFrozen === false &&
            ev.confirmedPosition === "20" &&
            Number(ev.generation ?? 0) === 1,
        ),
    );
    const initialAnswerTab2 = await until(
      "compiled V10 Schedule E tab-2 initial gen-1 cut-20 witness-answer",
      (): Record<string, unknown> | undefined =>
        appTrace(paneE).find(
          (ev) =>
            ev.kind === "witness-answer" &&
            ev.sessionId === "ses_second" &&
            ev.matched === true &&
            ev.accepted === true &&
            ev.positionFrozen === false &&
            ev.confirmedPosition === "20" &&
            Number(ev.generation ?? 0) === 1,
        ),
    );
    const pidBeforeDrop = terminal.verifyRunning(paneE);
    const tab1PagesBefore = gwE.pageRequestsFor("ses_fixture");
    const tab2PagesBefore = gwE.pageRequestsFor("ses_second");
    must(
      tab1PagesBefore === 1 && tab2PagesBefore === 1,
      `V10 Schedule E expected 1 initial page per tab, got tab1=${tab1PagesBefore} tab2=${tab2PagesBefore}`,
    );

    // Update gateway history ONLY for BOTH tabs (no live push) so both tabs can only reach
    // pos=30 by reloading via GET /api/session/:id/message after screen SSE reconnect!
    gwE.setSessionHistory("ses_fixture", [
      ...initialTab1,
      makeFollowupRow(30n, "v10_t1_a2", "V10 tab-1 reloaded after screen SSE reconnect"),
    ]);
    gwE.setSessionHistory("ses_second", [
      ...initialTab2,
      makeFollowupRow(30n, "v10_t2_a2", "V10 tab-2 reloaded after screen SSE reconnect"),
    ]);
    process.kill(pidBeforeDrop, "SIGUSR2");

    await terminal.visible(
      paneE,
      "v10-reloaded-cut30",
      "V12 witnessed history row",
      "V10 tab-1 reloaded after screen SSE reconnect",
      "Link: connected",
    );
    const reconnectAnswerTab1 = await until(
      "compiled V10 Schedule E tab-1 gen-2 witness-answer after screen SSE reconnect",
      (): Record<string, unknown> | undefined =>
        appTrace(paneE).find(
          (ev) =>
            ev.kind === "witness-answer" &&
            ev.sessionId === "ses_fixture" &&
            ev.matched === true &&
            ev.accepted === true &&
            ev.positionFrozen === false &&
            ev.confirmedPosition === "30" &&
            Number(ev.generation ?? 0) >= 2,
        ),
    );
    const reconnectAnswerTab2 = await until(
      "compiled V10 Schedule E tab-2 gen-2 witness-answer after screen SSE reconnect",
      (): Record<string, unknown> | undefined =>
        appTrace(paneE).find(
          (ev) =>
            ev.kind === "witness-answer" &&
            ev.sessionId === "ses_second" &&
            ev.matched === true &&
            ev.accepted === true &&
            ev.positionFrozen === false &&
            ev.confirmedPosition === "30" &&
            Number(ev.generation ?? 0) >= 2,
        ),
    );
    const pidAfterDrop = terminal.verifyRunning(paneE);
    must(
      pidAfterDrop === pidBeforeDrop,
      `V10 Schedule E PID changed across SSE reconnect: ${pidBeforeDrop} -> ${pidAfterDrop}`,
    );
    const tab1PagesAfter = gwE.pageRequestsFor("ses_fixture");
    const tab2PagesAfter = gwE.pageRequestsFor("ses_second");
    must(
      tab1PagesAfter === 2 && tab2PagesAfter === 2,
      `V10 Schedule E expected 2 page requests per tab after reconnect, got tab1=${tab1PagesAfter} tab2=${tab2PagesAfter}`,
    );
    must(
      reconnectAnswerTab1.actualDigest !== initialAnswerTab1.actualDigest &&
        reconnectAnswerTab2.actualDigest !== initialAnswerTab2.actualDigest,
      "V10 Schedule E expected fresh gen-2 digests on both reloaded tabs",
    );

    // F4 (gw/DEL-04 R39): `ses_fixture` is on screen while `ses_second` is off-screen.
    // Pushing a live update (seq=40) to off-screen `ses_second` must mark the tab stale
    // (`live-change-off-screen`, `markedStale: true`) without publishing directly to the
    // off-screen tab or issuing an extra page request while off-screen.
    gwE.pushLiveToSession(
      "ses_second",
      makeFollowupRow(40n, "v10_t2_live40", "Tab 2 off-screen live update marks tab stale"),
    );
    const offScreenLiveTab2 = await until(
      "compiled V10 Schedule E tab-2 R39 live-change-off-screen (F4)",
      (): Record<string, unknown> | undefined =>
        appTrace(paneE).find(
          (ev) =>
            ev.kind === "live-change-off-screen" &&
            ev.sessionId === "ses_second" &&
            ev.markedStale === true,
        ),
    );
    must(
      gwE.pageRequestsFor("ses_second") === 2,
      `F4 off-screen live update triggered unexpected page request while off-screen (pages=${gwE.pageRequestsFor("ses_second")})`,
    );
    await terminal.detach(paneE);
    const traceE = appTrace(paneE);
    const tab2PagesAfterOffScreenLive = gwE.pageRequestsFor("ses_second");
    const unexpectedOffScreenWitnessTab2 = traceE.filter(
      (ev) =>
        ev.kind === "witness-answer" &&
        ev.sessionId === "ses_second" &&
        ev.confirmedPosition === "40",
    );
    must(
      tab2PagesAfterOffScreenLive === 2,
      `F4 off-screen live update triggered extra page request on ses_second (pages=${tab2PagesAfterOffScreenLive})`,
    );
    must(
      unexpectedOffScreenWitnessTab2.length === 0,
      `F4 off-screen live update unexpectedly witnessed seq=40 on ses_second: ${JSON.stringify(unexpectedOffScreenWitnessTab2)}`,
    );
    const sseClosedIdx = traceE.findIndex((ev) => ev.kind === "sse-closed");
    const sseReconnectIdx = traceE.findIndex(
      (ev) => ev.kind === "sse-connected" && ev.reconnect === true,
    );
    const staleTab1 = traceE.find(
      (ev) =>
        ev.kind === "witness-stale" &&
        ev.sessionId === "ses_fixture" &&
        ev.reason === "screen-stream-reconnected" &&
        ev.refreshNow === true,
    );
    const staleTab2 = traceE.find(
      (ev) =>
        ev.kind === "witness-stale" &&
        ev.sessionId === "ses_second" &&
        ev.reason === "screen-stream-reconnected" &&
        ev.refreshNow === true,
    );
    const pagesServedTab1 = traceE.filter(
      (ev) => ev.kind === "page-served" && ev.sessionId === "ses_fixture" && ev.status === 200,
    );
    const pagesServedTab2 = traceE.filter(
      (ev) => ev.kind === "page-served" && ev.sessionId === "ses_second" && ev.status === 200,
    );
    const errorsE = traceE.filter((ev) => ev.kind === "tui-error");
    must(
      sseClosedIdx >= 0 && sseReconnectIdx > sseClosedIdx,
      `V10 Schedule E missing sse-closed -> sse-connected(reconnect=true): closed=${sseClosedIdx} reconnect=${sseReconnectIdx}`,
    );
    must(
      staleTab1 !== undefined && staleTab2 !== undefined,
      `V10 Schedule E missing screen-stream-reconnected stale event for both tabs: ${JSON.stringify(traceE)}`,
    );
    must(
      pagesServedTab1.length === 2 && pagesServedTab2.length === 2,
      `V10 Schedule E expected 2 served transcript pages per tab, got tab1=${pagesServedTab1.length} tab2=${pagesServedTab2.length}`,
    );
    must(
      errorsE.length === 0,
      `V10 Schedule E emitted unexpected tui-error(s): ${JSON.stringify(errorsE)}`,
    );
    gwE.stop();
    gwE = undefined;
    v10v11Steps.push({
      step: "compiled-v10-schedule-e-two-tab-screen-sse-reconnect",
      pid: pidAfterDrop,
      tab1Pages: tab1PagesAfter,
      tab2Pages: tab2PagesAfter,
      sseClosedIdx,
      sseReconnectIdx,
      initialAnswerTab1,
      initialAnswerTab2,
      staleTab1,
      staleTab2,
      reconnectAnswerTab1,
      reconnectAnswerTab2,
      offScreenLiveTab2,
    });
    outcomes.push(
      `V10 compiled Schedule E (two-tab SSE reconnect + F4 R39 off-screen stale): same PID=${pidAfterDrop} reconnected /api/event (${sseClosedIdx}<${sseReconnectIdx}), reloaded BOTH tabs (pages 1->2 each), confirmed gen=${String(reconnectAnswerTab1.generation)}/${String(reconnectAnswerTab2.generation)} pos=30, and marked off-screen ses_second stale on live seq=40 (0 extra pages, 0 off-screen seq-40 witness)`,
    );

    // Schedule F (V11): Observe compiled TUI footer transitions on a VALID lag frame with a
    // slow catch-up page response (3.6s > 3.0s) proving Link: catching up never flips to
    // Link: connected on a timer and transitions strictly AFTER witness confirmation at pos 30:
    // Link: connected -> Link: reconnecting -> Link: catching up -> Link: connected -> Link: lost
    const sockF = join(temporary, "v11f.sock");
    const initialF = makeSimpleHistory();
    gwF = startScriptedUnixGateway({ socketPath: sockF, history: initialF });
    const paneF = terminal.launch("v11-schedule-f", sockF);
    const connectedScreen = await terminal.visible(
      paneF,
      "v11-connected",
      "V12 witnessed history row",
      "Link: connected",
    );
    await until(
      "compiled V11 Schedule F initial witness-answer",
      (): Record<string, unknown> | undefined =>
        appTrace(paneF).find(
          (ev) =>
            ev.kind === "witness-answer" &&
            ev.matched === true &&
            ev.accepted === true &&
            ev.confirmedPosition === "20",
        ),
    );
    const pidF = terminal.verifyRunning(paneF);

    gwF.setHistory([
      ...initialF,
      makeFollowupRow(30n, "v11_a2", "V11 caught-up row after gap"),
    ]);
    gwF.setDelays({ inspectDelayMs: 450, pageDelayMs: 3_600 });
    gwF.pushGap("lag");

    const reconnectingScreen = await terminal.visible(
      paneF,
      "v11-reconnecting",
      "Link: reconnecting",
    );
    const catchingUpScreen = await terminal.visible(
      paneF,
      "v11-catching-up",
      "Link: catching up",
    );
    // Hold past 3.1s while the 3.6s catch-up page is still in flight: MUST stay catching up!
    await Bun.sleep(3_100);
    const stillCatchingUpScreen = terminal.screen(paneF);
    terminal.save(`${paneF.name}-v11-still-catching-up-3100ms.txt`, stillCatchingUpScreen);
    must(
      stillCatchingUpScreen.includes("Link: catching up") &&
        !stillCatchingUpScreen.includes("Link: connected"),
      `V11 Schedule F switched away from Link: catching up before catch-up witness confirmed: ${extractLinkFooterLine(stillCatchingUpScreen)}`,
    );

    const recoveredScreen = await terminal.visible(
      paneF,
      "v11-reconnected",
      "Link: connected",
      "V11 caught-up row after gap",
    );
    must(
      terminal.verifyRunning(paneF) === pidF,
      "V11 Schedule F PID changed across gateway gap reconnect",
    );

    gwF.endObserve("completed");
    const lostScreen = await terminal.visible(
      paneF,
      "v11-lost",
      "Link: lost",
      "V11 caught-up row after gap",
    );
    await terminal.detach(paneF);
    gwF.stop();
    gwF = undefined;

    const traceF = appTrace(paneF);
    const lagGapIdx = traceF.findIndex(
      (ev) => ev.kind === "attachment-gap" && ev.reason === "lag",
    );
    const attachmentErrorsF = traceF.filter((ev) => ev.kind === "attachment-error");
    must(
      lagGapIdx >= 0,
      `V11 Schedule F missing attachment-gap(reason=lag): ${JSON.stringify(traceF)}`,
    );
    must(
      attachmentErrorsF.length === 0,
      `V11 Schedule F logged unexpected attachment-error(s): ${JSON.stringify(attachmentErrorsF)}`,
    );
    const witnessConfirm30Idx = traceF.findIndex(
      (ev) =>
        ev.kind === "witness-answer" &&
        ev.matched === true &&
        ev.accepted === true &&
        ev.positionFrozen === false &&
        ev.confirmedPosition === "30",
    );
    const catchingUpIdx = traceF.findIndex(
      (ev) => ev.kind === "link-state" && ev.state === "catchingUp",
    );
    const recoveredConnectedIdx = traceF.findIndex(
      (ev, idx) =>
        idx > catchingUpIdx && ev.kind === "link-state" && ev.state === "connected",
    );
    must(
      catchingUpIdx > lagGapIdx &&
        witnessConfirm30Idx > catchingUpIdx &&
        recoveredConnectedIdx > witnessConfirm30Idx,
      `V11 Schedule F connected returned before pos-30 witness confirmation: lag=${lagGapIdx} catchingUp=${catchingUpIdx} confirm30=${witnessConfirm30Idx} connected=${recoveredConnectedIdx}`,
    );
    const linkStates = traceF
      .filter((ev) => ev.kind === "link-state" && typeof ev.state === "string")
      .map((ev) => String(ev.state));
    const expectedOrder = ["connected", "reconnecting", "catchingUp", "connected", "lost"];
    let cursor = -1;
    for (const expected of expectedOrder) {
      const nextIdx = linkStates.indexOf(expected, cursor + 1);
      must(
        nextIdx > cursor,
        `V11 Schedule F link-state trace missing ordered state '${expected}': ${JSON.stringify(linkStates)}`,
      );
      cursor = nextIdx;
    }
    const errorsF = traceF.filter((ev) => ev.kind === "tui-error");
    must(
      errorsF.length === 0,
      `V11 Schedule F emitted unexpected tui-error(s): ${JSON.stringify(errorsF)}`,
    );
    const footers = {
      initialConnected: extractLinkFooterLine(connectedScreen),
      reconnecting: extractLinkFooterLine(reconnectingScreen),
      catchingUp: extractLinkFooterLine(catchingUpScreen),
      stillCatchingUpAt3100ms: extractLinkFooterLine(stillCatchingUpScreen),
      recoveredConnected: extractLinkFooterLine(recoveredScreen),
      lost: extractLinkFooterLine(lostScreen),
    };
    v10v11Steps.push({
      step: "compiled-v11-schedule-f-banner-transitions",
      pid: pidF,
      lagGapIdx,
      catchingUpIdx,
      witnessConfirm30Idx,
      recoveredConnectedIdx,
      attachmentErrors: 0,
      linkStates,
      footers,
    });
    outcomes.push(
      `V11 compiled Schedule F (banner transitions): valid lag gap (0 attachment-errors), Link: catching up held >3.1s until pos-30 witness confirmed (${witnessConfirm30Idx}<${recoveredConnectedIdx}), then connected -> lost with retained rows (same PID=${pidF})`,
    );
  } finally {
    gwE?.stop();
    gwF?.stop();
    try {
      terminal?.stop();
    } finally {
      rmSync(temporary, { recursive: true, force: true });
    }
  }

  return { outcomes, v10v11Steps };
}
