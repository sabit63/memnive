import assert from "node:assert/strict";
import test from "node:test";

import { JSDOM } from "jsdom";
import type { ReactElement } from "react";

import {
  DashboardApiError,
  type DashboardApi,
} from "../../packages/dashboard/src/api.js";
import { mountDashboard } from "../../packages/dashboard/src/bootstrap.js";

const origin = "http://127.0.0.1:4100";
const secretKey = "memnive-csrf";
/** Secrets in the server's format: 32 bytes as base64url. */
const first = "first_launch-1".padEnd(43, "A");
const second = "second_launch-2".padEnd(43, "B");

function openPage(t: test.TestContext, url: string): JSDOM["window"] {
  const { window } = new JSDOM("<div id='app'></div>", { url });
  Object.defineProperty(globalThis, "window", {
    configurable: true,
    value: window,
  });
  t.after(() => {
    Reflect.deleteProperty(globalThis, "window");
  });
  return window;
}

/**
 * Mount the page and let it read the session, which the server answers with
 * the status that `answer` gives for the secret sent. Returns the secret of
 * each session request, and the one of the heartbeat after an accepted one.
 */
async function mount(
  t: test.TestContext,
  window: JSDOM["window"],
  answer: (secret: string | null) => number,
  beforeAnswer?: () => void,
) {
  const root = window.document.querySelector("#app");
  let api: DashboardApi | undefined;
  mountDashboard(root, (container) => {
    assert.equal(container, root);
    return {
      render(value) {
        api = (value as ReactElement<{ dashboardApi: DashboardApi }>).props
          .dashboardApi;
      },
    };
  });
  const sessions: Array<string | null> = [];
  let heartbeat: string | null | undefined;
  let status = 0;
  const fetched = t.mock.method(
    globalThis,
    "fetch",
    async (input: RequestInfo | URL, init?: RequestInit) => {
      const secret = new Headers(init?.headers).get("x-memnive-csrf");
      if (input === "/api/heartbeat") {
        heartbeat = secret;
        return new Response(null, { status: 204 });
      }
      assert.equal(input, "/api/session");
      sessions.push(secret);
      beforeAnswer?.();
      status = answer(secret);
      if (status !== 200) return new Response(null, { status });
      return Response.json({
        schemaVersion: 1,
        destination: "a".repeat(64),
        csrfToken: secret,
        applicationVersion: "0.1.0",
      });
    },
  );
  assert.ok(api);
  const failure: unknown = await api
    .heartbeat()
    .catch((error: unknown) => error);
  fetched.mock.restore();
  // The page fails only as the last answer of the session says.
  if (status === 200) assert.equal(failure, undefined);
  else {
    assert.ok(failure instanceof DashboardApiError);
    assert.deepEqual([failure.kind, failure.status], ["session", status]);
  }
  return { sessions, heartbeat };
}

/**
 * Mount the page and return the secret its only session request sends. The
 * server answers that request with `status`.
 */
async function mountedSecret(
  t: test.TestContext,
  window: JSDOM["window"],
  status = 200,
  beforeAnswer?: () => void,
): Promise<string | null> {
  const { sessions } = await mount(t, window, () => status, beforeAnswer);
  assert.equal(sessions.length, 1);
  return sessions[0] ?? null;
}

void test("mountDashboard takes the launch secret out of the address and keeps it for a reload", async (t) => {
  const window = openPage(t, `${origin}/#k=${first}`);
  const entries = window.history.length;
  assert.equal(await mountedSecret(t, window), first);
  assert.equal(window.location.href, `${origin}/`);
  assert.equal(window.history.length, entries);
  assert.equal(window.localStorage.length, 0);

  // Reloading a view finds the secret in the session storage.
  window.location.hash = "#/records";
  assert.equal(await mountedSecret(t, window), first);
  assert.equal(window.location.hash, "#/records");

  // A new launch replaces it once the server accepts its secret.
  window.location.hash = `#k=${second}`;
  assert.equal(await mountedSecret(t, window), second);
  assert.equal(window.location.hash, "");
  assert.equal(await mountedSecret(t, window), second);
});

void test("mountDashboard keeps the accepted secret when a link carries another one", async (t) => {
  const window = openPage(t, `${origin}/#k=${first}`);
  assert.equal(await mountedSecret(t, window), first);
  assert.equal(await mountedSecret(t, window), first);

  // A fragment in another format is not a launch secret.
  for (const hash of ["#k=bad", `#k=${second}B`, `#k=${second.slice(1)}`]) {
    window.location.hash = hash;
    assert.equal(await mountedSecret(t, window), first);
  }

  // One that only looks like a launch secret is tried, but does not last. Once
  // the server refuses it, the page goes on with the stored one.
  for (const status of [401, 403, 500]) {
    window.location.hash = `#k=${second}`;
    const { sessions, heartbeat } = await mount(t, window, (secret) =>
      secret === first ? 200 : status,
    );
    assert.deepEqual(sessions, status === 500 ? [second] : [second, first]);
    assert.equal(heartbeat, status === 500 ? undefined : first);
    assert.equal(window.location.hash, "");
    assert.equal(window.sessionStorage.getItem(secretKey), first);
    assert.equal(await mountedSecret(t, window), first);
  }
});

void test("mountDashboard asks for a new launch only after the server refused the stored secret as well", async (t) => {
  for (const status of [401, 403]) {
    const window = openPage(t, `${origin}/#k=${first}`);
    assert.equal(await mountedSecret(t, window), first);

    // The server was restarted, and the link carries a secret of neither run.
    window.location.hash = `#k=${second}`;
    const { sessions, heartbeat } = await mount(t, window, () => status);
    assert.deepEqual(sessions, [second, first]);
    assert.equal(heartbeat, undefined);
    assert.equal(window.sessionStorage.getItem(secretKey), null);
    assert.equal(await mountedSecret(t, window, status), null);
  }
});

void test("mountDashboard forgets a stored secret only when the server refuses that one", async (t) => {
  // A launch secret that was not answered yet survives a reload.
  const window = openPage(t, `${origin}/#k=${first}`);
  assert.equal(await mountedSecret(t, window, 500), first);
  assert.equal(await mountedSecret(t, window, 429), first);

  for (const status of [401, 403]) {
    window.sessionStorage.setItem(secretKey, first);
    // A newer secret arrives while the server refuses the older one.
    await mountedSecret(t, window, status, () => {
      window.sessionStorage.setItem(secretKey, second);
    });
    assert.equal(await mountedSecret(t, window, status), second);
    assert.equal(await mountedSecret(t, window, status), null);
  }
});

void test("mountDashboard sends no secret when the page was not launched", async (t) => {
  for (const hash of ["", "#/records", "#k=", "#k=not%20a%20secret"]) {
    const window = openPage(t, `${origin}/${hash}`);
    assert.equal(await mountedSecret(t, window, 403), null);
    assert.equal(window.location.hash, hash);
  }
});

void test("mountDashboard uses the launch secret when the session storage is unavailable", async (t) => {
  const window = openPage(t, `${origin}/#k=${first}`);
  Object.defineProperty(window, "sessionStorage", {
    get() {
      throw new Error("storage is disabled");
    },
  });
  assert.equal(await mountedSecret(t, window), first);
  assert.equal(window.location.hash, "");
  assert.equal(await mountedSecret(t, window, 403), null);
});

void test("mountDashboard rejects a missing root before creating a React root", () => {
  assert.throws(
    () =>
      mountDashboard(null, () => {
        throw new Error("createRoot must not run");
      }),
    /Dashboard root is missing/u,
  );
});
