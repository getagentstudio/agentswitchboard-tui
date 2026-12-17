import { expect, test } from "bun:test";
import { launchEndpoint } from "#app/launch/launch-endpoint";

test("with no endpoint flags agstui attaches to the local fixture machine", () => {
  expect(launchEndpoint(undefined, undefined)).toEqual({
    serviceId: "00000000-0000-4000-8000-000000000001",
    endpointId: "claude-local",
  });
});

test("both endpoint flags name the far machine the attachment serves", () => {
  expect(launchEndpoint("01900000-0000-7000-8000-000000000050", "far-mac-0051")).toEqual({
    serviceId: "01900000-0000-7000-8000-000000000050",
    endpointId: "far-mac-0051",
  });
});

test("one endpoint flag without the other is refused, never read as the fixture machine", () => {
  expect(() => launchEndpoint("01900000-0000-7000-8000-000000000050", undefined)).toThrow(
    "name one machine together",
  );
  expect(() => launchEndpoint(undefined, "far-mac-0051")).toThrow("name one machine together");
});
