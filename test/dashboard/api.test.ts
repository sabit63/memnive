import assert from "node:assert/strict";
import test from "node:test";

import {
  DashboardApi,
  DashboardApiError,
  invokeAllPages,
  invokeValue,
} from "../../packages/dashboard/src/api.ts";

import { dashboardErrorMessage } from "../../packages/dashboard/src/read-messages.js";

import { searchPage } from "./knowledge-fixtures.js";

const STAGE_ID = "01234567-89ab-4def-8abc-0123456789ab";
const ABC_SHA256 =
  "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

void test("DashboardApi read sends the Worker operation and returns its typed value", async (t) => {
  const calls: Array<{ readonly url: string; readonly init?: RequestInit }> =
    [];
  const value = {
    hits: [],
    candidates: 0,
    knownAt: "2026-11-14T00:00:00Z",
    searchRoute: { lexical: true, semantic: "disabled" },
    diagnostics: [],
  };
  mockFetch(
    t,
    [
      ...sessionResponses(),
      json({ schemaVersion: 1, result: { ok: true, value } }),
      json({
        schemaVersion: 1,
        result: {
          ok: true,
          value: {
            hits: [],
            diagnostics: [],
            nextCursor: "following",
            knownAt: value.knownAt,
          },
        },
      }),
    ],
    calls,
  );
  const api = new DashboardApi();
  const reports: string[] = [];
  api.onConnectionChange((state) => reports.push(state));
  const signal = new AbortController().signal;
  const result = await api.read(
    "memory.search",
    { query: "日本語" },
    undefined,
    signal,
  );
  assert.deepEqual(result, value);
  assert.equal(result.candidates, 0);
  assert.equal(calls.at(-1)?.url, "/api/dashboard/read");
  assert.equal(calls.at(-1)?.init?.signal, signal);
  assert.deepEqual(calls.at(-1)?.init?.headers, {
    "content-type": "application/json",
    "x-memnive-csrf": "csrf",
    "x-memnive-destination": "a".repeat(64),
  });
  const globalBody = calls.at(-1)?.init?.body;
  assert.ok(typeof globalBody === "string");
  assert.deepEqual(JSON.parse(globalBody), {
    schemaVersion: 1,
    operation: "memory.search",
    input: { query: "日本語" },
  });
  const page = await api.read(
    "memory.find",
    { period: {}, cursor: "next" },
    STAGE_ID,
  );
  assert.equal(page.nextCursor, "following");
  const projectBody = calls.at(-1)?.init?.body;
  assert.ok(typeof projectBody === "string");
  assert.deepEqual(JSON.parse(projectBody), {
    schemaVersion: 1,
    operation: "memory.find",
    input: { period: {}, cursor: "next" },
    scopeId: STAGE_ID,
  });
  assert.deepEqual(reports, ["ready", "ready"]);
});

void test("DashboardApi validates each successful read against its operation", async (t) => {
  const topics = { items: [], knownAt: "2026-11-14T00:00:00Z" };
  mockFetch(t, [
    ...sessionResponses(),
    ...[topics, { hits: [] }, topics].map((value) =>
      json({ schemaVersion: 1, result: { ok: true, value } }),
    ),
  ]);
  const api = new DashboardApi();
  assert.deepEqual(await api.read("topic.list", {}), topics);
  for (const operation of ["memory.search", "memory.get"] as const) {
    await assert.rejects(
      api.read(operation, { query: "alpha" }),
      (error) =>
        error instanceof DashboardApiError &&
        error.kind === "operation" &&
        error.message.startsWith("The response is invalid."),
    );
  }
});

void test("DashboardApi read converts Worker failures including conflicts", async (t) => {
  for (const [response, kind, code, status, message] of [
    [
      json({
        schemaVersion: 1,
        result: {
          ok: false,
          error: { code: "SCOPE_DENIED", message: "denied" },
        },
      }),
      "operation",
      "SCOPE_DENIED",
      undefined,
      "denied",
    ],
    [
      json({
        schemaVersion: 1,
        result: { ok: false, error: { code: "CONFLICT", message: "changed" } },
      }),
      "conflict",
      "CONFLICT",
      undefined,
      "changed",
    ],
  ] as const) {
    await t.test(String(message), async (t) => {
      mockFetch(t, [...sessionResponses(), response]);
      const api = new DashboardApi();
      await assert.rejects(
        () => api.read("memory.get", {}),
        (error) =>
          error instanceof DashboardApiError &&
          error.kind === kind &&
          error.code === code &&
          error.status === status &&
          error.message === message,
      );
      assert.equal(api.connection, status === 503 ? "error" : "ready");
    });
  }
});

void test("DashboardApi shares session and heartbeat across concurrent initial requests", async () => {
  const paths: string[] = [];
  const api = new DashboardApi(async (input) => {
    const path = requestPath(input);
    paths.push(path);
    if (path === "/api/session")
      return json({
        schemaVersion: 1,
        destination: "a".repeat(64),
        csrfToken: "csrf",
        applicationVersion: "0.1.0",
      });
    if (path === "/api/heartbeat") return new Response(null, { status: 204 });
    return json({
      schemaVersion: 1,
      result: { ok: true, value: "ready" },
    });
  });
  const results = await Promise.all(
    Array.from({ length: 7 }, () => api.invoke("system.status", {})),
  );
  assert.deepEqual(
    results,
    Array.from({ length: 7 }, () => "ready"),
  );
  assert.equal(paths.filter((path) => path === "/api/session").length, 1);
  assert.equal(paths.filter((path) => path === "/api/heartbeat").length, 1);
  assert.equal(paths.length, 9);
  await api.heartbeat();
  assert.equal(paths.filter((path) => path === "/api/heartbeat").length, 2);
});

void test("DashboardApi releases failed initialization so concurrent callers can retry", async () => {
  let sessions = 0;
  let heartbeats = 0;
  const api = new DashboardApi(async (input) => {
    const path = requestPath(input);
    if (path === "/api/session") {
      sessions += 1;
      return sessions === 1
        ? json({}, 503)
        : json({
            schemaVersion: 1,
            destination: "a".repeat(64),
            csrfToken: "csrf",
            applicationVersion: "0.1.0",
          });
    }
    if (path === "/api/heartbeat") {
      heartbeats += 1;
      return new Response(null, { status: heartbeats === 1 ? 503 : 204 });
    }
    return json({
      schemaVersion: 1,
      result: { ok: true, value: "ready" },
    });
  });
  const failed = await Promise.allSettled([
    api.invoke("system.status", {}),
    api.invoke("system.status", {}),
  ]);
  assert.equal(sessions, 1);
  for (const result of failed) {
    assert.equal(result.status, "rejected");
    if (result.status === "rejected") {
      assert.ok(result.reason instanceof DashboardApiError);
      assert.equal(result.reason.kind, "session");
    }
  }
  await assert.rejects(() => api.heartbeat(), DashboardApiError);
  await api.heartbeat();
  assert.equal(sessions, 2);
  assert.equal(heartbeats, 2);
  assert.equal(await api.invoke("system.status", {}), "ready");
});

void test("DashboardApi write helper attaches config revision and safe failure details", async (t) => {
  const calls: Array<{ readonly url: string; readonly init?: RequestInit }> =
    [];
  mockFetch(
    t,
    [
      ...sessionResponses(),
      json({
        schemaVersion: 1,
        result: {
          schemaVersion: 1,
          operation: "admin.config.get",
          result: {
            ok: true,
            value: { key: "revision", value: 9 },
          },
        },
      }),
      json({
        schemaVersion: 1,
        result: {
          schemaVersion: 1,
          operation: "admin.provider.add",
          result: {
            ok: false,
            error: {
              code: "CONFLICT",
              reason: "PROVIDER_IN_USE",
              message: "Request rejected by domain policy.",
              details: {
                providerId: "example-provider",
                referenceCount: 2,
                secret: { shouldNotEscape: true },
              },
            },
          },
        },
      }),
    ],
    calls,
  );
  const api = new DashboardApi();

  await assert.rejects(
    () =>
      api.invokeWriteAtLatestRevision(
        "admin.provider.add",
        { providerId: "example-provider" },
        { scopeScoped: false },
      ),
    (error) =>
      error instanceof DashboardApiError &&
      error.kind === "conflict" &&
      error.reason === "PROVIDER_IN_USE" &&
      error.details?.providerId === "example-provider" &&
      error.details?.referenceCount === 2 &&
      error.details?.secret === undefined,
  );
  const body = calls.at(-1)?.init?.body;
  assert.equal(typeof body, "string");
  const request = JSON.parse(body) as {
    readonly expectedConfigRevision?: number;
    readonly scopeId?: string;
  };
  assert.equal(request.expectedConfigRevision, 9);
  assert.equal("scopeId" in request, false);
});

void test("DashboardApi returns opaque export transfer metadata", async (t) => {
  const calls: Array<{ readonly url: string; readonly init?: RequestInit }> =
    [];
  const responses = [
    ...sessionResponses(),
    json({
      schemaVersion: 1,
      result: {
        schemaVersion: 1,
        operation: "admin.config.get",
        result: { ok: true, value: { key: "revision", value: 7 } },
      },
    }),
    json({
      schemaVersion: 1,
      result: {
        schemaVersion: 1,
        operation: "admin.data.export",
        result: {
          ok: true,
          value: {
            status: "exported",
            scopeId: STAGE_ID,
            recordCount: 1,
            bytes: 3,
          },
        },
        transfer: {
          schemaVersion: 1,
          kind: "download",
          stageId: STAGE_ID,
          sizeBytes: 3,
          sha256: ABC_SHA256,
        },
      },
    }),
  ];
  mockFetch(t, responses, calls);
  const api = new DashboardApi();
  const result = await api.invokeTransferAction(
    "admin.data.export",
    { scopeId: STAGE_ID },
    STAGE_ID,
    { kind: "export" },
  );

  assert.deepEqual(result.transfer, {
    kind: "download",
    stageId: STAGE_ID,
    sizeBytes: 3,
    sha256: ABC_SHA256,
  });
  const body = calls.at(-1)?.init?.body;
  assert.equal(typeof body, "string");
  const request = JSON.parse(body) as {
    expectedConfigRevision: number;
    transfer: { kind: string };
  };
  assert.equal(request.expectedConfigRevision, 7);
  assert.deepEqual(request.transfer, { kind: "export" });
});

void test("DashboardApi heartbeat caches its session and classifies session and network failures", async (t) => {
  await t.test("cached session", async (t) => {
    const calls: Array<{ readonly url: string; readonly init?: RequestInit }> =
      [];
    mockFetch(
      t,
      [...sessionResponses(), new Response(null, { status: 204 })],
      calls,
    );
    const api = new DashboardApi();
    await api.heartbeat();
    await api.heartbeat();
    assert.deepEqual(
      calls.map((call) => call.url),
      ["/api/session", "/api/heartbeat", "/api/heartbeat"],
    );
  });

  for (const [name, response] of [
    [
      "status",
      json(
        {
          schemaVersion: 1,
          destination: "a".repeat(64),
          csrfToken: "csrf",
          applicationVersion: "0.1.0",
        },
        503,
      ),
    ],
    [
      "shape",
      json({ schemaVersion: 1, destination: "a".repeat(64), csrfToken: 1 }),
    ],
    [
      "missing schemaVersion",
      json({
        destination: "a".repeat(64),
        csrfToken: "csrf",
        applicationVersion: "0.1.0",
      }),
    ],
    ["invalid json", new Response("not json")],
  ] as const) {
    await t.test(`session ${name}`, async (t) => {
      mockFetch(t, [response]);
      await assert.rejects(
        () => new DashboardApi().heartbeat(),
        (error) =>
          error instanceof DashboardApiError &&
          error.kind === "session" &&
          error.message ===
            "Restart memnive dashboard --http and open the printed URL.",
      );
    });
  }

  await t.test("heartbeat status", async (t) => {
    mockFetch(t, [
      json({
        schemaVersion: 1,
        destination: "a".repeat(64),
        csrfToken: "csrf",
        applicationVersion: "0.1.0",
      }),
      json({ error: "offline" }, 503),
    ]);
    await assert.rejects(
      () => new DashboardApi().heartbeat(),
      (error) =>
        error instanceof DashboardApiError &&
        error.kind === "network" &&
        error.status === 503,
    );
  });

  await t.test("fetch rejection", async (t) => {
    t.mock.method(globalThis, "fetch", async () => {
      throw new Error("socket closed");
    });
    await assert.rejects(
      () => new DashboardApi().heartbeat(),
      (error) =>
        error instanceof DashboardApiError &&
        error.kind === "session" &&
        error.message === "Dashboard connection unavailable",
    );
  });
});

void test("DashboardApi reports whether each Worker request reached the Worker", async () => {
  let workerStatus = 200;
  let workerRejects = false;
  let heartbeatRejects = false;
  const api = new DashboardApi(async (input, init) => {
    const path = requestPath(input);
    if (path === "/api/session")
      return json({
        schemaVersion: 1,
        destination: "a".repeat(64),
        csrfToken: "csrf",
        applicationVersion: "0.1.0",
      });
    if (path === "/api/heartbeat") {
      if (heartbeatRejects) throw new Error("socket closed");
      return new Response(null, { status: 204 });
    }
    init?.signal?.throwIfAborted();
    if (workerRejects) throw new Error("socket closed");
    return json(
      {
        schemaVersion: 1,
        result:
          path === "/api/dashboard/read"
            ? { ok: true, value: searchPage([]) }
            : { ok: true, value: "ready" },
      },
      workerStatus,
    );
  });
  const reports: string[] = [];
  const unsubscribe = api.onConnectionChange((connection) =>
    reports.push(connection),
  );

  // The heartbeat reaches only the Dashboard server.
  await api.heartbeat();
  assert.equal(api.connection, undefined);
  await api.invoke("system.status", {});
  assert.equal(api.connection, "ready");
  workerStatus = 503;
  await assert.rejects(() => api.invoke("system.status", {}));
  assert.equal(api.connection, "error");
  // A rejected operation still reached the Worker.
  workerStatus = 400;
  await assert.rejects(() => api.invoke("system.status", {}));
  assert.equal(api.connection, "ready");
  const cancelled = new AbortController();
  cancelled.abort();
  await assert.rejects(() =>
    api.read("memory.search", { query: "alpha" }, undefined, cancelled.signal),
  );
  assert.equal(api.connection, "ready");
  workerRejects = true;
  await assert.rejects(
    () => api.read("memory.search", { query: "alpha" }),
    (error) => error instanceof DashboardApiError && error.kind === "network",
  );
  assert.equal(api.connection, "error");
  workerRejects = false;
  workerStatus = 200;
  await api.read("memory.search", { query: "alpha" });
  assert.equal(api.connection, "ready");
  heartbeatRejects = true;
  await assert.rejects(() => api.heartbeat());
  assert.equal(api.connection, "error");

  unsubscribe();
  await api.invoke("system.status", {});
  assert.equal(api.connection, "ready");
  assert.deepEqual(reports, [
    "ready",
    "error",
    "ready",
    "error",
    "ready",
    "error",
  ]);
});

void test("DashboardApi keeps the connection on 429 and marks 504 as disconnected", async () => {
  let workerStatus = 429;
  const api = new DashboardApi(async (input) => {
    const path = requestPath(input);
    if (path === "/api/session") return sessionResponses()[0]!;
    if (path === "/api/heartbeat") return new Response(null, { status: 204 });
    if (workerStatus === 429)
      return new Response("dashboard is busy", { status: 429 });
    return json(
      workerStatus === 200
        ? { schemaVersion: 1, result: { ok: true, value: searchPage([]) } }
        : {
            schemaVersion: 1,
            error: { code: workerStatus, message: "dashboard request failed" },
          },
      workerStatus,
    );
  });
  const reports: string[] = [];
  api.onConnectionChange((connection) => reports.push(connection));
  const read = () => api.read("memory.search", { query: "alpha" });
  const refused = async (status: number) => {
    workerStatus = status;
    for (const send of [read, () => api.invoke("system.status", {})])
      await assert.rejects(
        send,
        (error) =>
          error instanceof DashboardApiError && error.status === status,
      );
  };

  // A busy Dashboard server did not ask the Worker, so nothing is known yet.
  await refused(429);
  assert.equal(api.connection, undefined);
  for (const status of [503, 504]) {
    workerStatus = 200;
    await read();
    assert.equal(api.connection, "ready");
    await refused(429);
    assert.equal(api.connection, "ready");
    await refused(status);
    assert.equal(api.connection, "error");
    await refused(429);
    assert.equal(api.connection, "error");
  }
  assert.deepEqual(reports, [
    "ready",
    "error",
    "error",
    "ready",
    "error",
    "error",
  ]);
});

void test("DashboardApi keeps the connection when the session or the heartbeat is refused as busy", async () => {
  let token = "first";
  let busy: string | undefined;
  let refusal = 429;
  let workerStatus = 200;
  const api = new DashboardApi(async (input, init) => {
    const path = requestPath(input);
    if (path === busy)
      return json(
        { schemaVersion: 1, error: { code: refusal, message: "refused" } },
        refusal,
      );
    if (path === "/api/session")
      return json({
        schemaVersion: 1,
        destination: "a".repeat(64),
        csrfToken: token,
        applicationVersion: "0.1.0",
      });
    if (new Headers(init?.headers).get("x-memnive-csrf") !== token)
      return new Response("csrf required", { status: 403 });
    if (path === "/api/heartbeat") return new Response(null, { status: 204 });
    return json(
      { schemaVersion: 1, result: { ok: true, value: "ready" } },
      workerStatus,
    );
  });
  const reports: string[] = [];
  api.onConnectionChange((connection) => reports.push(connection));
  const status = () => api.invoke("system.status", {});
  const refused = (send: () => Promise<unknown>) =>
    assert.rejects(
      send,
      (error) => error instanceof DashboardApiError && error.status === 429,
    );

  // Nothing is known before the first answer, and 429 does not change that.
  for (const path of ["/api/session", "/api/heartbeat"]) {
    busy = path;
    await refused(() => api.heartbeat());
    assert.equal(api.connection, undefined);
  }

  for (const [connection, answer] of [
    ["ready", 200],
    ["error", 503],
  ] as const) {
    busy = undefined;
    workerStatus = answer;
    await status().catch(() => undefined);
    assert.equal(api.connection, connection);
    reports.length = 0;

    busy = "/api/heartbeat";
    await refused(() => api.heartbeat());
    // The token is outdated, and its renewal is refused.
    for (const path of ["/api/session", "/api/heartbeat"]) {
      busy = undefined;
      await api.heartbeat();
      token += "-renewed";
      busy = path;
      await refused(status);
    }
    assert.equal(api.connection, connection);
    assert.deepEqual(reports, []);
  }

  // Any other failure still reports the Worker as unreachable.
  busy = undefined;
  workerStatus = 200;
  await status();
  assert.equal(api.connection, "ready");
  busy = "/api/heartbeat";
  refusal = 503;
  await assert.rejects(() => api.heartbeat());
  assert.equal(api.connection, "error");
});

void test("DashboardApi marks 401 as disconnected and uses non-JSON response text", async () => {
  const api = new DashboardApi(async (input) => {
    const path = requestPath(input);
    if (path === "/api/session")
      return json({
        schemaVersion: 1,
        destination: "a".repeat(64),
        csrfToken: "csrf",
        applicationVersion: "0.1.0",
      });
    if (path === "/api/heartbeat") return new Response(null, { status: 204 });
    if (path === "/api/dashboard/system")
      return new Response("Dashboard server restarted", { status: 401 });
    return new Response("Read response is plain text", { status: 400 });
  });

  await assert.rejects(
    () => api.invoke("system.status", {}),
    (error) =>
      error instanceof DashboardApiError &&
      error.kind === "operation" &&
      error.message === "Dashboard server restarted",
  );
  assert.equal(api.connection, "error");

  await assert.rejects(
    () => api.read("memory.search", { query: "alpha" }),
    (error) =>
      error instanceof DashboardApiError &&
      error.kind === "operation" &&
      error.message === "Read response is plain text",
  );
});

/**
 * A Dashboard server's guards. A restart replaces the cookie and the launch
 * secret together, and the session is only read with both.
 */
function restartableServer() {
  let run = 1;
  const cookie = () => `cookie-${run}`;
  const secret = () => `secret-${run}`;
  // Every tab of the browser shares the cookie.
  let browserCookie = cookie();
  const accepted: string[] = [];
  const request: typeof fetch = async (input, init) => {
    const path = requestPath(input);
    if (browserCookie !== cookie())
      return new Response(
        "Restart memnive dashboard --http and open the printed URL.",
        { status: 401 },
      );
    if (new Headers(init?.headers).get("x-memnive-csrf") !== secret())
      return new Response("csrf required", { status: 403 });
    accepted.push(path);
    if (path === "/api/session")
      return json({
        schemaVersion: 1,
        destination: "a".repeat(64),
        csrfToken: secret(),
        applicationVersion: "0.1.0",
      });
    if (path === "/api/heartbeat") return new Response(null, { status: 204 });
    return json({ schemaVersion: 1, result: { ok: true, value: "ready" } });
  };
  return {
    accepted,
    restart: () => {
      run += 1;
    },
    /** Open the printed URL and return the new page's client. */
    launch: () => {
      browserCookie = cookie();
      return new DashboardApi(request, undefined, secret());
    },
  };
}

void test("DashboardApi cannot replay Worker operations from a page older than a Dashboard server restart", async (t) => {
  for (const [name, relaunched, status] of [
    ["with the old cookie", false, 401],
    ["with the cookie of a new launch in another tab", true, 403],
  ] as const) {
    await t.test(name, async () => {
      const server = restartableServer();
      const stale = server.launch();
      assert.equal(await stale.invoke("system.status", {}), "ready");

      server.restart();
      const fresh = relaunched ? server.launch() : undefined;
      server.accepted.length = 0;
      const operations = [
        () =>
          stale.invokeWrite(
            "admin.scope.create",
            { name: "stale" },
            { expectedConfigRevision: 0 },
          ),
        () => stale.invoke("system.status", {}),
        () => stale.read("memory.search", { query: "alpha" }),
        () => stale.remote({ action: "status" }),
        () => stale.deleteStage(STAGE_ID),
        () => stale.heartbeat(),
      ];
      const refused = (error: unknown) =>
        error instanceof DashboardApiError && error.status === status;
      // One at a time, and refused together so that they share a renewal.
      for (const operation of operations)
        await assert.rejects(operation, refused);
      for (const result of await Promise.allSettled(
        operations.map((operation) => operation()),
      ))
        assert.ok(result.status === "rejected" && refused(result.reason));
      assert.deepEqual(server.accepted, []);
      assert.equal(stale.connection, "error");

      // Only the page of the new launch reaches the Worker.
      if (fresh === undefined) return;
      assert.equal(await fresh.invoke("system.status", {}), "ready");
      assert.deepEqual(server.accepted, [
        "/api/session",
        "/api/heartbeat",
        "/api/dashboard/system",
      ]);
    });
  }
});

void test("DashboardApi renews an outdated CSRF token while the session accepts its launch secret", async () => {
  const secret = "launch-secret";
  let token = "first";
  let refuseAll = false;
  const readBodies: Array<RequestInit["body"]> = [];
  const sent: Array<{ readonly path: string; readonly csrf?: string }> = [];
  const api = new DashboardApi(
    async (input, init) => {
      const path = requestPath(input);
      const csrf = (init?.headers as Record<string, string> | undefined)?.[
        "x-memnive-csrf"
      ];
      if (path === "/api/dashboard/read") readBodies.push(init?.body);
      sent.push({ path, ...(csrf === undefined ? {} : { csrf }) });
      if (path === "/api/session" && csrf === secret)
        return json({
          schemaVersion: 1,
          destination: "a".repeat(64),
          csrfToken: token,
          applicationVersion: "0.1.0",
        });
      if (refuseAll || csrf !== token)
        return new Response("csrf required", { status: 403 });
      if (path === "/api/heartbeat") return new Response(null, { status: 204 });
      return json({
        schemaVersion: 1,
        result:
          path === "/api/dashboard/read"
            ? { ok: true, value: searchPage([]) }
            : { ok: true, value: "ready" },
      });
    },
    undefined,
    secret,
  );
  assert.equal(await api.invoke("system.status", {}), "ready");

  // The session yields a new token: the request is sent again once.
  token = "second";
  sent.length = 0;
  assert.equal(await api.invoke("system.status", {}), "ready");
  assert.deepEqual(sent, [
    { path: "/api/dashboard/system", csrf: "first" },
    { path: "/api/session", csrf: secret },
    { path: "/api/heartbeat", csrf: "second" },
    { path: "/api/dashboard/system", csrf: "second" },
  ]);
  assert.equal(api.connection, "ready");

  token = "third";
  await api.read("memory.search", { query: "alpha" });
  assert.equal(readBodies.length, 2);
  assert.ok(readBodies[0]);
  assert.equal(readBodies[1], readBodies[0]);

  // The heartbeat renews it the same way.
  token = "fourth";
  await api.heartbeat();
  assert.equal(await api.invoke("system.status", {}), "ready");

  // A refusal that a new token does not fix never reads as Connected.
  refuseAll = true;
  await assert.rejects(() => api.read("memory.search", { query: "alpha" }));
  assert.equal(api.connection, "error");
});

void test("DashboardApi keeps a renewed CSRF token when another refusal arrives during the renewal", async () => {
  const secret = "launch-secret";
  let token = "first";
  let holdHeartbeat = false;
  let releaseHeartbeat: (() => void) | undefined;
  let releaseRefusal: (() => void) | undefined;
  const api = new DashboardApi(
    async (input, init) => {
      const path = requestPath(input);
      const csrf = (init?.headers as Record<string, string> | undefined)?.[
        "x-memnive-csrf"
      ];
      if (path === "/api/session" && csrf === secret)
        return json({
          schemaVersion: 1,
          destination: "a".repeat(64),
          csrfToken: token,
          applicationVersion: "0.1.0",
        });
      if (csrf !== token) {
        // The search's refusal arrives only after the invoke has renewed.
        if (path === "/api/dashboard/read")
          await new Promise<void>((resolve) => {
            releaseRefusal = resolve;
          });
        return new Response("csrf required", { status: 403 });
      }
      if (path === "/api/heartbeat") {
        if (holdHeartbeat)
          await new Promise<void>((resolve) => {
            releaseHeartbeat = resolve;
          });
        return new Response(null, { status: 204 });
      }
      return json({
        schemaVersion: 1,
        result:
          path === "/api/dashboard/read"
            ? { ok: true, value: searchPage([]) }
            : { ok: true, value: "ready" },
      });
    },
    undefined,
    secret,
  );
  const settle = async (done: () => boolean) => {
    for (let turn = 0; turn < 200 && !done(); turn += 1)
      await new Promise((resolve) => setImmediate(resolve));
    assert.ok(done());
  };
  assert.equal(await api.invoke("system.status", {}), "ready");

  token = "second";
  holdHeartbeat = true;
  const invoked = api.invoke("system.status", {});
  const searched = api.read("memory.search", { query: "alpha" });
  // The invoke has read the new token and waits for its heartbeat.
  await settle(
    () => releaseHeartbeat !== undefined && releaseRefusal !== undefined,
  );
  releaseRefusal!();
  for (let turn = 0; turn < 20; turn += 1)
    await new Promise((resolve) => setImmediate(resolve));
  releaseHeartbeat!();
  assert.equal(await invoked, "ready");
  await searched;
  assert.equal(api.connection, "ready");
});

void test("DashboardApi invoke handles strict scope, envelopes, and every safe failure shape", async (t) => {
  await t.test("project scope requires an id", async (t) => {
    mockFetch(t, [...sessionResponses()]);
    const api = new DashboardApi();
    await assert.rejects(
      () => api.invoke("admin.worker.logs", {}, { scopeScoped: true }),
      (error) =>
        error instanceof DashboardApiError && error.kind === "operation",
    );
  });

  await t.test("complete admin envelope", async (t) => {
    const calls: Array<{ readonly url: string; readonly init?: RequestInit }> =
      [];
    mockFetch(
      t,
      [
        ...sessionResponses(),
        json({
          schemaVersion: 1,
          result: {
            schemaVersion: 1,
            operation: "admin.data.export",
            result: { ok: true, value: { status: "exported" } },
          },
        }),
      ],
      calls,
    );
    const api = new DashboardApi();
    assert.deepEqual(
      await api.invoke(
        "admin.data.export",
        { scopeId: STAGE_ID },
        {
          scopeScoped: true,
          scopeId: STAGE_ID,
          expectedConfigRevision: 4,
          transfer: { kind: "export" },
        },
      ),
      {
        schemaVersion: 1,
        operation: "admin.data.export",
        result: { ok: true, value: { status: "exported" } },
      },
    );
    assert.equal(calls.at(-1)?.url, "/api/dashboard/admin");
    const body = calls.at(-1)?.init?.body;
    assert.equal(typeof body, "string");
    assert.deepEqual(JSON.parse(body), {
      schemaVersion: 1,
      operation: "admin.data.export",
      input: { scopeId: STAGE_ID },
      scopeId: STAGE_ID,
      expectedConfigRevision: 4,
      transfer: { kind: "export" },
    });
  });

  for (const [name, body, status, expected] of [
    ["plain", "nope", 400, "nope"],
    ["fallback", { result: {} }, 400, "Dashboard request failed"],
  ] as const) {
    await t.test(`HTTP failure ${name}`, async (t) => {
      mockFetch(t, [
        ...sessionResponses(),
        typeof body === "string"
          ? new Response(body, { status })
          : json(body, status),
      ]);
      await assert.rejects(
        () => new DashboardApi().invoke("system.status", {}),
        (error) =>
          error instanceof DashboardApiError && error.message === expected,
      );
    });
  }

  await t.test("Core conflict keeps safe metadata", async (t) => {
    mockFetch(t, [
      ...sessionResponses(),
      json({
        schemaVersion: 1,
        result: {
          ok: false,
          error: {
            code: "CONFLICT",
            reason: "STALE",
            message: "stale",
            details: {
              flag: true,
              nullable: null,
              values: ["a", "b"],
              counts: [1, 2],
              mixed: [1, "two"],
              infinite: Number.POSITIVE_INFINITY,
              nested: { secret: true },
            },
          },
        },
      }),
    ]);
    await assert.rejects(
      () => new DashboardApi().invoke("admin.backup.create", {}),
      (error) =>
        error instanceof DashboardApiError &&
        error.kind === "conflict" &&
        error.code === "CONFLICT" &&
        error.message === "stale" &&
        error.reason === "STALE" &&
        error.details?.flag === true &&
        error.details?.nullable === null &&
        error.details?.mixed === undefined &&
        error.details?.nested === undefined,
    );
  });

  await t.test("nested Core failure uses defaults", async (t) => {
    mockFetch(t, [
      ...sessionResponses(),
      json({
        schemaVersion: 1,
        result: { result: { ok: false, error: { details: {} } } },
      }),
    ]);
    await assert.rejects(
      () => new DashboardApi().invoke("admin.backup.create", {}),
      (error) =>
        error instanceof DashboardApiError &&
        error.kind === "operation" &&
        error.message === "Dashboard operation failed" &&
        error.details === undefined,
    );
  });

  await t.test(
    "invalid JSON success rejects the malformed envelope",
    async (t) => {
      mockFetch(t, [...sessionResponses(), new Response("not json")]);
      await assert.rejects(
        () => new DashboardApi().invoke("system.status", {}),
        /response is invalid/u,
      );
    },
  );
});

void test("DashboardApi read and write helpers reject stale or malformed results", async (t) => {
  await t.test("read rejects non-record values", async (t) => {
    mockFetch(t, [
      ...sessionResponses(),
      json({ schemaVersion: 1, result: { ok: true, value: "not-an-object" } }),
    ]);
    await assert.rejects(
      () => new DashboardApi().read("memory.search", { query: "x" }),
      /response is invalid/u,
    );
  });

  await t.test("invalid current revision", async (t) => {
    mockFetch(t, [
      ...sessionResponses(),
      json({
        schemaVersion: 1,
        result: {
          result: { ok: true, value: { value: "bad" } },
        },
      }),
    ]);
    await assert.rejects(
      () =>
        new DashboardApi().invokeWriteAtLatestRevision(
          "admin.backup.create",
          {},
        ),
      (error) =>
        error instanceof DashboardApiError &&
        error.message === "Current configuration revision is unavailable",
    );
  });

  await t.test("explicit revision skips config read", async (t) => {
    const calls: Array<{ readonly url: string; readonly init?: RequestInit }> =
      [];
    mockFetch(
      t,
      [...sessionResponses(), json({ schemaVersion: 1, result: { ok: true } })],
      calls,
    );
    const api = new DashboardApi();
    await api.invokeWrite(
      "admin.backup.create",
      {},
      { expectedConfigRevision: 3 },
    );
    assert.equal(calls.length, 3);
    const body = calls.at(-1)?.init?.body;
    assert.equal(typeof body, "string");
    assert.equal(JSON.parse(body).expectedConfigRevision, 3);
  });
});

void test("DashboardApi sends its launch secret with every request", async () => {
  const secret = "launch-secret";
  const sent: string[] = [];
  const request: typeof fetch = async (input, init) => {
    const path = requestPath(input);
    if (new Headers(init?.headers).get("x-memnive-csrf") !== secret)
      return new Response("csrf required", { status: 403 });
    sent.push(`${init?.method ?? "GET"} ${path}`);
    if (path === "/api/session")
      return json({
        schemaVersion: 1,
        destination: "a".repeat(64),
        csrfToken: secret,
        applicationVersion: "0.1.0",
      });
    if (path === "/api/heartbeat") return new Response(null, { status: 204 });
    return new Response(null, {
      headers: { "content-length": "3", etag: `"${ABC_SHA256}"` },
    });
  };
  const stage = `/api/dashboard/stage/${STAGE_ID}`;
  const url = await new DashboardApi(request, undefined, secret).downloadStage({
    kind: "download",
    stageId: STAGE_ID,
    sizeBytes: 3,
    sha256: ABC_SHA256,
  });
  // The download manager's own GET carries no header, and no secret either.
  assert.equal(url, `${stage}?sha256=${ABC_SHA256}`);
  assert.deepEqual(sent, [
    "GET /api/session",
    "POST /api/heartbeat",
    `HEAD ${stage}`,
  ]);

  // A page without the secret, or with one from before a restart, says how to
  // open a new session.
  for (const outdated of ["", "outdated"])
    await assert.rejects(
      () => new DashboardApi(request, undefined, outdated).heartbeat(),
      {
        kind: "session",
        status: 403,
        message: "Restart memnive dashboard --http and open the printed URL.",
      },
    );
});

void test("DashboardApi stage lifecycle validates envelopes, integrity, and cleanup", async (t) => {
  for (const status of [204, 404]) {
    await t.test(`delete accepts ${status}`, async (t) => {
      mockFetch(t, [...sessionResponses(), new Response(null, { status })]);
      await new DashboardApi().deleteStage("stage / id");
    });
  }
  await t.test("delete rejects other failures", async (t) => {
    mockFetch(t, [...sessionResponses(), new Response(null, { status: 500 })]);
    await assert.rejects(
      () => new DashboardApi().deleteStage(STAGE_ID),
      (error) =>
        error instanceof DashboardApiError && error.kind === "transfer",
    );
  });

  await t.test("download HTTP failure", async (t) => {
    mockFetch(t, [...sessionResponses(), new Response(null, { status: 404 })]);
    await assert.rejects(
      () =>
        new DashboardApi().downloadStage({
          kind: "download",
          stageId: STAGE_ID,
          sizeBytes: 0,
          sha256: "0".repeat(64),
        }),
      /Export download failed/u,
    );
  });
  for (const transfer of [
    {
      kind: "download" as const,
      stageId: STAGE_ID,
      sizeBytes: 4,
      sha256: ABC_SHA256,
    },
    {
      kind: "download" as const,
      stageId: STAGE_ID,
      sizeBytes: 3,
      sha256: "0".repeat(64),
    },
  ]) {
    await t.test("download integrity mismatch", async (t) => {
      mockFetch(t, [
        ...sessionResponses(),
        new Response(null, {
          headers: { "content-length": "3", etag: `"${ABC_SHA256}"` },
        }),
      ]);
      await assert.rejects(
        () => new DashboardApi().downloadStage(transfer),
        /Export integrity verification failed/u,
      );
    });
  }
});

void test("system operation values retain their own result and value fields", async (t) => {
  const output = { result: { value: 3 }, value: 4 };
  mockFetch(t, [
    ...sessionResponses(),
    json({ schemaVersion: 1, result: { ok: true, value: output } }),
  ]);
  assert.deepEqual(
    await invokeValue(new DashboardApi(), "system.status", {}),
    output,
  );
});

function json(value: unknown, status = 200): Response {
  return new Response(JSON.stringify(value), {
    status,
    headers: { "content-type": "application/json" },
  });
}

function sessionResponses(): Response[] {
  return [
    json({
      schemaVersion: 1,
      destination: "a".repeat(64),
      csrfToken: "csrf",
      applicationVersion: "0.1.0",
    }),
    new Response(null, { status: 204 }),
  ];
}
function requestPath(input: RequestInfo | URL): string {
  return typeof input === "string"
    ? input
    : input instanceof URL
      ? input.href
      : input.url;
}
function apiWithSession(handler: typeof fetch): DashboardApi {
  return new DashboardApi(async (input, init) => {
    if (input === "/api/session")
      return json({
        schemaVersion: 1,
        destination: "a".repeat(64),
        csrfToken: "csrf",
        applicationVersion: "0.1.0",
      });
    if (input === "/api/heartbeat") return new Response(null, { status: 204 });
    return handler(input, init);
  });
}

function mockFetch(
  t: test.TestContext,
  responses: Response[],
  calls: Array<{ readonly url: string; readonly init?: RequestInit }> = [],
): void {
  let index = 0;
  t.mock.method(globalThis, "fetch", async (input, init) => {
    calls.push({ url: String(input), ...(init === undefined ? {} : { init }) });
    const response = responses[index];
    index += 1;
    if (response === undefined) throw new Error("unexpected fetch");
    return response;
  });
}

void test("read errors use the shared English UI mapping while retaining codes and safe details", async () => {
  for (const [code, expected, reason] of [
    ["INVALID_ARGUMENT", /Check the values/u],
    ["INVALID_ARGUMENT", /This snapshot expired/u, "CURSOR_EXPIRED"],
  ] as const) {
    const api = apiWithSession(async () => {
      return json({
        schemaVersion: 1,
        result: {
          ok: false,
          error: {
            code,
            reason,
            message: "参照した内容を確認できません。",
            details: { retryable: true },
          },
        },
      });
    });
    await assert.rejects(
      () =>
        api.read("memory.get", {
          target: { kind: "claim", id: STAGE_ID },
        }),
      (error) => {
        assert.ok(error instanceof DashboardApiError);
        assert.equal(error.code, code);
        assert.deepEqual(error.details, { retryable: true });
        assert.match(dashboardErrorMessage(error), expected);
        assert.doesNotMatch(dashboardErrorMessage(error), /[ぁ-んァ-ヶ一-龯]/u);
        return true;
      },
    );
  }
  for (const [code, reason, message, expected] of [
    [
      "STORAGE_UNAVAILABLE",
      "RESTORE_PENDING",
      "dashboard request failed",
      "The bundle restore may already have completed. Restart the Worker and check whether the restore completed. Do not repeat the restore unless it was rolled back.",
    ],
    [
      "CONFLICT",
      undefined,
      "dashboard request failed",
      "This changed since it was loaded. Refresh and try again.",
    ],
    [
      "CONFLICT",
      "MODEL_IN_USE",
      "dashboard request failed",
      "This changed since it was loaded. Refresh and try again.",
    ],
    [
      "NEW_ADMIN_ERROR",
      undefined,
      "dashboard request failed",
      "The request failed (NEW_ADMIN_ERROR).",
    ],
    [
      "NEW_ADMIN_ERROR",
      undefined,
      "The Provider is temporarily unavailable.",
      "The Provider is temporarily unavailable.",
    ],
  ] as const) {
    const error = new DashboardApiError("operation", message, undefined, {
      code,
      ...(reason && { reason }),
    });
    assert.equal(dashboardErrorMessage(error), expected);
  }
});

void test("read operations preserve Worker codes for shared UI guidance", async () => {
  for (const [status, code, expected] of [
    [409, "CONFLICT", /Refresh and try again/u],
    [503, "WORKER_UNAVAILABLE", /Worker is restarting or stopped/u],
  ] as const) {
    const api = apiWithSession(async () => {
      return json(
        {
          schemaVersion: 1,
          error: {
            code: status,
            message: "dashboard request failed",
            workerCode: code,
          },
        },
        status,
      );
    });
    await assert.rejects(
      () => api.read("profile.history", {}),
      (error) => {
        assert.ok(error instanceof DashboardApiError);
        assert.equal(error.kind, status === 409 ? "conflict" : "network");
        assert.equal(error.status, status);
        assert.equal(error.code, code);
        assert.equal(error.message, "dashboard request failed");
        assert.equal(error.reason, undefined);
        assert.equal(error.details, undefined);
        assert.match(dashboardErrorMessage(error), expected);
        return true;
      },
    );
  }
});

void test("HTTP errors ignore malformed Worker codes", async () => {
  for (const workerCode of ["/private/credential", "scope_denied"]) {
    const api = apiWithSession(async () => {
      return json(
        {
          schemaVersion: 1,
          error: { code: 403, message: "dashboard request failed", workerCode },
        },
        403,
      );
    });
    await assert.rejects(
      () =>
        api.read("memory.get", {
          target: { kind: "claim", id: STAGE_ID },
        }),
      (error) => error instanceof DashboardApiError && error.code === undefined,
    );
  }
});

void test("knowledge HTTP errors without Worker codes retain status-only fallbacks", async () => {
  // Status alone cannot identify a Worker code; only 409 has a conflict fallback.
  for (const status of [409, 503]) {
    const api = apiWithSession(async () => {
      return json(
        {
          schemaVersion: 1,
          error: { code: status, message: "dashboard request failed" },
        },
        status,
      );
    });
    await assert.rejects(
      () =>
        api.read("memory.get", {
          target: { kind: "claim", id: STAGE_ID },
        }),
      (error) => {
        assert.ok(error instanceof DashboardApiError);
        assert.equal(error.status, status);
        assert.equal(error.code, undefined);
        assert.equal(error.message, "dashboard request failed");
        assert.equal(error.details, undefined);
        assert.match(
          dashboardErrorMessage(error),
          status === 409 ? /Refresh and try again/u : /The request failed/u,
        );
        return true;
      },
    );
  }
});

void test("complete lists follow cursors through short and empty pages and preserve Scope and filters", async () => {
  const requests: Record<string, unknown>[] = [];
  const api = apiWithSession(async (input, init) => {
    const request = JSON.parse(
      typeof init?.body === "string" ? init.body : "{}",
    ) as Record<string, unknown>;
    requests.push(request);
    const cursor = (request.input as Record<string, unknown>).cursor;
    const page =
      cursor === "last"
        ? { items: [{ jobId: "last-job" }] }
        : cursor === "empty"
          ? { items: [], nextCursor: "last" }
          : { items: [{ jobId: "first-job" }], nextCursor: "empty" };
    return json({
      schemaVersion: 1,
      result: {
        schemaVersion: 1,
        operation: request.operation,
        result: { ok: true, value: page },
      },
    });
  });
  const result = await invokeAllPages(
    api,
    "admin.worker.logs",
    { limit: 100, state: "dead" },
    { scopeId: "scope-a", scopeScoped: true },
  );
  assert.deepEqual(result, {
    items: [{ jobId: "first-job" }, { jobId: "last-job" }],
  });
  assert.deepEqual(
    requests.map((request) => request.input),
    [
      { limit: 100, state: "dead" },
      { limit: 100, state: "dead", cursor: "empty" },
      { limit: 100, state: "dead", cursor: "last" },
    ],
  );
  assert.ok(
    requests.every(
      (request) =>
        request.scopeId === "scope-a" &&
        request.operation === "admin.worker.logs",
    ),
  );
});

void test("complete lists reject a failed later page instead of returning a partial list", async () => {
  const api = apiWithSession(async (input, init) => {
    const request = JSON.parse(
      typeof init?.body === "string" ? init.body : "{}",
    );
    return request.input.cursor
      ? json({ error: "Later page unavailable" }, 500)
      : json({
          schemaVersion: 1,
          result: {
            schemaVersion: 1,
            operation: request.operation,
            result: {
              ok: true,
              value: { items: [{ scopeId: "first" }], nextCursor: "next" },
            },
          },
        });
  });
  await assert.rejects(
    invokeAllPages(api, "admin.scope.list", { limit: 100 }),
    /Later page unavailable/u,
  );
});

void test("A malformed Remote response uses the recovery instructions, a refused one does not", async (t) => {
  const own = {
    session: "Reopen the app.",
    invalidResponse: "Update the app.",
  };
  const browser =
    "The response is invalid. Reload the Dashboard after updating the runtime.";
  const cases = [
    ["browser", undefined, json({ schemaVersion: 1 }), browser],
    ["not JSON", undefined, new Response("not json"), browser],
    ["own", own, json({ schemaVersion: 1 }), own.invalidResponse],
    ["refused", own, json({}, 409), "Dashboard request failed", "conflict"],
    [
      "refused with a reason",
      own,
      json(
        { schemaVersion: 1, error: { code: 400, message: "Invalid port" } },
        400,
      ),
      "Invalid port",
    ],
    [
      "refused in plain text",
      own,
      new Response("Dashboard is busy", { status: 429 }),
      "Dashboard is busy",
    ],
  ] as const;
  for (const [name, recovery, reply, message, kind = "operation"] of cases) {
    await t.test(name, async () => {
      const api = new DashboardApi(
        async (path) =>
          path === "/api/session"
            ? json({
                schemaVersion: 1,
                destination: "1".repeat(64),
                csrfToken: "csrf",
                applicationVersion: "1",
              })
            : reply,
        recovery,
      );
      await assert.rejects(api.remote({ action: "status" }), { kind, message });
    });
  }
});

void test("Remote status and CSRF renewal report a switch without rebinding Worker requests", async () => {
  const first = "1".repeat(64);
  const second = "2".repeat(64);
  let destination = first;
  const sent: string[] = [];
  const api = new DashboardApi(async (path, init) => {
    if (path === "/api/session")
      return json({
        schemaVersion: 1,
        destination,
        csrfToken: destination,
        applicationVersion: "1",
      });
    const headers = new Headers(init?.headers);
    if (headers.get("x-memnive-csrf") !== destination)
      return new Response("csrf required", { status: 403 });
    if (path === "/api/dashboard/remote") {
      assert.equal(headers.has("x-memnive-destination"), false);
      assert.equal(typeof init?.body, "string");
      assert.deepEqual(JSON.parse(init?.body as string), {
        schemaVersion: 1,
        action: "status",
      });
      return json({ schemaVersion: 1, mode: "offline", destination });
    }
    if (path === "/api/heartbeat") return new Response(null, { status: 204 });
    sent.push(headers.get("x-memnive-destination") ?? "");
    return new Response(null, { status: 412 });
  });
  let changes = 0;
  const unsubscribe = api.onSwitched(() => {
    changes++;
  });
  await api.remote({ action: "status" });
  assert.equal(changes, 0);
  destination = second;
  await api.remote({ action: "status" });
  assert.equal(changes, 2);
  assert.equal(api.connection, undefined);
  await assert.rejects(api.invoke("admin.scope.list", {}), { status: 412 });
  assert.equal(changes, 3);
  unsubscribe();
  await assert.rejects(api.invoke("system.status", {}), { status: 412 });
  await assert.rejects(api.read("memory.search", { query: "test" }), {
    status: 412,
  });
  assert.equal(changes, 3);
  assert.deepEqual(sent, [first, first, first]);
});

void test("Destructive writes are reported from the first start to the last end, without previews", async () => {
  const replies: Array<(response: Response) => void> = [];
  const api = apiWithSession(
    () => new Promise<Response>((resolve) => replies.push(resolve)),
  );
  const seen: boolean[] = [];
  const unsubscribe = api.onDestructiveWrite((running) => seen.push(running));
  const write = async (method: string, params: Record<string, unknown>) => {
    const before = replies.length;
    const done = api.invokeWrite(method, params, { expectedConfigRevision: 1 });
    while (replies.length === before)
      await new Promise((resolve) => setImmediate(resolve));
    return { done, reply: replies[before]! };
  };
  const ok = () => json({ schemaVersion: 1, result: { ok: true } });
  for (const [method, params] of [
    ["admin.data.purge", { dryRun: true }],
    ["admin.knowledge.rebuild", { mode: "preview" }],
    ["admin.scope.create", {}],
  ] as const) {
    const { done, reply } = await write(method, params);
    reply(ok());
    await done;
  }
  assert.deepEqual(seen, []);
  const purge = await write("admin.data.purge", {});
  const restore = await write("admin.backup.restore", {});
  assert.deepEqual(seen, [true]);
  purge.reply(ok());
  await purge.done;
  assert.deepEqual(seen, [true]);
  // One that failed has ended as well.
  restore.reply(json({}, 500));
  await assert.rejects(restore.done);
  assert.deepEqual(seen, [true, false]);
  unsubscribe();
});
