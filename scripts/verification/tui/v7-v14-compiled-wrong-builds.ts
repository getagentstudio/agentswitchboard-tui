import { mkdirSync, rmSync } from "node:fs";
import { join } from "node:path";
import { appTrace, must, stopProcess, TerminalHarness, until, type Executable } from "./fixture-terminal.ts";
import { writeFaultPlugin } from "./scripted-unix-gateway.ts";
import { allocateRuntimeDir } from "./v12-compiled-schedules.ts";
import {
  deepHitOfferVerdict,
  launchGateway,
  openOnDemandVerdict,
  pageDispatches,
  SEARCH_OPEN_DEPTH_LIMIT,
  userItem,
  writeFixture,
  type CompiledGateway,
} from "./v7-v14-compiled-journeys.ts";

/** A wrong build that loads the session's whole history as soon as it opens. */
const HISTORY_EAGER_PLUGIN = `export default {
  id: "verify.wrong.historyEager",
  setup(ctx) {
    const msg = ctx.data.session.message;
    let started = false;
    const timer = setInterval(() => {
      if (started || msg.list("ses_fixture").length === 0) return;
      started = true;
      clearInterval(timer);
      void msg.loadMore("ses_fixture", { all: true }).catch(() => {});
    }, 50);
    return () => clearInterval(timer);
  },
};
`;

/** A wrong build that offers every hit for opening, however deep. */
const OFFER_EVERY_HIT_PLUGIN = `export default {
  id: "verify.wrong.offerEveryHit",
  setup(ctx) {
    const rpc = ctx.client.rpc({
      id: "switchboard.stage1",
      methods: { search: { input: {}, output: {} }, openHit: { input: {}, output: {} } },
    });
    const msg = ctx.data.session.message;
    let started = false;
    const offerAll = async () => {
      const reply = await rpc.search({ generation: 1, sessionId: "ses_fixture", words: "target alpha" });
      if (reply.outcome.kind !== "hits") return;
      for (const view of reply.outcome.hits) {
        await rpc.openHit({
          sessionId: "ses_fixture",
          hit: view.hit,
          depthAtCut: view.depthAtCut,
          witnessedCutN: view.cut.event,
        });
      }
    };
    const timer = setInterval(() => {
      if (started || msg.list("ses_fixture").length === 0) return;
      started = true;
      clearInterval(timer);
      void offerAll().catch(() => {});
    }, 50);
    return () => clearInterval(timer);
  },
};
`;

/**
 * The V7 and V14 wrong builds forced red on the compiled app (the Stage 1 `F5` pattern): each
 * mutant runs as an extra plugin in the signed `agstui` against the signed Gateway, and the
 * oracle the right-build journey passes must fail for that mutant's specific offence.
 */
export async function runCompiledWrongBuilds(
  app: Executable,
  gateway: Executable,
  outputDir: string,
): Promise<{ readonly outcomes: readonly string[]; readonly verdicts: Record<string, string> }> {
  const temporary = allocateRuntimeDir(outputDir, "vwb-");
  const evidence = join(outputDir, "compiled-wrong-builds");
  mkdirSync(evidence, { recursive: true, mode: 0o700 });
  const shortSession = join(temporary, "v7-eager.json");
  writeFixture(shortSession, Array.from({ length: 60 }, (_, index) => userItem(index + 1, `Message ${index + 1}`)));
  const deepSession = join(temporary, "v14-offer.json");
  const textFor = (place: number): string =>
    place === 101 ? "target alpha shallow enough" : place === 100 ? "target alpha one too deep" : `Message ${place}`;
  writeFixture(deepSession, Array.from({ length: 700 }, (_, index) => userItem(index + 1, textFor(index + 1))));
  const eager = writeFaultPlugin(join(temporary, "wrong-history-eager"), HISTORY_EAGER_PLUGIN);
  const offerEvery = writeFaultPlugin(join(temporary, "wrong-offer-every-hit"), OFFER_EVERY_HIT_PLUGIN);
  let terminal: TerminalHarness | undefined;
  const gateways: CompiledGateway[] = [];
  const outcomes: string[] = [];
  try {
    terminal = new TerminalHarness(app, temporary, join(evidence, "terminal"));

    const eagerGateway = await launchGateway(gateway, temporary, evidence, "eager", shortSession);
    gateways.push(eagerGateway);
    const eagerPane = terminal.launch("eager", eagerGateway.socket, ["--extra-plugin", eager]);
    await terminal.visible(eagerPane, "eager-open", "Message 60");
    // The right build reads nothing more within 1.5 s of the open; the eager build reads at once.
    await Bun.sleep(1_500);
    const eagerVerdict = openOnDemandVerdict(pageDispatches(eagerGateway.log));
    must(
      eagerVerdict?.includes("without a scroll") === true && eagerVerdict.includes("selector=OlderThan"),
      `V7 wrong build: the open oracle did not reject the history-eager build specifically: ${eagerVerdict ?? "it passed"}`,
    );
    await terminal.detach(eagerPane);
    outcomes.push(`V7 compiled wrong build: the history-eager build failed the open oracle (${eagerVerdict})`);

    const offerGateway = await launchGateway(gateway, temporary, evidence, "offer", deepSession);
    gateways.push(offerGateway);
    const offerPane = terminal.launch("offer", offerGateway.socket, ["--extra-plugin", offerEvery]);
    await terminal.visible(offerPane, "offer-open", "Message 700");
    const offerVerdict = await until("the deep hit offered", () => deepHitOfferVerdict(appTrace(offerPane)));
    must(
      offerVerdict.startsWith(`a ${SEARCH_OPEN_DEPTH_LIMIT + 1}-deep hit was offered`) && offerVerdict.includes("tooDeep"),
      `V14 wrong build: the deep-hit oracle did not reject the offer-every-hit build specifically: ${offerVerdict}`,
    );
    must(
      !pageDispatches(offerGateway.log).some((line) => line.includes("selector=NewestThroughHit")),
      "V14 wrong build: an open reached the Gateway",
    );
    await terminal.detach(offerPane);
    outcomes.push(`V14 compiled wrong build: the offer-every-deep-hit build failed the deep-hit oracle (${offerVerdict})`);
    return { outcomes, verdicts: { historyEager: eagerVerdict, offerEveryDeepHit: offerVerdict } };
  } finally {
    try {
      terminal?.stop();
    } finally {
      for (const running of gateways) await stopProcess(running.process);
      rmSync(temporary, { recursive: true, force: true });
    }
  }
}
