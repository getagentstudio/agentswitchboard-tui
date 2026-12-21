import { describe, expect, test } from "bun:test";
import type {
  PluginHitContextRequest,
  PluginOpenHitRequest,
  PluginSearchHit,
  PluginSearchRequest,
  PluginSearchResponse,
  PluginWitnessBeginEvent,
} from "./generated-plugin-contract.ts";
import {
  hitDepthLabel,
  SearchController,
  SEARCH_OPEN_DEPTH_LIMIT,
  startFreshFirstLoad,
  type SearchRpc,
} from "./search-plugin.ts";

function hit(itemId: string, depth: number, sessionId = "ses_search"): PluginSearchHit {
  return {
    sessionId,
    hit: { historyId: "history-1", itemId, place: "1", revision: "1" },
    matchedField: "userMessage",
    snippet: `snippet for ${itemId}`,
    depthAtCut: depth,
    cut: { kind: "savedHistory", historyId: "history-1", event: "900" },
  };
}

function begin(groupId: string): PluginWitnessBeginEvent {
  return {
    groupId,
    kind: "first",
    sessionId: "ses_search",
    machineId: "m",
    consumerId: "c",
    linkId: "l",
    attachmentId: "a",
    historyId: "h",
    generation: 1,
  };
}

interface ScriptedRpc {
  readonly rpc: SearchRpc;
  readonly searches: PluginSearchRequest[];
  readonly opens: PluginOpenHitRequest[];
  readonly contexts: PluginHitContextRequest[];
  readonly answer: (generation: number, response: PluginSearchResponse) => void;
}

/** Searches stay pending until the test answers them, in any order. */
function scriptedRpc(): ScriptedRpc {
  const searches: PluginSearchRequest[] = [];
  const opens: PluginOpenHitRequest[] = [];
  const contexts: PluginHitContextRequest[] = [];
  const pending = new Map<number, (response: PluginSearchResponse) => void>();
  return {
    searches,
    opens,
    contexts,
    answer: (generation, response) => pending.get(generation)?.(response),
    rpc: {
      search: (input) => {
        searches.push(input);
        return new Promise((resolve) => pending.set(input.generation, resolve));
      },
      hitContext: async (input) => {
        contexts.push(input);
        return { outcome: { kind: "expired" } };
      },
      openHit: async (input) => {
        opens.push(input);
        return { outcome: { kind: "armed", loadToken: "token-1", messageId: `msg_${input.hit.itemId}` } };
      },
    },
  };
}

function controller(rpc: SearchRpc, onLoad?: (beforeLoad: () => void) => Promise<void>): {
  readonly search: SearchController;
  readonly shown: string[];
} {
  const shown: string[] = [];
  const search = new SearchController({
    rpc,
    sessionId: () => "ses_search",
    onChange: () => {},
    showSession: (sessionId) => shown.push(sessionId),
    startNativeLoad: async (_sessionId, beforeLoad) => {
      if (onLoad) await onLoad(beforeLoad);
      else beforeLoad();
    },
  });
  return { search, shown };
}

describe("Effect-free search plugin (M13, R37)", () => {
  test("typing builds supersedes build, and build's late completion never overwrites builds' results", async (): Promise<void> => {
    const scripted = scriptedRpc();
    const { search } = controller(scripted.rpc);
    const build = search.query("build");
    const builds = search.query("builds");
    expect(scripted.searches.map((request) => [request.words, request.generation])).toEqual([
      ["build", 1],
      ["builds", 2],
    ]);
    scripted.answer(2, { generation: 2, outcome: { kind: "hits", hits: [hit("u_builds", 3)], truncated: false } });
    await builds;
    // The older search answers last, as if the shim had not cancelled it in time.
    scripted.answer(1, { generation: 1, outcome: { kind: "hits", hits: [hit("u_build", 5)], truncated: false } });
    await build;
    expect(search.results.kind).toBe("results");
    if (search.results.kind !== "results") return;
    expect(search.results.words).toBe("builds");
    expect(search.results.hits.map((view) => view.hit.hit.itemId)).toEqual(["u_builds"]);
  });

  test("a hit 600 deep is offered and armed; 601 deep shows the too-deep message and never asks the shim", async (): Promise<void> => {
    const scripted = scriptedRpc();
    const { search, shown } = controller(scripted.rpc);
    const query = search.query("deploy");
    scripted.answer(1, {
      generation: 1,
      outcome: { kind: "hits", hits: [hit("u600", SEARCH_OPEN_DEPTH_LIMIT), hit("u601", SEARCH_OPEN_DEPTH_LIMIT + 1)], truncated: false },
    });
    await query;
    if (search.results.kind !== "results") throw new Error("expected results");
    const [at600, at601] = search.results.hits;
    expect(at600?.open).toBe("offered");
    expect(at601?.open).toBe("tooDeep");

    await search.openInTranscript(at601!.hit);
    expect(scripted.opens).toEqual([]);
    expect(search.open.kind).toBe("tooDeep");
    if (search.open.kind === "tooDeep") expect(search.open.message).toContain("601 messages deep");

    await search.openInTranscript(at600!.hit);
    expect(scripted.opens).toHaveLength(1);
    expect(scripted.opens[0]?.depthAtCut).toBe(600);
    expect(scripted.opens[0]?.witnessedCutN).toBe("900");
    expect(shown).toEqual(["ses_search"]);
    expect(search.open).toEqual({ kind: "opening", loadToken: "token-1", messageId: "msg_u600" });
  });

  test("a remote hit with no measured depth is offered, labelled as such, and asks the shim without a depth", async (): Promise<void> => {
    // Arrange: a Router hit over the link carries no depth and no cut.
    const scripted = scriptedRpc();
    const { search } = controller(scripted.rpc);
    const remote: PluginSearchHit = {
      sessionId: "ses_search",
      hit: { historyId: "history-1", itemId: "u_remote", place: "7", revision: "7" },
      matchedField: "assistantText",
      snippet: "",
    };
    const query = search.query("deploy");
    scripted.answer(1, { generation: 1, outcome: { kind: "hits", hits: [remote], truncated: false } });
    await query;
    if (search.results.kind !== "results") throw new Error("expected results");
    const [view] = search.results.hits;

    // Act
    await search.openInTranscript(view!.hit);

    // Assert
    expect(view?.open).toBe("offered");
    expect(hitDepthLabel(view!.hit)).toBe("depth unknown");
    expect(hitDepthLabel(hit("u_local", 12))).toBe("12 deep");
    expect(scripted.opens).toEqual([{ sessionId: "ses_search", hit: remote.hit }]);
    expect(search.open).toEqual({ kind: "opening", loadToken: "token-1", messageId: "msg_u_remote" });
  });

  test("a hit from another session asks for its context and its open in that session, and shows and loads that session", async (): Promise<void> => {
    // Arrange: the search page was opened from ses_search; the hit belongs to ses_other.
    const scripted = scriptedRpc();
    const loaded: string[] = [];
    const shown: string[] = [];
    const search = new SearchController({
      rpc: scripted.rpc,
      sessionId: () => "ses_search",
      onChange: () => {},
      showSession: (sessionId) => shown.push(sessionId),
      startNativeLoad: async (sessionId, beforeLoad) => {
        loaded.push(sessionId);
        beforeLoad();
      },
    });
    const query = search.query("deploy");
    scripted.answer(1, { generation: 1, outcome: { kind: "hits", hits: [hit("u_other", 4, "ses_other")], truncated: false } });
    await query;
    if (search.results.kind !== "results") throw new Error("expected results");
    const [view] = search.results.hits;

    // Act
    await search.showContext(view!.hit);
    await search.openInTranscript(view!.hit);

    // Assert
    expect(view?.hit.sessionId).toBe("ses_other");
    expect(scripted.searches.map((request) => request.sessionId)).toEqual(["ses_search"]);
    expect(scripted.contexts.map((request) => request.sessionId)).toEqual(["ses_other"]);
    expect(scripted.opens.map((request) => request.sessionId)).toEqual(["ses_other"]);
    expect(shown).toEqual(["ses_other"]);
    expect(loaded).toEqual(["ses_other"]);
  });

  test("only a first-page begin seen after the plugin's own load starts gets the load token, once", async (): Promise<void> => {
    const scripted = scriptedRpc();
    let earlyToken: string | undefined;
    let ownToken: string | undefined;
    let secondToken: string | undefined;
    const { search } = controller(scripted.rpc, async (beforeLoad) => {
      // A refresh that began before the plugin's load is acknowledged without the token.
      earlyToken = search.loadTokenFor(begin("F1"));
      beforeLoad();
      ownToken = search.loadTokenFor(begin("F2"));
      secondToken = search.loadTokenFor(begin("F3"));
    });
    await search.openInTranscript(hit("u10", 10));
    expect(earlyToken).toBeUndefined();
    expect(ownToken).toBe("token-1");
    expect(secondToken).toBeUndefined();

    search.onSearchOpenEvent({ kind: "opened", sessionId: "ses_search", loadToken: "token-1", messageId: "msg_u10", hitDepth: 10 });
    expect(search.open).toEqual({ kind: "opened", messageId: "msg_u10", hitDepth: 10 });
  });

  test("the fresh first load starts only after the first load already in flight settles, however long it takes", async (): Promise<void> => {
    const steps: string[] = [];
    let settleInFlight: () => void = () => {};
    const inFlight = new Promise<void>((resolve) => {
      settleInFlight = resolve;
    });
    const pending = Promise.withResolvers<void>();
    const target = {
      evict: (sessionId: string): void => void steps.push(`evict ${sessionId}`),
      invalidate: (sessionId: string): void => void steps.push(`invalidate ${sessionId}`),
      pendingSync: (sessionId: string): Promise<void> => {
        steps.push(`pendingSync ${sessionId}`);
        return pending.promise;
      },
      sync: async (sessionId: string): Promise<void> => void steps.push(`sync ${sessionId}`),
    };

    const starting = startFreshFirstLoad(target, () => inFlight, "ses_search", () => steps.push("beforeLoad"));
    for (let tick = 0; tick < 10; tick++) await Promise.resolve();
    expect(steps).toEqual([]);
    settleInFlight();
    await Promise.resolve();
    expect(steps).toEqual([
      "evict ses_search",
      "invalidate ses_search",
      "beforeLoad",
      "pendingSync ses_search",
      "sync ses_search",
    ]);
    pending.resolve();
    await starting;
  });

  test("a witness begin while firstLoadsSettled waits cannot claim the search token", async (): Promise<void> => {
    const waiting = Promise.withResolvers<void>();
    const release = Promise.withResolvers<void>();
    const { search } = controller(scriptedRpc().rpc, (beforeLoad) =>
      startFreshFirstLoad({}, () => {
        waiting.resolve();
        return release.promise;
      }, "ses_search", beforeLoad),
    );
    const opening = search.openInTranscript(hit("u10", 10));
    await waiting.promise;
    expect(search.loadTokenFor(begin("refresh"))).toBeUndefined();
    release.resolve();
    await opening;
    expect(search.loadTokenFor(begin("own"))).toBe("token-1");
  });
});
