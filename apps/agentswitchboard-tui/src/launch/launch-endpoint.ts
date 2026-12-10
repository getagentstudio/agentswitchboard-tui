import { fixtureEndpoint } from "#app/session/fixture-display";
import type { GatewayEndpoint } from "#app/session/gateway-attachment";

/**
 * The machine whose sessions `agstui` attaches to (`M11`): `--endpoint-service-id` and
 * `--endpoint-id` together name a far Mac served by `agentstudio-gateway --remote-link`;
 * with neither, the local gateway's fixture machine. One without the other is refused, so a
 * half-named machine never silently becomes the fixture one.
 */
export function launchEndpoint(
  serviceId: string | undefined,
  endpointId: string | undefined,
): GatewayEndpoint {
  if (serviceId === undefined && endpointId === undefined) return fixtureEndpoint;
  if (serviceId === undefined || endpointId === undefined) {
    throw new Error("--endpoint-service-id and --endpoint-id name one machine together");
  }
  return { serviceId, endpointId };
}
