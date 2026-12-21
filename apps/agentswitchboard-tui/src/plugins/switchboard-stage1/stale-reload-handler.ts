import type { PluginStaleEvent } from "../generated-plugin-contract.ts";
import type { PluginHostData } from "./plugin-logic.ts";
import { staleReasonEvicts } from "./stale-reasons.ts";

export class StaleReloadHandler {
  private readonly evictUnavailableSessions = new Set<string>();

  constructor(private readonly session: PluginHostData["session"]) {}

  isEvictUnavailable(sessionId: string): boolean {
    return this.evictUnavailableSessions.has(sessionId);
  }

  async handleStaleEvent({ sessionId, reason, refreshNow }: PluginStaleEvent): Promise<void> {
    if (!staleReasonEvicts(reason)) {
      // Reconnect already invalidated the store. Join the view's refresh in place.
      if (reason === "screen-stream-reconnected") {
        if (refreshNow) await this.session.message.sync?.(sessionId);
      } else {
        this.session.message.invalidate?.(sessionId);
      }
      return;
    }

    if (typeof this.session.evict !== "function") {
      this.evictUnavailableSessions.add(sessionId);
      return;
    }
    this.session.evict(sessionId);
    this.session.message.invalidate?.(sessionId);
    if (refreshNow) await this.reloadSession(sessionId);
  }

  async reloadSession(sessionId: string): Promise<void> {
    if (this.isEvictUnavailable(sessionId)) return;
    // Start both reads before yielding. A native view sync can join the same load.
    await Promise.all([this.session.pending.sync?.(sessionId), this.session.message.sync?.(sessionId)]);
  }
}
