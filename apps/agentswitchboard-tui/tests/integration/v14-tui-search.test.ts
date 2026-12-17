import { describe, expect, test } from "bun:test";
import { Effect } from "#gateway/effect-runtime";
import { PAGE_MAX_BYTES } from "#gateway/transport/gateway-client";
import type {
  PluginHitContextResponse,
  PluginOpenHitResponse,
  PluginSearchResponse,
  PluginWitnessBeginEvent,
} from "#app/plugins/generated-plugin-contract";
import {
  SEARCH_OPEN_DEPTH_LIMIT,
  SearchController,
  type HitView,
  type SearchRpc,
} from "#app/plugins/search-plugin";
import {
  countLines,
  gatewayTarget,
  startGateway,
  until,
  userItem,
  type FixtureItem,
  type RunningGateway,
} from "./real-gateway.ts";
import { composeScreen, type PageBody, type ScreenComposition } from "./screen-composition.ts";

/** 700 user messages; place 101 is 600 deep and place 100 is 601 deep. */
function deepSession(): FixtureItem[] {
  return Array.from({ length: 700 }, (_, index) => {
    const place = index + 1;
    const text =
      place === 101
        ? "target alpha shallow enough"
        : place === 100
          ? "target alpha one too deep"
          : place === 690
            ? "the build step failed"
            : place === 695
              ? "the builds pipeline passed"
              : `Message ${place}`;
    return userItem(`u${place}`, place, text);
  });
}

/**
 * Oracle: the local Gateway measures every hit's depth, and no hit deeper than the search-open
 * limit is offered for opening (R37, A16).
 */
function noDeepHitOffered(hits: readonly HitView[]): boolean {
  return hits.every(
    (view) =>
      view.hit.depthAtCut != null && (view.hit.depthAtCut <= SEARCH_OPEN_DEPTH_LIMIT || view.open === "tooDeep"),
  );
}

function shimRpc(screen: ScreenComposition): SearchRpc {
  return {
    search: (input) => screen.rpc<PluginSearchResponse>("search", input),
    hitContext: (input) => screen.rpc<PluginHitContextResponse>("hitContext", input),
    openHit: (input) => screen.rpc<PluginOpenHitResponse>("openHit", input),
  };
}

interface SearchRig {
  readonly gateway: RunningGateway;
  readonly screen: ScreenComposition;
  readonly search: SearchController;
  readonly begins: PluginWitnessBeginEvent[];
  load?: (beforeLoad: () => void) => Promise<void>;
}

async function searchRig(timing?: { readonly pageReadDelayMs?: number; readonly searchDelayMs?: Readonly<Record<string, number>> }): Promise<SearchRig> {
  const gateway = await startGateway({ items: deepSession(), ...(timing ? { timing } : {}) });
  const begins: PluginWitnessBeginEvent[] = [];
  let search: SearchController | undefined;
  const screen = await composeScreen(gateway, {
    loadTokenFor: (begin) => {
      begins.push(begin);
      return search?.loadTokenFor(begin);
    },
    onSearchOpen: (event) => search?.onSearchOpenEvent(event),
  });
  const rig: SearchRig = { gateway, screen, begins, search: undefined as never };
  search = new SearchController({
    rpc: shimRpc(screen),
    sessionId: () => "ses_fixture",
    onChange: () => {},
    showSession: () => {},
    startNativeLoad: async (_sessionId, beforeLoad) => {
      if (rig.load) return rig.load(beforeLoad);
      beforeLoad();
      await screen.page("limit=200&order=desc");
    },
  });
  return Object.assign(rig, { search });
}

async function closeRig(rig: SearchRig): Promise<void> {
  await rig.screen.close();
  await rig.gateway.stop();
}

describe("V14: TUI search through the effect-free plugin, the shim and the Gateway", () => {
  test("V14.1: typing builds cancels build's source search, and build's results never replace builds'", async (): Promise<void> => {
    const rig = await searchRig({ searchDelayMs: { build: 1_500 } });
    try {
      const build = rig.search.query("build");
      await until("build held at the source", async () => ((await rig.gateway.stats()).activeSlots === 1n ? true : undefined));
      const builds = rig.search.query("builds");
      await Promise.all([build, builds]);
      expect(rig.search.results.kind).toBe("results");
      if (rig.search.results.kind !== "results") return;
      expect(rig.search.results.words).toBe("builds");
      expect(rig.search.results.hits.map((view) => view.hit.hit.itemId)).toEqual(["u695"]);
      const counters = await until("build cancelled at the source", async () => {
        const stats = await rig.gateway.stats();
        return stats.sourceCancelsTotal === 1n ? stats : undefined;
      });
      expect(counters.searchRequestsTotal).toBe(2n);
      expect(countLines(await rig.gateway.log(), "fixture-read-cancelled kind=search")).toBe(1);
      // Build's source search never completed: nothing late can arrive to overwrite builds.
      await Bun.sleep(1_600);
      expect(countLines(await rig.gateway.log(), "word_bytes=5 hits=")).toBe(0);
      expect(countLines(await rig.gateway.log(), "words=")).toBe(0);
      if (rig.search.results.kind === "results") expect(rig.search.results.words).toBe("builds");
    } finally {
      await closeRig(rig);
    }
  });

  test("V14.2: choosing a hit reads its context from an around page in the plugin page, not the transcript", async (): Promise<void> => {
    const rig = await searchRig();
    try {
      await rig.search.query("target alpha");
      if (rig.search.results.kind !== "results") throw new Error("expected results");
      const shallow = rig.search.results.hits.find((view) => view.hit.hit.itemId === "u101");
      if (!shallow) throw new Error("expected the 600-deep hit");
      await rig.search.showContext(shallow.hit);
      expect(rig.search.context.kind).toBe("loaded");
      if (rig.search.context.kind !== "loaded") return;
      const hitRow = rig.search.context.rows.find((row) => row.isHit);
      expect(hitRow?.text).toBe("target alpha shallow enough");
      expect(rig.search.context.rows.length).toBeGreaterThan(1);
      const dispatched = (await rig.gateway.log())
        .split("\n")
        .filter((line) => line.includes("gateway-dispatch tool=session_read_page") && line.includes("selector=Around"));
      expect(dispatched).toHaveLength(1);
      expect(rig.screen.gate.hasLoadedMessage("msg_u101")).toBe(false);
    } finally {
      await closeRig(rig);
    }
  });

  test("V14.3: opening the 600-deep hit serves one bounded first response to the plugin's own load, not to a refresh that raced ahead", async (): Promise<void> => {
    const rig = await searchRig();
    try {
      await rig.search.query("target alpha");
      if (rig.search.results.kind !== "results") throw new Error("expected results");
      const shallow = rig.search.results.hits.find((view) => view.hit.hit.itemId === "u101");
      if (!shallow) throw new Error("expected the 600-deep hit");
      expect(shallow.open).toBe("offered");

      let refresh: PageBody | undefined;
      let intended: PageBody | undefined;
      rig.load = async (beforeLoad) => {
        // A same-session refresh begins before the plugin starts its own load.
        const refreshing = rig.screen.page("limit=200&order=desc");
        await until("refresh began", () => (rig.begins.length >= 1 ? true : undefined));
        beforeLoad();
        const loading = rig.screen.page("limit=200&order=desc");
        refresh = (await (await refreshing).json()) as PageBody;
        intended = (await (await loading).json()) as PageBody;
      };
      await rig.search.openInTranscript(shallow.hit);
      expect(refresh?.data).toHaveLength(200);
      expect(intended?.data).toHaveLength(600);
      expect(intended?.data.at(-1)?.id).toBe("msg_u101");
      expect(rig.screen.openEvents.map((event) => event.kind)).toEqual(["opened"]);
      await until("plugin saw the open", () => (rig.search.open.kind === "opened" ? true : undefined));
      expect(rig.search.open).toEqual({ kind: "opened", messageId: "msg_u101", hitDepth: 600 });
      // OpenCode's own timeline now holds the hit's message, so its jump can land on it.
      expect(rig.screen.gate.hasLoadedMessage("msg_u101")).toBe(true);
      const log = await rig.gateway.log();
      expect(countLines(log, "selector=NewestThroughHit")).toBe(1);
      expect(countLines(log, "selector=Newest messages=200")).toBe(1);

      // The arm retired on claim: a later load gets an ordinary page.
      const later = (await (await rig.screen.page("limit=200&order=desc")).json()) as PageBody;
      expect(later.data).toHaveLength(200);
    } finally {
      await closeRig(rig);
    }
  });

  test("V14.4/V14.6: the 601-deep hit is never offered and asks nothing; a build offering every deep hit fails the same check", async (): Promise<void> => {
    const rig = await searchRig();
    try {
      await rig.search.query("target alpha");
      if (rig.search.results.kind !== "results") throw new Error("expected results");
      const hits = rig.search.results.hits;
      const deep = hits.find((view) => view.hit.hit.itemId === "u100");
      expect(deep?.hit.depthAtCut).toBe(601);
      expect(deep?.open).toBe("tooDeep");
      expect(noDeepHitOffered(hits)).toBe(true);
      if (!deep) return;
      await rig.search.openInTranscript(deep.hit);
      expect(rig.search.open.kind).toBe("tooDeep");
      if (rig.search.open.kind === "tooDeep") expect(rig.search.open.message).toContain("601 messages deep");
      expect(rig.screen.traces.filter((trace) => trace.kind === "search-open-armed")).toEqual([]);
      expect(rig.screen.gate.hasSearchOpenArm()).toBe(false);

      const offerEveryHit: HitView[] = hits.map((view) => ({ hit: view.hit, open: "offered" }));
      expect(noDeepHitOffered(offerEveryHit)).toBe(false);
    } finally {
      await closeRig(rig);
    }
  });

  test("V14.5: a search arriving while three page reads hold every shared slot waits for a slot", async (): Promise<void> => {
    const rig = await searchRig({ pageReadDelayMs: 800 });
    try {
      const reads = Array.from({ length: 3 }, () =>
        Effect.runPromise(
          rig.gateway.client.readPage(gatewayTarget, { selector: { kind: "newest" }, messageLimit: 20, maxBytes: PAGE_MAX_BYTES }, AbortSignal.timeout(5_000)),
        ),
      );
      await until("three slots held", async () => ((await rig.gateway.stats()).activeSlots === 3n ? true : undefined));
      const started = performance.now();
      await rig.search.query("target alpha");
      const waited = performance.now() - started;
      expect(rig.search.results.kind).toBe("results");
      expect(waited).toBeGreaterThanOrEqual(400);
      await Promise.all(reads);
      const counters = await rig.gateway.stats();
      expect(counters.activeSlots).toBe(0n);
      expect(counters.searchRequestsTotal).toBe(1n);
    } finally {
      await closeRig(rig);
    }
  });
});
