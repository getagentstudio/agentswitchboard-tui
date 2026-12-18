import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { createServer } from "node:http";
import { connect, Socket } from "node:net";
import { fileURLToPath } from "node:url";

const endpoint = "http://agentstudio-gateway.invalid/mcp";
const filename = fileURLToPath(import.meta.url);
const scenario = process.argv.at(-1);

async function runClient(): Promise<void> {
  const { createFd3PlatformFetch } = await import("./fd3-relay-fetch.ts");
  const send = createFd3PlatformFetch(3, scenario === "overflow" ? 256 : undefined);
  const call = (name: string, signal?: AbortSignal): Promise<Response> =>
    send(endpoint, {
      method: "POST",
      unix: "/unused/by-fd3",
      timeout: false,
      redirect: "error",
      headers: { "content-type": "application/json", "agentstudio-wire-version": "1" },
      body: JSON.stringify({
        jsonrpc: "2.0",
        id: 7,
        method: "tools/call",
        params: { name, padding: "★".repeat(6000) },
      }),
      signal,
    });
  if (scenario === "oversize" || scenario === "bad-op" || scenario === "unknown") {
    await assert.rejects(call("session_read_page"), /relay frame/i);
    return;
  }
  if (scenario === "truncated" || scenario === "ambiguous" || scenario === "invalid-chunk") {
    await assert.rejects(async () => {
      await (await call("session_read_page")).text();
    }, /HTTP/);
    return;
  }
  if (scenario === "overflow") {
    const slow = await call("events_observe");
    const healthy = await call("session_read_page");
    assert.equal(await healthy.text(), "ok");
    await assert.rejects(slow.text(), /FD 3 stream unread body exceeds limit/);
    // A reset and its late data must not poison a newly opened channel either.
    assert.equal(await (await call("session_capabilities")).text(), "fresh");
    return;
  }
  const abort = new AbortController();
  const live = await call("events_observe", abort.signal);
  assert.equal(live.headers.get("content-type"), "text/event-stream");
  assert(live.body);
  const reader = live.body.getReader();
  let text = "";
  while (!text.includes("\n\n")) {
    const part = await reader.read();
    assert(!part.done);
    text += new TextDecoder().decode(part.value);
  }
  assert.equal(text, "data: hello\n\n");
  const page = await call("session_read_page");
  assert.equal(page.status, 200);
  assert.deepEqual(await page.json(), { jsonrpc: "2.0", id: 7, result: "response ★" });
  abort.abort();
  await assert.rejects(reader.read(), { name: "AbortError" });
  // A subsequent response proves RESET was flushed before the child exits.
  assert.equal((await call("gateway_stats")).status, 204);
}

function wire(id: number, op: number, payload = Buffer.alloc(0)): Buffer {
  const header = Buffer.alloc(9);
  header.writeUInt32LE(id);
  header[4] = op;
  header.writeUInt32LE(payload.length, 5);
  return Buffer.concat([header, payload]);
}

// Node's extra stdio pipe is a full-duplex Unix socketpair. Bun receives its end as FD 3.
async function bridge(bun: string): Promise<void> {
  let resets = 0,
    opens = 0,
    requests = 0;
  const server = createServer(async (req, res): Promise<void> => {
    assert.equal(req.method, "POST");
    assert.equal(req.url, "/mcp");
    assert.equal(req.headers.host, "agentstudio-gateway.invalid");
    assert.equal(req.headers.connection, "close");
    assert.equal(req.headers["agentstudio-wire-version"], "1");
    let body = "";
    req.setEncoding("utf8");
    for await (const part of req) body += part;
    assert.equal(Buffer.byteLength(body), Number(req.headers["content-length"]));
    assert(body.includes("★".repeat(6000)));
    requests++;
    if (scenario === "truncated" || scenario === "ambiguous" || scenario === "invalid-chunk") {
      const malformed = {
        truncated: "Content-Length: 100\r\n\r\nx",
        ambiguous: "Content-Length: 2\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n",
        "invalid-chunk": "Transfer-Encoding: chunked\r\n\r\nZZ\r\n",
      };
      res.socket?.end("HTTP/1.1 200 OK\r\n" + malformed[scenario]);
    } else if (body.includes("events_observe")) {
      if (scenario === "close") {
        res.socket?.write(
          "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: hello\n\n",
        );
      } else {
        res.writeHead(200, { "Content-Type": "text/event-stream", "Transfer-Encoding": "chunked" });
        res.write("data: hello\n\n");
      }
    } else if (body.includes("session_read_page")) {
      assert.equal(resets, 0);
      const reply = JSON.stringify({ jsonrpc: "2.0", id: 7, result: "response ★" });
      res.writeHead(
        200,
        scenario === "chunked" ? { "Transfer-Encoding": "chunked" } : { "Content-Length": Buffer.byteLength(reply) },
      );
      res.end(reply);
    } else {
      assert(body.includes("gateway_stats"));
      assert.equal(resets, 1);
      res.writeHead(204).end();
    }
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const address = server.address();
  assert(address && typeof address !== "string");
  const child = spawn(bun, [filename, "--client", scenario ?? ""], {
    stdio: ["ignore", "inherit", "inherit", "pipe"],
    timeout: 8000,
  });
  const channel = child.stdio[3];
  assert(channel instanceof Socket);
  channel.on("error", (error: NodeJS.ErrnoException): void => {
    if (error.code !== "ECONNRESET" && error.code !== "EPIPE") throw error;
  });
  let pending = Buffer.alloc(0);
  const sockets = new Map<number, Socket>();
  channel.on("data", (bytes: Buffer): void => {
    pending = Buffer.concat([pending, bytes]);
    while (pending.length >= 9) {
      const id = pending.readUInt32LE();
      const op = pending[4];
      const size = pending.readUInt32LE(5);
      assert(size <= 16384);
      if (pending.length < 9 + size) return;
      const data = pending.subarray(9, 9 + size);
      pending = pending.subarray(9 + size);
      if (scenario === "overflow") {
        if (op === 1 && id === 1) {
          channel.write(wire(1, 2, Buffer.from("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n")));
        }
        if (op === 1 && id === 3) {
          assert.equal(resets, 1);
          channel.write(Buffer.concat([
            wire(1, 2, Buffer.from("late again")),
            wire(3, 2, Buffer.from("HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nfresh")),
            wire(3, 3),
          ]));
        }
        if (op === 1 && id === 2) {
          channel.write(
            Buffer.concat([
              wire(1, 2, Buffer.alloc(512)),
              wire(1, 2, Buffer.alloc(512)),
              wire(1, 2, Buffer.alloc(512)),
            ]),
          );
        }
        if (op === 4) {
          assert.equal(id, 1);
          resets++;
          channel.write(
            Buffer.concat([
              wire(1, 2, Buffer.from("late")),
              wire(1, 3),
              wire(2, 2, Buffer.from("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")),
              wire(2, 3),
            ]),
          );
        }
        continue;
      }
      if (op === 1) {
        assert.equal(size, 0);
        assert(!sockets.has(id));
        opens++;
        if (["oversize", "bad-op", "unknown"].includes(scenario ?? "")) {
          const bad = wire(scenario === "unknown" ? id + 1 : id, scenario === "bad-op" ? 255 : 2);
          if (scenario === "oversize") bad.writeUInt32LE(16385, 5);
          channel.write(bad);
          continue;
        }
        const socket = connect(address.port, "127.0.0.1");
        sockets.set(id, socket);
        socket.on("error", (error: NodeJS.ErrnoException): void => {
          if (error.code !== "ECONNRESET" && error.code !== "EPIPE") throw error;
        });
        socket.on("data", (reply: Buffer): void => {
          if (channel.destroyed || !channel.writable) return;
          // Fragment both the frame header and the HTTP syntax.
          for (let i = 0; i < reply.length; i += 7) {
            const fragment = wire(id, 2, Buffer.from(reply.subarray(i, i + 7)));
            channel.write(fragment.subarray(0, 4));
            channel.write(fragment.subarray(4));
          }
        });
        socket.on("end", (): void => {
          if (channel.destroyed || !channel.writable) return;
          if (sockets.delete(id)) channel.write(wire(id, 3));
        });
      } else if (op === 2) {
        sockets.get(id)?.write(data);
      } else if (op === 4) {
        assert.equal(size, 0);
        if (scenario === "close" || scenario === "chunked") assert.equal(id, 1);
        resets++;
        sockets.get(id)?.destroy();
        sockets.delete(id);
      } else assert.fail("unexpected operation");
    }
  });
  try {
    const [code, signal] = await once(child, "exit");
    assert.equal(code, 0, String(signal));
    if (scenario === "overflow") assert.equal(resets, 1);
    if (scenario === "close" || scenario === "chunked") {
      assert.equal(opens, 3);
      assert.equal(requests, 3);
      assert.equal(resets, 1);
    }
  } finally {
    channel.destroy();
    for (const socket of sockets.values()) socket.destroy();
    server.closeAllConnections();
    server.close();
    if (child.exitCode === null) child.kill();
  }
}

if (!process.versions.bun) {
  const bun = process.argv[2];
  assert(bun);
  await bridge(bun);
} else if (process.argv.at(-2) === "--client") {
  await runClient();
  process.exit(0);
} else {
  const { test } = await import("bun:test");
  for (const name of [
    "chunked",
    "close",
    "oversize",
    "bad-op",
    "unknown",
    "truncated",
    "ambiguous",
    "invalid-chunk",
    "overflow",
  ]) {
    test(
      "inherited FD 3 " + name,
      async (): Promise<void> => {
        const child = Bun.spawn(["node", filename, process.execPath, name], {
          stdout: "pipe",
          stderr: "pipe",
        });
        const [status, err] = await Promise.all([child.exited, new Response(child.stderr).text()]);
        assert.equal(status, 0, err);
      },
      12000,
    );
  }
}
