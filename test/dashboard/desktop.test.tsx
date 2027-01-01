import assert from "node:assert/strict";
import test from "node:test";
import { JSDOM } from "jsdom";
import React from "react";

const dom = new JSDOM("<!doctype html><html><body></body></html>", {
  url: "http://127.0.0.1/",
});
Object.defineProperties(globalThis, {
  document: { configurable: true, value: dom.window.document },
  HTMLElement: { configurable: true, value: dom.window.HTMLElement },
  navigator: { configurable: true, value: dom.window.navigator },
  React: { configurable: true, value: React },
  window: { configurable: true, value: dom.window },
});
const { cleanup, render, screen, waitFor, within } =
  await import("@testing-library/react");
const { DesktopDashboard } =
  await import("../../packages/dashboard/src/desktop.js");
const focusTargets = new WeakMap<HTMLDialogElement, HTMLElement>();
Object.assign(dom.window.HTMLDialogElement.prototype, {
  showModal(this: HTMLDialogElement) {
    focusTargets.set(this, document.activeElement as HTMLElement);
    this.open = true;
    within(this).queryAllByRole("button")[0]?.focus();
  },
  close(this: HTMLDialogElement) {
    this.open = false;
    this.dispatchEvent(new dom.window.Event("close"));
    focusTargets.get(this)?.focus();
  },
});

const scopeId = "018f47a2-1234-4123-8123-123456789abc";

function fixture(t: test.TestContext) {
  window.location.hash = "#/overview";
  window.localStorage.clear();
  const calls: Array<{ command: string; args?: Record<string, unknown> }> = [];
  let unavailable = false;
  let failedSave = false;
  let saving: Promise<void> | undefined;
  let malformed: string | undefined;
  let held: { operation: string; until: Promise<void> } | undefined;
  window.__TAURI__ = {
    core: {
      async invoke(command, args) {
        calls.push({ command, args });
        if (unavailable) throw new Error("sensitive Worker path");
        if (command === "dashboard_save_export") {
          await saving;
          if (failedSave) throw new Error("sensitive export path");
          return null;
        }
        if (args?.path === malformed) return { status: 200, body: {} };
        if (args?.path === "/api/session")
          return {
            status: 200,
            body: {
              schemaVersion: 1,
              destination: "a".repeat(64),
              csrfToken: "native",
              applicationVersion: "0.1.0",
            },
          };
        if (args?.path === "/api/dashboard/remote")
          return {
            status: 200,
            body: {
              schemaVersion: 1,
              destination: "a".repeat(64),
              mode: "standalone",
            },
          };
        if (args?.path === "/api/heartbeat") return { status: 204 };
        const body = args?.body as { operation?: string };
        const operation = body.operation ?? "";
        if (operation === held?.operation) await held.until;
        const values: Record<string, unknown> = {
          "system.status": { workerState: "ready" },
          "system.work": { items: [] },
          "system.diagnose": {
            storage: { state: "available" },
            pathDisplay: "~/core.db",
            sizeBytes: 0,
            checks: [],
          },
          "memory.find": {
            knownAt: "2026-11-14T00:00:00Z",
            hits: [],
            diagnostics: [],
          },
          "profile.list": { knownAt: "2026-11-14T00:00:00Z", items: [] },
          "profile.history": { knownAt: "2026-11-14T00:00:00Z", profile: null },
          "admin.database.status": {
            sizeBytes: 0,
            storage: { state: "available" },
            pathDisplay: "~/core.db",
          },
          "admin.scope.list": {
            items: [
              {
                scopeId: scopeId,
                name: "Sample",
                aliases: [],
                paths: [],
                allowGeneration: false,
                allowEmbedding: false,
              },
            ],
          },
          "admin.provider.list": {
            items: [],
            selection: { generation: null, vector: null },
          },
          "admin.backup.list": { items: [] },
          "admin.config.get": { key: "revision", value: 0 },
          "admin.data.export": {},
        };
        const value = values[operation] ?? {};
        const result =
          args?.path !== "/api/dashboard/admin"
            ? { ok: true, value }
            : {
                schemaVersion: 1,
                operation,
                result: { ok: true, value },
                ...(operation === "admin.data.export"
                  ? {
                      transfer: {
                        schemaVersion: 1,
                        kind: "download",
                        stageId: "2aee8868-5e49-43c3-8d9f-dd8fefbe9c49",
                        sizeBytes: 0,
                        sha256: "0".repeat(64),
                      },
                    }
                  : {}),
              };
        return { status: 200, body: { schemaVersion: 1, result } };
      },
    },
  };
  t.mock.method(globalThis, "fetch", () => {
    throw new Error("HTTP must not be used");
  });
  t.after(cleanup);
  return {
    calls,
    disconnect: () => {
      unavailable = true;
    },
    reconnect: () => {
      unavailable = false;
    },
    /** Answers a path in a form the Dashboard does not know. */
    garble: (path?: string) => {
      malformed = path;
    },
    failExport: (fails = true) => {
      failedSave = fails;
    },
    /** Keeps the save dialog open until the promise settles. */
    holdExport: (until: Promise<void>) => {
      saving = until;
    },
    /** Leaves the requests of an operation unanswered until the promise settles. */
    hold: (operation: string, until: Promise<void>) => {
      held = { operation, until };
    },
  };
}

// First in this file: the native client keeps the session it once read.
void test("Native recovery instructions name the app, not a URL or a page to reload", async (t) => {
  const worker = fixture(t);
  worker.garble("/api/session");
  const view = render(<DesktopDashboard />);
  await screen.findAllByText(
    "The Dashboard could not start. Quit and reopen the Memnive app.",
  );
  worker.garble("/api/dashboard/admin");
  screen.getByRole("button", { name: "Refresh" }).click();
  await screen.findAllByText(
    "The response is invalid. Quit and reopen the Memnive app after updating the runtime.",
  );
  assert.doesNotMatch(
    view.container.textContent ?? "",
    /--http|URL|Reload the Dashboard/u,
  );
});

void test("Native Dashboard restores navigation and database details, and reconnects without HTTP", async (t) => {
  const worker = fixture(t);
  const view = render(<DesktopDashboard />);
  await screen.findByText(/^(Connected|Standalone)$/u, {
    selector: '#connection[data-state="ready"]',
  });
  await screen.findByText("~/core.db");
  assert.equal(
    worker.calls.find((call) => call.args?.path === "/api/dashboard/system")
      ?.args?.destination,
    "a".repeat(64),
  );
  worker.disconnect();
  screen.getByRole("button", { name: "Refresh" }).click();
  await screen.findByText(/Unavailable/u, {
    selector: '#connection[data-state="error"]',
  });
  assert.doesNotMatch(
    view.container.textContent ?? "",
    /sensitive Worker path/,
  );
  assert.equal(
    screen.getByRole<HTMLButtonElement>("button", { name: "Overview" })
      .disabled,
    false,
  );
  worker.reconnect();
  window.dispatchEvent(new dom.window.Event("focus"));
  await screen.findByText(/^(Connected|Standalone)$/u, {
    selector: '#connection[data-state="ready"]',
  });
  assert.ok(worker.calls.every((call) => call.command === "dashboard_request"));
});

void test("Native navigation opens all seven Dashboard screens", async (t) => {
  const worker = fixture(t);
  render(<DesktopDashboard />);
  await screen.findByText(/^(Connected|Standalone)$/u, {
    selector: '#connection[data-state="ready"]',
  });
  for (const label of [
    "Records",
    "Graph",
    "Usage",
    "Scope",
    "Settings",
    "Backups",
    "Overview",
  ]) {
    within(screen.getByRole("navigation"))
      .getByRole("button", { name: label, exact: true })
      .click();
    await screen.findByRole("button", {
      name: label,
      exact: true,
      current: "page",
    });
  }
  assert.ok(worker.calls.every((call) => call.command === "dashboard_request"));
});

void test("Native exports use a verified stage and save dialog, preserve Scope and keep a failed one for a retry", async (t) => {
  const worker = fixture(t);
  const view = render(<DesktopDashboard />);
  screen.getByRole("button", { name: "Scope", exact: true }).click();
  const scope = await screen.findByRole<HTMLSelectElement>("combobox", {
    name: "Scope",
    exact: true,
  });
  await waitFor(() => assert.match(scope.textContent ?? "", /Sample/));
  scope.value = scopeId;
  scope.dispatchEvent(new dom.window.Event("change", { bubbles: true }));
  const exportButton = await screen.findByRole("button", {
    name: "Download export",
  });
  exportButton.click();
  await waitFor(() =>
    assert.ok(
      worker.calls.some((call) => call.command === "dashboard_save_export"),
    ),
  );
  await waitFor(() =>
    assert.ok(worker.calls.some((call) => call.args?.method === "DELETE")),
  );
  const exported = worker.calls.find(
    (call) =>
      (call.args?.body as { operation?: string })?.operation ===
      "admin.data.export",
  );
  assert.ok(exported?.args);
  assert.equal((exported.args.body as { scopeId?: string }).scopeId, scopeId);
  worker.failExport();
  await waitFor(() =>
    assert.equal((exportButton as HTMLButtonElement).disabled, false),
  );
  exportButton.click();
  await screen.findByText(
    "Sample: Export could not be saved. Retry, or choose another location.",
  );
  assert.doesNotMatch(
    view.container.textContent ?? "",
    /sensitive export path/,
  );
  const exports = () =>
    worker.calls.filter(
      (call) =>
        (call.args?.body as { operation?: string })?.operation ===
        "admin.data.export",
    ).length;
  const deletions = () =>
    worker.calls.filter((call) => call.args?.method === "DELETE").length;
  const saves = () =>
    worker.calls.filter((call) => call.command === "dashboard_save_export");
  // The export that is ready stays, and a retry saves it without another one.
  await waitFor(() =>
    assert.equal((exportButton as HTMLButtonElement).disabled, false),
  );
  assert.deepEqual([exports(), saves().length, deletions()], [2, 2, 1]);
  screen.getByRole("button", { name: "Retry" }).click();
  await waitFor(() => assert.equal(saves().length, 3));
  await screen.findByRole("button", { name: "Retry" });
  worker.failExport(false);
  screen.getByRole("button", { name: "Retry" }).click();
  await waitFor(() => assert.equal(deletions(), 2));
  assert.equal(exports(), 2);
  assert.equal(saves().length, 4);
  assert.deepEqual(saves()[3]?.args, saves()[1]?.args);
  assert.ok(!screen.queryByRole("button", { name: "Retry" }));
  // Another export replaces one that was never saved.
  worker.failExport();
  exportButton.click();
  await screen.findByRole("button", { name: "Retry" });
  worker.failExport(false);
  exportButton.click();
  await waitFor(() => assert.equal(deletions(), 4));
  assert.equal(exports(), 4);
});

void test("An export that could not be saved is released with its Scope or view", async (t) => {
  const worker = fixture(t);
  render(<DesktopDashboard />);
  const go = (label: string) =>
    screen.getByRole("button", { name: label, exact: true }).click();
  const choose = async (id: string) => {
    const scope = await screen.findByRole<HTMLSelectElement>("combobox", {
      name: "Scope",
      exact: true,
    });
    await waitFor(() => assert.match(scope.textContent ?? "", /Sample/));
    scope.value = id;
    scope.dispatchEvent(new dom.window.Event("change", { bubbles: true }));
  };
  const startExport = async () => {
    const button = await screen.findByRole<HTMLButtonElement>("button", {
      name: "Download export",
    });
    await waitFor(() => assert.ok(!button.disabled));
    button.click();
  };
  const released = () =>
    worker.calls.filter((call) => call.args?.method === "DELETE").length;
  const saves = () =>
    worker.calls.filter((call) => call.command === "dashboard_save_export")
      .length;
  const message =
    "Sample: Export could not be saved. Retry, or choose another location.";
  worker.failExport();
  go("Scope");
  await choose(scopeId);
  await startExport();
  await screen.findByText(message);
  assert.equal(released(), 0);

  await choose("");
  await waitFor(() => assert.equal(released(), 1));
  assert.ok(!screen.queryByRole("button", { name: "Retry" }));
  assert.ok(!screen.queryByText(message));

  await choose(scopeId);
  await startExport();
  await screen.findByRole("button", { name: "Retry" });
  go("Backups");
  await waitFor(() => assert.equal(released(), 2));
  assert.ok(!screen.queryByRole("button", { name: "Retry" }));

  // A save that fails after its Scope was left offers no retry either.
  go("Scope");
  const dialog = Promise.withResolvers<void>();
  worker.holdExport(dialog.promise);
  await startExport();
  await waitFor(() => assert.equal(saves(), 3));
  await choose("");
  assert.equal(released(), 2);
  dialog.resolve();
  await screen.findByText(message);
  await waitFor(() => assert.equal(released(), 3));
  assert.ok(!screen.queryByRole("button", { name: "Retry" }));
});

void test("Aborting a native request cancels it once, by the ID it was sent with", async (t) => {
  const worker = fixture(t);
  const answer = Promise.withResolvers<void>();
  worker.hold("admin.scope.list", answer.promise);
  const view = render(<DesktopDashboard />);
  /** The cancellation IDs of the Scope list requests, in the order sent. */
  const sent = () =>
    worker.calls
      .filter(
        ({ command, args }) =>
          command === "dashboard_request" &&
          (args?.body as { operation?: string } | null)?.operation ===
            "admin.scope.list",
      )
      .map(({ args }) => args?.cancelId);
  const cancelled = () =>
    worker.calls
      .filter(({ command }) => command === "dashboard_cancel")
      .map(({ args }) => args);
  await waitFor(() => assert.equal(sent().length, 1));
  const [first] = sent();
  assert.equal(typeof first, "string");
  assert.deepEqual(cancelled(), []);
  // A refresh gives up the list it waits for and asks for another.
  screen.getByRole("button", { name: "Refresh" }).click();
  await waitFor(() => assert.equal(sent().length, 2));
  const second = sent()[1];
  assert.notEqual(second, first);
  assert.deepEqual(
    cancelled().filter((args) => args?.cancelId === first),
    [{ cancelId: first }],
  );
  assert.ok(!cancelled().some((args) => args?.cancelId === second));
  // Leaving the page gives up the second one as well.
  view.unmount();
  assert.deepEqual(
    cancelled().filter((args) => args?.cancelId === second),
    [{ cancelId: second }],
  );
  // Every cancellation names a request that was sent, and none twice: the
  // late answers do not cancel again.
  answer.resolve();
  await new Promise((resolve) => setTimeout(resolve));
  const requested = new Set(
    worker.calls
      .filter(({ command }) => command === "dashboard_request")
      .map(({ args }) => args?.cancelId),
  );
  const ids = cancelled().map((args) => args?.cancelId);
  assert.equal(new Set(ids).size, ids.length);
  assert.ok(ids.every((id) => typeof id === "string" && requested.has(id)));
  assert.equal(ids.filter((id) => id === first || id === second).length, 2);
});
