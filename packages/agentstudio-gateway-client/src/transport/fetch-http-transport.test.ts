import { expect, test } from "bun:test";
import { createServer } from "node:http";
import { once } from "node:events";
import { createGatewayClient } from "#gateway/transport/gateway-client";
import { Effect, Schema } from "#gateway/effect-runtime";
import { createPortableGatewayClient } from "#gateway/transport/gateway-client-core";
import { createFetchHttpTransport } from "#gateway/transport/fetch-http-transport";

function recordingFetch(): { calls: unknown[]; fetchImpl: typeof fetch } {
  const calls: unknown[] = [];
  const fetchImpl = Object.assign(
    async (input: Parameters<typeof fetch>[0], init?: RequestInit): Promise<Response> => {
      calls.push({ input, init });
      return new Response();
    },
    { preconnect(): void {} },
  );
  return { calls, fetchImpl };
}

test("HTTPS or literal loopback only, without credentials, query or fragment", (): void => {
  const { fetchImpl, calls } = recordingFetch();
  for (const endpointUrl of ["http://127.1.2.3:1234", "http://[::1]", "https://example.org/custom"])
    expect(() => createFetchHttpTransport({ endpointUrl, fetchImpl })).not.toThrow();
  for (const endpointUrl of [
    "bad",
    "ftp://127.0.0.1",
    "http://example.org",
    "http://localhost",
    "http://10.0.0.1",
    "http://[::ffff:127.0.0.1]",
    "http://127.1",
    "https://u@example.org",
    "https://:p@example.org",
    "https://example.org/?q=x",
    "https://example.org/#fragment",
  ])
    expect(() => createFetchHttpTransport({ endpointUrl, fetchImpl })).toThrow();
  expect(calls).toHaveLength(0);
});

test("static headers cannot override protocol, inject credentials or control framing", (): void => {
  const { fetchImpl, calls } = recordingFetch();
  for (const name of [
    "Host",
    "Content-Length",
    "transfer-encoding",
    "connection",
    "keep-alive",
    "te",
    "trailer",
    "upgrade",
    "proxy-connection",
    "proxy-authenticate",
    "proxy-authorization",
    "AUTHORIZATION",
    "Cookie",
    "X-Api-Key",
    "Agentstudio-Wire-Version",
    "content-type",
    "Accept",
  ])
    expect(() =>
      createFetchHttpTransport({
        endpointUrl: "https://example.org",
        fetchImpl,
        headers: { [name]: "x" },
      }),
    ).toThrow("Reserved gateway header");
  expect(calls).toHaveLength(0);
});

test("invalid name and CR/LF/NUL in raw headers are rejected before fetch", async (): Promise<void> => {
  const { fetchImpl, calls } = recordingFetch();
  const options = { endpointUrl: "https://example.org", fetchImpl };
  const transport = createFetchHttpTransport(options);
  for (const [name, value] of [
    ["", "x"],
    ["bad name", "x"],
    ["bad:", "x"],
    ["ok", "a\rb"],
    ["ok", "a\nb"],
    ["ok", "a\0b"],
  ] as const) {
    const headers = { [name]: value };
    expect(() => createFetchHttpTransport({ ...options, headers })).toThrow(
      "Invalid gateway header",
    );
    await expect(
      transport.send({
        path: "/mcp",
        method: "GET",
        signal: new AbortController().signal,
        headers,
      }),
    ).rejects.toThrow("Invalid gateway header");
  }
  expect(calls).toHaveLength(0);
});

test("normalized custom endpoint, fixed header snapshot and redirect refusal", async (): Promise<void> => {
  const { fetchImpl, calls } = recordingFetch();
  const headers = { "X-Client": "test" };
  const transport = createFetchHttpTransport({
    endpointUrl: "https://example.org/a/../custom",
    fetchImpl,
    headers,
  });
  headers["X-Client"] = "changed";
  const signal = new AbortController().signal;
  await transport.send({
    method: "POST",
    path: "/mcp",
    headers: { accept: "application/json" },
    body: "{}",
    signal,
  });
  expect(calls).toEqual([
    {
      input: "https://example.org/custom",
      init: {
        method: "POST",
        redirect: "error",
        body: "{}",
        signal,
        headers: { "X-Client": "test", accept: "application/json" },
      },
    },
  ]);
});

test("portable client sends JSON-RPC and decodes SSE over loopback HTTP", async (): Promise<void> => {
  const calls: unknown[] = [];
  const server = createServer(async (req, res): Promise<void> => {
    let body = "";
    for await (const chunk of req) body += chunk;
    const rpc = Schema.decodeUnknownSync(
      Schema.Struct({ id: Schema.String, params: Schema.Struct({ name: Schema.String }) }),
    )(JSON.parse(body));
    calls.push([
      req.method,
      req.url,
      req.headers["agentstudio-wire-version"],
      rpc.id,
      rpc.params.name,
    ]);
    if (req.headers.accept === "text/event-stream") {
      res.writeHead(200, { "Content-Type": "text/event-stream" });
      res.end(
        'event: snapshotEnd\ndata: {"cursor":{"epoch":"1","sequence":"0"}}\n\nevent: ended\ndata: {"reason":"completed"}\n\n',
      );
    } else {
      const structuredContent = { sessions: [] };
      res.setHeader("Content-Type", "application/json");
      res.end(
        JSON.stringify({
          jsonrpc: "2.0",
          id: rpc.id,
          result: {
            isError: false,
            structuredContent,
            content: [{ type: "text", text: JSON.stringify(structuredContent) }],
          },
        }),
      );
    }
  });
  server.listen(0, "127.0.0.1");
  try {
    await once(server, "listening");
    const address = server.address();
    if (!address || typeof address === "string") throw new Error("No loopback port");
    const transport = createFetchHttpTransport({
      endpointUrl: "http://127.0.0.1:" + address.port,
      fetchImpl: fetch,
    });
    let id = 0;
    const client = createPortableGatewayClient({ transport, nextRequestId: () => String(++id) });
    const signal = new AbortController().signal;
    expect(await Effect.runPromise(client.listSessions({}, signal))).toEqual({ sessions: [] });
    const endpoint = { serviceId: "00000000-0000-4000-8000-000000000001", endpointId: "local" };
    const frames = await Effect.runPromise(
      client.observe({ endpoint, sessionId: "fixture" }, signal),
    );
    expect((await Array.fromAsync(frames)).map((frame) => frame.kind)).toEqual([
      "snapshotEnd",
      "ended",
    ]);
    expect(calls).toEqual([
      ["POST", "/mcp", "1", "1", "session_list"],
      ["POST", "/mcp", "1", "2", "events_observe"],
    ]);
  } finally {
    server.close();
    server.closeAllConnections();
  }
});

test("HTTP and Unix facades retain the fetch available at construction", async (): Promise<void> => {
  const original = globalThis.fetch;
  const first = recordingFetch();
  const later = recordingFetch();
  try {
    globalThis.fetch = first.fetchImpl;
    const http = createGatewayClient({ kind: "http", endpointUrl: "https://example.org" });
    const unix = createGatewayClient({ kind: "unixSocket", socketPath: "/fixture/socket" });
    globalThis.fetch = later.fetchImpl;
    for (const client of [http, unix]) {
      await expect(
        Effect.runPromise(client.listSessions({}, new AbortController().signal)),
      ).rejects.toThrow("Gateway response did not supply application/json");
    }
    expect(first.calls).toHaveLength(2);
    expect(first.calls[0]).toMatchObject({ input: "https://example.org/mcp" });
    expect(first.calls[1]).toMatchObject({
      init: { unix: "/fixture/socket", timeout: false, redirect: "error" },
    });
    expect(later.calls).toHaveLength(0);
  } finally {
    globalThis.fetch = original;
  }
});
