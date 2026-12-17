import type { AttachedSession } from "#app/session/session-attachment";

export const fixtureSessionId = "ses_fixture";
/** The local Gateway's fixture machine: the endpoint its fixture sessions live on. */
export const fixtureEndpoint = {
  serviceId: "00000000-0000-4000-8000-000000000001",
  endpointId: "claude-local",
};
export const fixtureDirectory = "/switchboard-fixture/workspace";

export const fixtureCreatedAt = 1_700_000_000_000;
export const fixtureSession = {
  id: fixtureSessionId,
  title: "Switchboard attach fixture",
  workspace: {
    directory: fixtureDirectory,
    projectId: "fixture-project",
    name: "Fixture workspace",
  },
  created: fixtureCreatedAt,
} satisfies AttachedSession;
