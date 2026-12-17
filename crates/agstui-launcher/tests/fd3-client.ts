import assert from "node:assert/strict";
import { writeSync } from "node:fs";
import { createFd3PlatformFetch } from "../../../packages/agentstudio-gateway-client/src/transport/fd3-relay-fetch.ts";

const send = createFd3PlatformFetch(3);
const endpoint = "http://agentstudio-gateway.invalid/mcp";
async function post(body: string): Promise<string> {
  return (await send(endpoint, { method: "POST", body })).text();
}

// Inject bytes which were already in transit before the client could see the EOF.
function crossedFrame(id: number, op: number, body = ""): void {
  const header = Buffer.alloc(9);
  header.writeUInt32LE(id);
  header[4] = op;
  header.writeUInt32LE(Buffer.byteLength(body), 5);
  const bytes = Buffer.concat([header, Buffer.from(body)]);
  assert.equal(writeSync(3, bytes), bytes.length);
}

// Close-delimited body completion proves the real relay already released slot 1.
assert.equal(await (await send(endpoint)).text(), "first");
crossedFrame(1, 4);
crossedFrame(1, 2, "late payload");
crossedFrame(1, 3);
assert.equal(await post("second"), "ok");

const live = await send(endpoint, { headers: { accept: "text/event-stream" } });
assert.equal(live.headers.get("content-type"), "text/event-stream");
assert(live.body);
const reader = live.body.getReader();
let event = "";
while (!event.includes("\n\n")) {
  const part = await reader.read();
  assert(!part.done);
  event += new TextDecoder().decode(part.value);
}
assert.equal(event, "data: live\n\n");
assert.equal(await post("while-live"), "page");
assert.equal((await reader.read()).done, true);
assert.equal(await post("complete"), "done");
crossedFrame(6, 2, "never opened");
// Keep the process alive until the supervisor terminates it.
await send(endpoint);
