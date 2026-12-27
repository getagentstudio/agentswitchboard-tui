import { expect, test } from "bun:test";
import { startCaptureChrome } from "./chrome-devtools.ts";

const missingFramework = "Chrome exited SIGABRT dyld[8206]: Library not loaded: @executable_path/../Frameworks/Google Chrome Framework.framework/Google Chrome Framework\n" +
  "  Referenced from: /private/tmp/com.google.Chrome.code_sign_clone/code_sign_clone.example/Google Chrome";

function startup(...failures: string[]) {
  const events: string[] = [];
  const launch = () => {
    events.push("launch");
    const failure = failures.shift();
    return {
      async loadPage(url: string) {
        events.push(url);
        if (failure) throw new Error(failure);
        return "page";
      },
      async close() {
        events.push("close");
      },
    };
  };
  return { launch, events };
}

test("a missing framework in the macOS Chrome clone closes before one fresh launch", async () => {
  const { launch, events } = startup(missingFramework);
  const { chrome, session } = await startCaptureChrome(launch, "capture");
  expect(session).toBe("page");
  expect(events).toEqual(["launch", "capture", "close", "launch", "capture"]);
  await chrome.close();
});

test("two missing frameworks allow a third launch after cleanup", async () => {
  const { launch, events } = startup(missingFramework, missingFramework);
  const { chrome, session } = await startCaptureChrome(launch, "capture");
  expect(session).toBe("page");
  expect(events).toEqual(["launch","capture","close","launch","capture","close","launch","capture"]);
  await chrome.close();
});

test("a third clone failure propagates with no fourth launch", async () => {
  const last = missingFramework.replace("8206", "9290");
  const { launch, events } = startup(missingFramework, missingFramework, last);
  await expect(startCaptureChrome(launch, "capture")).rejects.toThrow(last);
  expect(events).toEqual(Array(3).fill(["launch", "capture", "close"]).flat());
});

test("an unrelated second error ends retry immediately", async () => {
  const { launch, events } = startup(missingFramework, "DevTools deadline");
  await expect(startCaptureChrome(launch, "capture")).rejects.toThrow("DevTools deadline");
  expect(events).toEqual(["launch","capture","close","launch","capture","close"]);
});

test("other startup failures are never retried", async () => {
  for (const reason of [
    missingFramework.replace("SIGABRT", "SIGTERM"),
    missingFramework.replace("com.google.Chrome.code_sign_clone", "Applications"),
    "DevTools deadline: Page.loadEventFired",
  ]) {
    const { launch, events } = startup(reason);
    await expect(startCaptureChrome(launch, "capture")).rejects.toThrow(reason);
    expect(events).toEqual(["launch", "capture", "close"]);
  }
});
