import { mintOperationId } from "#app/approvals/operation-id-minting";
import type { GatewayTarget } from "#gateway/transport/gateway-frames";

/** Created sessions use the optimistic screen ID for the whole lifetime of the shim. */
export class SessionAliasMap {
  private readonly targets = new Map<string, GatewayTarget>();
  private readonly screens = new Map<string, string>();
  private readonly operations = new Map<string, string>();
  constructor(private readonly now: () => number) {}
  operationIdForClient(clientId: string): string {
    const previous = this.operations.get(clientId);
    if (previous) return previous;
    const operation = mintOperationId(this.now());
    this.operations.set(clientId, operation);
    return operation;
  }
  bind(screenId: string, target: GatewayTarget): void {
    const old = this.targets.get(screenId);
    const screen = this.screens.get(target.sessionId);
    if (
      (screen !== undefined && screen !== screenId) ||
      (old &&
        (old.sessionId !== target.sessionId ||
          old.endpoint.endpointId !== target.endpoint.endpointId ||
          old.endpoint.serviceId !== target.endpoint.serviceId))
    )
      throw new Error("Conflicting session identity");
    this.targets.set(screenId, target);
    this.screens.set(target.sessionId, screenId);
  }
  targetFor(screenId: string): GatewayTarget | undefined {
    return this.targets.get(screenId);
  }
  routerId(screenId: string): string {
    return this.targets.get(screenId)?.sessionId ?? screenId;
  }
  screenId(routerId: string): string {
    return this.screens.get(routerId) ?? routerId;
  }
}
