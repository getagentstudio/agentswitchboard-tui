import type { TimerHandle, TuiClockScheduler } from "#app/launch/tui-runtime-ports";
import {
  computeOwnedProjection,
  type OwnedSessionSnapshot,
} from "#app/plugins/canonical-projection";
import type {
  PluginWitnessAckRequest,
  PluginWitnessAnswerRequest,
  PluginWitnessBeginEvent,
  PluginWitnessCheckEvent,
} from "#app/plugins/generated-plugin-contract";
import type { TranscriptEvent } from "#app/session/session-attachment";
import type { StaleReason } from "#app/plugins/switchboard-stage1/stale-reasons";

export const DEFAULT_WITNESS_TIMEOUT_MS = 600; // A14
export const DEFAULT_FALLBACK_PAUSE_MS = 30; // A15

export interface WitnessBinding {
  readonly machineId: string;
  readonly consumerId: string;
  readonly linkId: string;
  readonly attachmentId: string;
  readonly historyId: string;
}

export interface WitnessChannel {
  readonly enabled: () => boolean;
  readonly emitBegin: (event: PluginWitnessBeginEvent) => void;
  readonly emitCheck: (event: PluginWitnessCheckEvent) => void;
  readonly emitStale: (sessionId: string, reason: StaleReason, refreshNow: boolean) => void;
  readonly publishLiveEvent: (sessionId: string, event: TranscriptEvent) => void;
}

interface OutstandingMarker {
  readonly groupId?: string;
  readonly nonce: string;
  readonly generation: number;
  readonly rangeStart: bigint;
  readonly rangeEnd: bigint;
  readonly expectDigest: string;
  readonly resolve: (accepted: boolean) => void;
  readonly timer: TimerHandle;
}

interface PendingAck {
  readonly groupId: string;
  readonly generation: number;
  readonly resolve: (accepted: boolean) => void;
  readonly timer: TimerHandle;
}

export interface WitnessTrackerOptions {
  readonly scheduler: Pick<TuiClockScheduler, "setTimeout" | "sleep">;
  readonly sessionId: string;
  readonly binding: WitnessBinding;
  readonly channel: WitnessChannel;
  readonly witnessTimeoutMs?: number;
  readonly fallbackPauseMs?: number;
}

/**
 * Manages the bound ACK handshake, strict one-use marker receiver, confirmed
 * position tracking, and reconnect voiding for one session (R22, R24, R53, A14, A15, P29).
 */
export class WitnessTracker {
  private generation = 1;
  private nextNonceCounter = 0;
  private confirmedPosition = 0n;
  private positionFrozen = false;
  private pendingAck?: PendingAck;
  private readonly outstandingMarkers = new Map<string, OutstandingMarker>();

  private readonly witnessTimeoutMs: number;
  private readonly fallbackPauseMs: number;

  constructor(private readonly options: WitnessTrackerOptions) {
    this.witnessTimeoutMs = options.witnessTimeoutMs ?? DEFAULT_WITNESS_TIMEOUT_MS;
    this.fallbackPauseMs = options.fallbackPauseMs ?? DEFAULT_FALLBACK_PAUSE_MS;
  }

  getConfirmedPosition(): bigint {
    return this.confirmedPosition;
  }

  isPositionFrozen(): boolean {
    return this.positionFrozen;
  }

  getGeneration(): number {
    return this.generation;
  }

  hasPendingHandshakeOrMarker(): boolean {
    return this.pendingAck !== undefined || this.outstandingMarkers.size > 0;
  }

  freezePosition(): void {
    this.positionFrozen = true;
  }

  advanceConfirmedWithoutPlugin(asOfSequence: bigint): void {
    if (asOfSequence > this.confirmedPosition) {
      this.confirmedPosition = asOfSequence;
    }
  }

  /**
   * Void all outstanding ACK/marker tags on screen-stream reconnect (P29 / R27).
   */
  onScreenStreamReconnect(): void {
    this.generation += 1;
    this.positionFrozen = true;
    this.cancelPendingAck(false);
    this.cancelAllOutstandingMarkers(false);
  }

  /**
   * Settle any pending ACK or outstanding markers belonging to a retired group (F2).
   */
  retireGroup(groupId: string): void {
    if (this.pendingAck?.groupId === groupId) {
      this.cancelPendingAck(false);
    }
    for (const [nonce, marker] of [...this.outstandingMarkers.entries()]) {
      if (marker.groupId === groupId) {
        this.outstandingMarkers.delete(nonce);
        marker.timer.cancel();
        marker.resolve(false);
      }
    }
  }

  async beginLoadHandshake(group: {
    readonly id: string;
    readonly kind: "first" | "older";
    readonly generation: number;
  }): Promise<boolean> {
    if (!this.options.channel.enabled()) {
      // Fallback pause when no witness plugin is connected (A15: 30 ms).
      if (this.fallbackPauseMs > 0) {
        await this.options.scheduler.sleep(this.fallbackPauseMs);
      }
      return true;
    }

    return new Promise<boolean>((resolve) => {
      const timer = this.options.scheduler.setTimeout(() => {
        if (this.pendingAck?.groupId === group.id) {
          this.pendingAck = undefined;
          resolve(false);
        }
      }, this.witnessTimeoutMs);

      this.pendingAck = {
        groupId: group.id,
        generation: group.generation,
        resolve,
        timer,
      };

      this.options.channel.emitBegin({
        groupId: group.id,
        kind: group.kind,
        sessionId: this.options.sessionId,
        machineId: this.options.binding.machineId,
        consumerId: this.options.binding.consumerId,
        linkId: this.options.binding.linkId,
        attachmentId: this.options.binding.attachmentId,
        historyId: this.options.binding.historyId,
        generation: group.generation,
      });
    });
  }

  receiveWitnessAck(ack: PluginWitnessAckRequest): boolean {
    const pending = this.pendingAck;
    if (!pending) return false;
    if (
      ack.groupId !== pending.groupId ||
      ack.sessionId !== this.options.sessionId ||
      ack.machineId !== this.options.binding.machineId ||
      ack.consumerId !== this.options.binding.consumerId ||
      ack.linkId !== this.options.binding.linkId ||
      ack.attachmentId !== this.options.binding.attachmentId ||
      ack.historyId !== this.options.binding.historyId ||
      ack.generation !== pending.generation
    ) {
      return false;
    }
    pending.timer.cancel();
    this.pendingAck = undefined;
    pending.resolve(ack.accepted);
    return true;
  }

  /**
   * Strict one-use bound marker receiver (R24, R53, V12).
   * Rejects unknown/duplicate/late/wrong-binding/wrong-range nonces; a `matched: false`
   * or digest mismatch never advances `confirmedPosition`, freezes it, and triggers repair.
   */
  receiveWitnessAnswer(answer: PluginWitnessAnswerRequest): boolean {
    const marker = this.outstandingMarkers.get(answer.markerNonce);
    if (!marker) return false;
    if (
      marker.generation !== this.generation ||
      answer.sessionId !== this.options.sessionId ||
      answer.machineId !== this.options.binding.machineId ||
      answer.consumerId !== this.options.binding.consumerId ||
      answer.linkId !== this.options.binding.linkId ||
      answer.attachmentId !== this.options.binding.attachmentId ||
      answer.historyId !== this.options.binding.historyId ||
      answer.generation !== marker.generation ||
      answer.rangeStart !== marker.rangeStart.toString() ||
      answer.rangeEnd !== marker.rangeEnd.toString() ||
      (marker.groupId !== undefined && answer.groupId !== marker.groupId)
    ) {
      return false;
    }
    marker.timer.cancel();
    this.outstandingMarkers.delete(marker.nonce);

    const validYes = answer.matched && answer.actualDigest === marker.expectDigest;
    if (!validYes) {
      this.positionFrozen = true;
      this.generation += 1;
      marker.resolve(false);
      // F2: Retire all remaining prior-generation markers immediately so no stale gen-1 reply can advance or unfreeze.
      this.cancelAllOutstandingMarkers(false);
      this.options.channel.emitStale(this.options.sessionId, "witness-mismatch", true);
      return true;
    }

    // Never rewind confirmedPosition (R24).
    if (marker.rangeEnd > this.confirmedPosition) {
      this.confirmedPosition = marker.rangeEnd;
    }
    this.positionFrozen = false;
    marker.resolve(true);
    return true;
  }

  /**
   * Issue a standalone live-batch marker (R24, V12) bound to `[rangeStart, rangeEnd]`.
   */
  async issueBatchMarker(params: {
    readonly rangeStart: bigint;
    readonly rangeEnd: bigint;
    readonly expectedSnapshot: OwnedSessionSnapshot;
  }): Promise<boolean> {
    if (this.outstandingMarkers.size > 0) {
      // Missed middle marker / overlapping range: freeze position and refuse advance (R24).
      this.positionFrozen = true;
      return false;
    }
    if (params.rangeEnd <= this.confirmedPosition || this.positionFrozen) {
      return false;
    }
    const projection = computeOwnedProjection(params.expectedSnapshot);
    if (!projection.ok || projection.duplicateIds) {
      this.positionFrozen = true;
      return false;
    }
    if (!this.options.channel.enabled()) return false;
    return this.awaitMarker({
      rangeStart: params.rangeStart,
      rangeEnd: params.rangeEnd,
      expectDigest: projection.digest,
    });
  }

  awaitMarker(params: {
    readonly groupId?: string;
    readonly rangeStart: bigint;
    readonly rangeEnd: bigint;
    readonly expectDigest: string;
  }): Promise<boolean> {
    const nonce = `mk_${this.generation}_${++this.nextNonceCounter}`;
    return new Promise<boolean>((resolve) => {
      const timer = this.options.scheduler.setTimeout(() => {
        const active = this.outstandingMarkers.get(nonce);
        if (active) {
          this.outstandingMarkers.delete(nonce);
          this.positionFrozen = true;
          this.generation += 1;
          this.cancelAllOutstandingMarkers(false);
          this.options.channel.emitStale(this.options.sessionId, "witness-timeout", true);
          resolve(false);
        }
      }, this.witnessTimeoutMs);

      this.outstandingMarkers.set(nonce, {
        groupId: params.groupId,
        nonce,
        generation: this.generation,
        rangeStart: params.rangeStart,
        rangeEnd: params.rangeEnd,
        expectDigest: params.expectDigest,
        resolve,
        timer,
      });

      this.options.channel.emitCheck({
        ...(params.groupId !== undefined ? { groupId: params.groupId } : {}),
        markerNonce: nonce,
        sessionId: this.options.sessionId,
        machineId: this.options.binding.machineId,
        consumerId: this.options.binding.consumerId,
        linkId: this.options.binding.linkId,
        attachmentId: this.options.binding.attachmentId,
        historyId: this.options.binding.historyId,
        generation: this.generation,
        rangeStart: params.rangeStart.toString(),
        rangeEnd: params.rangeEnd.toString(),
        expectDigest: params.expectDigest,
      });
    });
  }

  private cancelPendingAck(accepted: boolean): void {
    if (!this.pendingAck) return;
    const pending = this.pendingAck;
    this.pendingAck = undefined;
    pending.timer.cancel();
    pending.resolve(accepted);
  }

  private cancelAllOutstandingMarkers(accepted: boolean): void {
    for (const [nonce, marker] of [...this.outstandingMarkers.entries()]) {
      this.outstandingMarkers.delete(nonce);
      marker.timer.cancel();
      marker.resolve(accepted);
    }
  }
}
