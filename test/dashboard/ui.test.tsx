import assert from "node:assert/strict";
import test, { afterEach } from "node:test";
import React from "react";
import { adminOperationSchemas } from "@memnive/contracts";
import { App } from "../../packages/dashboard/src/app.js";
import { knownAt, otherScope, scopeId } from "./knowledge-fixtures.js";
import {
  act,
  cleanup,
  dom,
  failure,
  fireEvent,
  firstScope,
  globalScope,
  render,
  screen,
  stub,
  waitFor,
  within,
} from "./ui-fixture.js";

afterEach(cleanup);
const backupId = "01700000-0000-7000-8000-000000000001";
const backup = {
  backupId,
  format: "database",
  personaCount: 0,
  mayContainOriginals: true,
  includesScopePermissions: false,
  kind: "manual",
  applicationVersion: "0.1.0",
  bytes: 42,
  createdAt: knownAt,
};

function launch(view: string, worker: ReturnType<typeof stub>) {
  window.localStorage.clear();
  window.location.hash = `#/${view}`;
  return render(<App dashboardApi={worker.api} />);
}

void test("Overview shows the database size and diagnostic checks", async () => {
  const worker = stub(({ operation }) => {
    if (operation === "system.diagnose")
      return {
        storage: { state: "available" },
        pathDisplay: "~/core.db",
        sizeBytes: 2048,
        checks: [
          { id: "database", state: "pass" },
          {
            id: "generation",
            state: "warning",
            reason: "CREDENTIAL_MISSING",
            remediationCommand: "memnive provider test",
          },
          { id: "vector", state: "skipped" },
          {
            id: "capture",
            state: "warning",
            reason: "CAPTURE_DELIVERY_FAILED",
            remediationCommand: "memnive status --diagnose",
          },
        ],
      };
    return undefined;
  });
  launch("overview", worker);
  await screen.findByText("2.0 KiB");
  await screen.findByRole("option", { name: "Sample" });
  assert.ok(
    !worker.calls.some(({ operation }) =>
      ["system.status", "admin.provider.list"].includes(operation),
    ),
  );
  assert.equal(
    screen.queryByRole("button", { name: "Run full diagnostics" }),
    null,
  );
  assert.deepEqual(
    worker.calls.find(({ operation }) => operation === "system.diagnose")
      ?.input,
    {},
  );
  await screen.findByText("memnive provider test");
  await screen.findByText("memnive status --diagnose");
  screen.getByText(
    "Captured conversations could not be saved and are being retried (CAPTURE_DELIVERY_FAILED)",
  );
  assert.ok(worker.calls.every(({ scopeId: scope }) => scope === undefined));
});

void test("The sidebar shows the runtime's version", async () => {
  launch(
    "overview",
    stub(() => undefined),
  );
  await screen.findByText("v0.1.0");
});

void test("A periodic check connects after the first requests were refused as busy", async (t) => {
  let busy = true;
  const worker = stub(() =>
    busy ? new Response("dashboard is busy", { status: 429 }) : undefined,
  );
  const checks: (() => void)[] = [];
  const setTimer = window.setInterval.bind(window);
  t.mock.method(window, "setInterval", ((
    handler: () => void,
    timeout?: number,
  ) => {
    if (timeout === 30_000) checks.push(handler);
    return setTimer(handler, timeout);
  }) as typeof window.setInterval);
  const state = () =>
    document.querySelector("#connection")?.getAttribute("data-state");
  const statusCalls = () =>
    worker.calls.filter(({ operation }) => operation === "system.status")
      .length;
  // Settings, unlike Overview, reads nothing by itself every 30 seconds.
  launch("settings", worker);
  await screen.findAllByRole("alert");
  await screen.findByText("v0.1.0");
  assert.equal(worker.api.connection, undefined);
  assert.equal(state(), "pending");
  // The page's own reads are the first to ask.
  assert.equal(statusCalls(), 0);

  const check = checks.at(-1)!;
  check();
  await waitFor(() => assert.equal(statusCalls(), 1));
  assert.equal(state(), "pending");

  busy = false;
  check();
  await waitFor(() => assert.equal(state(), "ready"));
  assert.equal(statusCalls(), 2);

  // Once connected, the check is the heartbeat alone.
  check();
  await act(() => new Promise((resolve) => setTimeout(resolve, 20)));
  assert.equal(statusCalls(), 2);
});

void test("Overview recovers from a partial failure without hiding the Scopes", async () => {
  let unavailable = true;
  const worker = stub(({ operation }) =>
    operation === "system.diagnose" && unavailable
      ? failure(
          "WORKER_UNAVAILABLE",
          503,
          "Worker connection unavailable. Refresh to reconnect.",
        )
      : undefined,
  );
  launch("overview", worker);
  assert.equal(
    (await screen.findByRole("alert")).textContent,
    "The Worker is restarting or stopped. Try again shortly.",
  );
  await screen.findByRole("option", { name: "global" });
  unavailable = false;
  const connection = screen.getByRole("button", { name: "Refresh" });
  const status = document.getElementById("connection")!;
  assert.equal(status.getAttribute("aria-live"), "polite");
  assert.equal(
    document.getElementById("view")!.hasAttribute("aria-live"),
    false,
  );
  fireEvent.click(connection);
  await screen.findByText("pass");
  await screen.findByText("2.0 KiB");
  assert.equal(status.textContent, "Standalone");
  assert.equal(screen.queryByRole("alert"), null);
});

void test("Overview waits for in-flight reads on focus and on the 30 second timer", async (t) => {
  const pending = Promise.withResolvers<void>();
  const worker = stub(({ operation }) =>
    operation === "system.diagnose" ? pending.promise : undefined,
  );
  const timers = t.mock.method(window, "setInterval");
  const diagnoses = () =>
    worker.calls.filter(({ operation }) => operation === "system.diagnose")
      .length;
  const focus = () => window.dispatchEvent(new dom.window.Event("focus"));
  launch("overview", worker);
  await screen.findByRole("option", { name: "Sample" });
  await screen.findByText("2.0 KiB");
  const tick = () => {
    for (const {
      arguments: [callback, delay],
    } of timers.mock.calls)
      if (delay === 30_000 && typeof callback === "function") callback();
  };
  await act(async () => {
    tick();
    focus();
  });
  assert.equal(diagnoses(), 1);
  await act(async () => pending.resolve());
  await screen.findByText("pass");
  await act(async () => {
    tick();
  });
  assert.equal(diagnoses(), 2);
  await act(async () => {
    focus();
  });
  assert.equal(diagnoses(), 3);
});

void test("Manual refresh and unmount abort pending Overview and Scope list reads", async (t) => {
  const worker = stub(() => new Promise(() => {}));
  const invoke = t.mock.method(worker.api, "invoke");
  const signals = (method: string) =>
    invoke.mock.calls
      .filter(({ arguments: [operation] }) => operation === method)
      .map(({ arguments: [, , options] }) => options?.signal?.aborted);
  const { unmount } = launch("overview", worker);
  const methods = [
    "admin.scope.list",
    "system.diagnose",
    "system.work",
    "admin.database.status",
  ];
  await waitFor(() => assert.equal(worker.calls.length, methods.length));
  for (const method of methods) assert.deepEqual(signals(method), [false]);
  fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
  for (const method of methods)
    assert.deepEqual(signals(method), [true, false]);
  unmount();
  for (const method of methods) assert.deepEqual(signals(method), [true, true]);
});

void test("A render error leaves the sidebar usable and resets on retry, Scope or view change", async () => {
  const worker = stub(() => undefined);
  const invoke = worker.api.invoke.bind(worker.api);
  const fault = new Error("Rendering diagnostics failed");
  let broken = true;
  worker.api.invoke = (method, input, options) => {
    if (broken && method === "system.diagnose")
      return Promise.resolve({
        get checks() {
          throw fault;
        },
      });
    return invoke(method, input, options);
  };
  const caught: unknown[] = [];
  window.localStorage.clear();
  window.history.replaceState(null, "", "#/overview");
  render(<App dashboardApi={worker.api} />, {
    onCaughtError: (error) => caught.push(error),
  });
  const failure = () => screen.findByText("This view could not be displayed.");
  await failure();
  assert.deepEqual(caught, [fault]);
  broken = false;
  fireEvent.click(screen.getByRole("button", { name: "Retry" }));
  await screen.findByText("pass");
  broken = true;
  fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
  await failure();
  broken = false;
  fireEvent.change(screen.getByRole("combobox", { name: "Scope" }), {
    target: { value: scopeId },
  });
  await screen.findByText("pass");
  broken = true;
  fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
  await failure();
  fireEvent.click(screen.getByRole("button", { name: "Backups" }));
  await screen.findByText("No backups");
  assert.ok(!screen.queryByRole("alert"));
});

void test("Overview explains why the database is unavailable", async () => {
  const storage = { state: "unavailable", reason: "SCHEMA_MISMATCH" };
  const worker = stub(({ operation }) => {
    if (operation === "admin.database.status") return { storage };
    if (operation === "system.diagnose")
      return {
        storage,
        checks: [
          {
            id: "database",
            state: "error",
            reason: "DATABASE_USAGE_UNAVAILABLE",
          },
        ],
      };
    return undefined;
  });
  launch("overview", worker);
  await screen.findByText(
    "The database schema is incompatible (SCHEMA_MISMATCH)",
  );
  assert.equal(
    screen.queryByText(
      "Database usage is unavailable (DATABASE_USAGE_UNAVAILABLE)",
    ),
    null,
  );
});

void test("Overview shows what the diagnostics report about the database when its status cannot be read", async () => {
  const worker = stub(({ operation }) => {
    if (operation === "admin.database.status") return failure("INTERNAL", 500);
    if (operation === "system.diagnose")
      return {
        storage: { state: "available" },
        pathDisplay: "~/diagnosed.db",
        sizeBytes: 2048,
        checks: [],
      };
    return undefined;
  });
  launch("overview", worker);
  await screen.findByText("~/diagnosed.db");
  await screen.findByText("2.0 KiB");
});

void test("Overview filters work, opens its warnings and reads usage for the chosen Scope", async () => {
  const worker = stub(({ operation, input }) => {
    if (operation === "admin.worker.logs")
      return {
        nextCursor: input.cursor ? undefined : "logs-follow",
        items: [
          {
            createdAt: knownAt,
            level: "warning",
            code: input.subject
              ? "VECTOR_EVENT"
              : input.cursor
                ? "FOLLOWED"
                : "PLAN_EVENT",
            message: input.cursor ? "Plan failed again" : "secret API_KEY",
            work: { kind: "llm", scopeId, stage: "plan" },
          },
        ],
      };
    if (operation === "system.work" && input.scopeId)
      return {
        items: [
          {
            kind: "llm",
            scopeId,
            stage: "plan",
            pending: { count: 2, more: false },
            running: false,
            stateSince: "2026-11-13T00:00:00.000Z",
          },
          {
            kind: "vector",
            scopeId,
            subject: "memory",
            pending: { count: 3, more: false },
            running: true,
            stateSince: knownAt,
          },
          {
            kind: "llm",
            scopeId,
            stage: "contents",
            pending: { count: 1, more: false },
            running: false,
            blocked: { code: "PROVIDER_UNAVAILABLE", values: {} },
            stateSince: "2026-11-12T00:00:00.000Z",
          },
          {
            kind: "llm",
            scopeId,
            stage: "entity",
            pending: { count: 0, more: false },
            running: false,
            blocked: { code: "SCOPE_PERMISSION_REQUIRED", values: {} },
            stateSince: "2026-11-11T00:00:00.000Z",
          },
          {
            kind: "vector",
            scopeId,
            subject: "claim",
            pending: { count: 0, more: false },
            running: false,
            stateSince: "2026-11-10T00:00:00.000Z",
          },
        ],
      };
    if (operation === "admin.persona.inventory") return { personas: [] };
    if (operation === "admin.persona.usage.intervals")
      return { items: [], unavailablePersonaIds: [] };
    if (operation === "admin.usage.intervals")
      return {
        items: [
          {
            scopeId,
            interval: (input.bounds as unknown[]).length - 2,
            batch: false,
            stage: "contents",
            modelId: "gpt-6-luna",
            completed: true,
            calls: 3,
            durationMs: 120,
            inputTokens: 20,
            outputTokens: 10,
            cachedInputTokens: 4,
            reasoningOutputTokens: 6,
          },
        ],
      };
    return undefined;
  });
  launch("overview", worker);
  fireEvent.change(
    await screen.findByRole("combobox", { name: "Scope", exact: true }),
    { target: { value: scopeId } },
  );
  await screen.findByText("running");
  const summary = screen.getByRole("region", { name: "Work" });
  const works = () =>
    within(summary)
      .queryAllByText(/^(?:Vector|AI) · /u)
      .map((work) => work.textContent);
  // Work that is switched off or idle stays away until it is asked for.
  assert.deepEqual(works().sort(), [
    "AI · contents",
    "AI · plan",
    "Vector · memory",
  ]);
  const idle = within(summary).getByRole("button", { name: "All 5" });
  fireEvent.click(idle);
  assert.equal(idle.getAttribute("aria-pressed"), "true");
  // The most recently changed work comes first.
  assert.deepEqual(works(), [
    "Vector · memory",
    "AI · plan",
    "AI · contents",
    "AI · entity",
    "Vector · claim",
  ]);
  const workRow = (name: RegExp) => within(screen.getByRole("row", { name }));
  for (const [work, at] of [
    [/Vector · memory/u, knownAt],
    [/AI · plan/u, "2026-11-13T00:00:00.000Z"],
    [/AI · contents/u, "2026-11-12T00:00:00.000Z"],
    [/AI · entity/u, "2026-11-11T00:00:00.000Z"],
  ] as const) {
    workRow(work).getByText(new Date(at).toLocaleString());
  }
  workRow(/AI · entity/u).getByText("off");
  workRow(/AI · contents/u).getByText("blocked");
  within(summary).getByText(/PROVIDER_UNAVAILABLE/u);
  const kinds = within(within(summary).getByRole("group", { name: "Work" }));
  for (const name of ["Vector", "AI"])
    kinds.getByRole("button", { name, pressed: false });
  fireEvent.click(kinds.getByRole("button", { name: "AI" }));
  assert.deepEqual(works(), ["AI · plan", "AI · contents", "AI · entity"]);
  fireEvent.click(kinds.getByRole("button", { name: "Vector" }));
  assert.deepEqual(works(), ["Vector · memory", "Vector · claim"]);
  for (const name of ["Blocked 0", "Active 1", "All 2"])
    within(summary).getByRole("button", { name });
  assert.equal(
    kinds.getByRole("button", { name: "AI" }).getAttribute("aria-pressed"),
    "false",
  );
  // Choosing the chosen kind again lists every kind.
  fireEvent.click(kinds.getByRole("button", { name: "Vector" }));
  assert.equal(works().length, 5);
  // Problems leaves the blocked rows and drops the off ones.
  const problems = within(summary).getByRole("button", {
    name: "Blocked 1",
  });
  fireEvent.click(problems);
  assert.equal(problems.getAttribute("aria-pressed"), "true");
  assert.deepEqual(works(), ["AI · contents"]);
  fireEvent.click(idle);
  assert.equal(works().length, 5);
  // Without the idle work, what waits, runs or is stuck is left.
  fireEvent.click(within(summary).getByRole("button", { name: "Active 3" }));
  assert.deepEqual(works(), ["Vector · memory", "AI · plan", "AI · contents"]);
  fireEvent.click(idle);

  // A row's state opens the warnings of that row's Scope and work alone.
  fireEvent.click(workRow(/AI · plan/u).getByRole("button"));
  await screen.findByText("PLAN_EVENT");
  const panel = screen.getByRole("complementary", { name: "Warnings" });
  within(panel).getByText("AI · plan");
  within(panel).getByText(new Date(knownAt).toLocaleString());
  assert.ok(within(panel).getByText("[redacted]"));
  const reads = () =>
    worker.calls.filter(({ operation }) => operation === "admin.worker.logs");
  assert.deepEqual(reads().at(-1)?.input, {
    work: "llm",
    stage: "plan",
    limit: 100,
  });
  assert.equal(reads().at(-1)?.scopeId, scopeId);
  fireEvent.click(
    await screen.findByRole("button", { name: "Read newer warnings" }),
  );
  await screen.findByText("FOLLOWED");
  assert.deepEqual(reads().at(-1)?.input, {
    work: "llm",
    stage: "plan",
    limit: 100,
    cursor: "logs-follow",
  });
  const vector = workRow(/Vector · memory/u);
  fireEvent.click(vector.getByText("Vector · memory"));
  await within(panel).findByText("VECTOR_EVENT");
  assert.equal(reads().at(-1)?.input.subject, "memory");
  assert.equal(within(panel).queryByText("PLAN_EVENT"), null);
  within(panel).getByText("Vector · memory");
  assert.equal(within(panel).queryByText("FOLLOWED"), null);
  assert.equal(reads().at(-1)?.input.cursor, undefined);
  fireEvent.keyDown(document, { key: "Escape" });
  assert.equal(screen.queryByRole("complementary", { name: "Warnings" }), null);
  assert.equal(
    document.activeElement,
    vector.getByRole("button", { name: "Warnings" }),
  );
  fireEvent.click(document.activeElement!);
  fireEvent.click(screen.getByRole("button", { name: "Close details" }));
  fireEvent.click(screen.getByRole("button", { name: "Usage" }));
  await screen.findByRole("button", {
    name: "Usage",
    current: "page",
  });
  fireEvent.change(
    await screen.findByRole("combobox", { name: "Scope", exact: true }),
    { target: { value: scopeId } },
  );
  await screen.findByText("gpt-6-luna");
  assert.equal(
    worker.calls.findLast(
      ({ operation }) => operation === "admin.usage.intervals",
    )?.input.scopeId,
    scopeId,
  );
});

void test("A blocked Vector row names the command that retries it, and no other row does", async () => {
  const targetId = "a".repeat(64);
  const command = `memnive admin work retry --kind vector --target-id ${targetId}`;
  const row = {
    scopeId,
    pending: { count: 1, more: false },
    running: false,
    blocked: { code: "VECTOR_FAILED", values: {} },
    stateSince: knownAt,
  };
  const worker = stub(({ operation }) =>
    operation === "system.work"
      ? {
          items: [
            { ...row, kind: "vector", subject: "memory", targetId },
            { ...row, kind: "llm", stage: "contents" },
            {
              ...row,
              kind: "vector",
              subject: "topic",
              blocked: { code: "PROVIDER_UNAVAILABLE", values: {} },
            },
            // Work the Scope does not allow is off: there is nothing to retry.
            {
              ...row,
              kind: "vector",
              subject: "claim",
              blocked: { code: "SCOPE_PERMISSION_REQUIRED", values: {} },
            },
          ],
        }
      : undefined,
  );
  launch("overview", worker);
  const summary = await screen.findByRole("region", { name: "Work" });
  const shown = await within(summary).findByText(command);
  assert.equal(shown.tagName, "CODE");
  const group = within(shown.closest("tbody")!);
  group.getByText("Vector · memory");
  group.getByText("VECTOR_FAILED");
  group.getByText(/^To retry across all Scopes, run/u);
  fireEvent.click(within(summary).getByRole("button", { name: "All 4" }));
  for (const work of ["AI · contents", "Vector · topic", "Vector · claim"])
    within(summary).getByText(work);
  assert.equal(within(summary).getAllByText(command).length, 1);
  // The command is only shown: the Dashboard itself may not retry the work.
  assert.ok(
    worker.calls.every(({ operation }) => operation !== "admin.work.retry"),
  );
});

void test("The selector starts on All scopes and distinguishes Scopes with the same name", async () => {
  launch(
    "scope",
    stub(({ operation }) =>
      operation === "admin.scope.list"
        ? {
            items: [
              firstScope,
              { ...firstScope, scopeId: otherScope, paths: [] },
            ],
          }
        : undefined,
    ),
  );
  const selector = screen.getByRole<HTMLSelectElement>("combobox", {
    name: "Scope",
  });
  // All scopes stays available before and after a selection.
  await waitFor(() => assert.equal(selector.value, ""));
  assert.deepEqual(
    [...selector.options].map((option) => option.value),
    ["", scopeId, otherScope],
  );
  assert.deepEqual(
    [...selector.options].slice(1).map((option) => option.label),
    [`Sample (${scopeId})`, `Sample (${otherScope})`],
  );
  fireEvent.change(selector, { target: { value: scopeId } });
  assert.equal(selector.value, scopeId);
  assert.deepEqual(
    [...selector.options].map((option) => option.value),
    ["", scopeId, otherScope],
  );
});

void test("Changing the selected Scope drops the Scope from the URL", async () => {
  launch(
    `scope?scope=${otherScope}`,
    stub(() => undefined),
  );
  const selector = screen.getByRole<HTMLSelectElement>("combobox", {
    name: "Scope",
  });
  await within(selector).findByRole("option", { name: "Sample" });
  assert.equal(selector.value, otherScope);
  fireEvent.change(selector, { target: { value: scopeId } });
  await waitFor(() => assert.equal(selector.value, scopeId));
  assert.equal(window.location.hash, "#/scope");
});

void test("Backups explains why the backup list could not load", async () => {
  const worker = stub(({ operation }) =>
    operation === "admin.backup.list"
      ? failure("STORAGE_UNAVAILABLE", 500)
      : undefined,
  );
  launch("backups", worker);
  assert.equal(
    (await screen.findByRole("alert")).textContent,
    "The database is unavailable. Check Worker diagnostics and try again.",
  );
});

void test("A failed restore preview reports the error without refreshing", async () => {
  const worker = stub(({ operation }) => {
    if (operation === "admin.backup.list") return { items: [backup] };
    if (operation === "admin.backup.restore") return failure("INTERNAL", 500);
    return undefined;
  });
  launch("backups", worker);
  fireEvent.click(
    await screen.findByRole("button", { name: "Restore backup" }),
  );
  await screen.findByRole("alert");
  assert.equal(
    worker.calls.filter(({ operation }) => operation === "admin.backup.list")
      .length,
    1,
  );
});

void test("Unreadable backups show their ID and can be deleted but not restored", async () => {
  const worker = stub(({ operation }) =>
    operation === "admin.backup.list"
      ? { items: [{ backupId, status: "corrupt" }] }
      : undefined,
  );
  launch("backups", worker);
  await screen.findByText(`Unreadable (${backupId})`);
  assert.equal(screen.getAllByRole("cell", { name: "—" }).length, 3);
  assert.equal(screen.queryByRole("button", { name: "Restore backup" }), null);
  fireEvent.click(screen.getByRole("button", { name: "Delete backup" }));
  within(
    await screen.findByRole("dialog", { name: "Delete backup?" }),
  ).getByText(
    `Deletes the backup Unreadable (${backupId}). It cannot be restored.`,
  );
});

void test("A backup is deleted only after a yes, and the list is read again", async () => {
  let removed = false;
  const worker = stub(({ operation, input }) => {
    if (operation === "admin.backup.list")
      return { items: removed ? [] : [backup] };
    if (operation === "admin.backup.delete") {
      assert.ok(
        adminOperationSchemas["admin.backup.delete"].input.safeParse(input)
          .success,
      );
      removed = true;
      return { id: backupId, status: "removed" };
    }
    return undefined;
  });
  const deletions = () =>
    worker.calls.filter(({ operation }) => operation === "admin.backup.delete");
  launch("backups", worker);
  await screen.findByText("42 B");
  fireEvent.click(screen.getByRole("button", { name: "Delete backup" }));
  const asked = within(
    await screen.findByRole("dialog", { name: "Delete backup?" }),
  );
  fireEvent.click(asked.getByRole("button", { name: "Close dialog" }));
  assert.equal(screen.queryByRole("dialog"), null);
  assert.equal(deletions().length, 0);
  fireEvent.click(screen.getByRole("button", { name: "Delete backup" }));
  fireEvent.click(
    within(
      await screen.findByRole("dialog", { name: "Delete backup?" }),
    ).getByRole("button", { name: "Confirm delete" }),
  );
  await screen.findByText("Backup deleted.");
  await screen.findByText("No backups");
  assert.equal(screen.queryByRole("dialog"), null);
  assert.deepEqual(
    deletions().map(({ input }) => input),
    [{ backupId }],
  );
});

void test("Exporting the Log column downloads its verified stage under the full Log ID", async (t) => {
  const path = `/api/dashboard/stage/${logId}`;
  const sha256 = "a".repeat(64);
  const worker = stub(
    ({ operation }) =>
      operation === "admin.scope.list"
        ? { items: pairedScopes }
        : operation === "admin.data.export"
          ? {
              result: {
                status: "exported",
                scopeId: logId,
                recordCount: 0,
                bytes: 0,
              },
              transfer: {
                schemaVersion: 1,
                kind: "download",
                stageId: logId,
                sizeBytes: 0,
                sha256,
              },
            }
          : undefined,
    (url, method) =>
      url === path && method === "HEAD"
        ? new Response(null, {
            headers: { "content-length": "0", etag: `"${sha256}"` },
          })
        : undefined,
  );
  let download: { href: string | null; filename: string } | undefined;
  t.mock.method(
    dom.window.HTMLAnchorElement.prototype,
    "click",
    function (this: HTMLAnchorElement) {
      download = { href: this.getAttribute("href"), filename: this.download };
    },
  );
  launch(`scope?scope=${scopeId}`, worker);
  fireEvent.click(
    (await screen.findAllByRole("button", { name: "Download export" }))[1]!,
  );
  await waitFor(() =>
    assert.deepEqual(download, {
      href: `${path}?sha256=${sha256}`,
      filename: `memnive-${logId}.jsonl`,
    }),
  );
  const call = worker.calls.find(
    (call) => call.operation === "admin.data.export",
  );
  assert.equal(call?.scopeId, logId);
  assert.deepEqual(call?.input, { scopeId: logId });
});

void test("Backups show their size and restore from a confirmation dialog", async () => {
  const worker = stub(({ operation, input }) => {
    if (operation === "admin.backup.list") return { items: [backup] };
    if (operation === "admin.backup.create") return backup;
    if (operation === "admin.backup.restore") {
      assert.ok(
        adminOperationSchemas["admin.backup.restore"].input.safeParse(input)
          .success,
      );
      return input.dryRun
        ? {
            status: "planned",
            backup,
            scopePermissionReplacement: null,
            notices: [{ code: "FORGOTTEN_MEMORIES_RETURN", values: {} }],
          }
        : { status: "restored", backup };
    }
    return undefined;
  });
  launch("backups", worker);
  await screen.findByText("42 B");
  screen.getByText("Database only");
  fireEvent.click(screen.getByRole("button", { name: "Create manual backup" }));
  await screen.findByText("Manual backup created.");
  assert.deepEqual(
    worker.calls.find(({ operation }) => operation === "admin.backup.create")
      ?.input,
    { kind: "manual" },
  );
  assert.ok(!screen.queryByText(/Restore replaces the database/u));
  fireEvent.click(screen.getByRole("button", { name: "Restore backup" }));
  const dialog = within(
    await screen.findByRole("dialog", { name: "Restore backup?" }),
  );
  const restore = dialog.getByRole("button", { name: "Confirm restore" });
  dialog.getByText(
    "Restore replaces the database. Memories forgotten since the backup will return.",
  );
  assert.equal(
    worker.calls.filter(({ operation }) => operation === "admin.backup.restore")
      .length,
    1,
  );
  fireEvent.click(restore);
  await screen.findByText("Backup restored.");
  const calls = worker.calls.filter(
    ({ operation }) => operation === "admin.backup.restore",
  );
  assert.deepEqual(calls[0]?.input, { backupId, dryRun: true });
  assert.deepEqual(calls[1]?.input, { backupId, confirmedBackupId: backupId });
  assert.ok(
    calls.every(
      (call) => call.expectedConfigRevision === 2 && call.scopeId === undefined,
    ),
  );
});

void test("Database backups with permissions warn about replacement before confirmation", async () => {
  const saved = {
    ...backup,
    includesScopePermissions: true,
    kind: "pre-restore",
  };
  const worker = stub(({ operation }) => {
    if (operation === "admin.backup.list") return { items: [saved] };
    if (operation === "admin.backup.restore")
      return {
        status: "planned",
        backup: saved,
        scopePermissionReplacement: { added: 1, changed: 2, removed: 3 },
        notices: [{ code: "FORGOTTEN_MEMORIES_RETURN", values: {} }],
      };
    return undefined;
  });
  launch("backups", worker);
  await screen.findByText("Database + Scope permissions");
  fireEvent.click(screen.getByRole("button", { name: "Restore backup" }));
  const dialog = within(
    await screen.findByRole("dialog", { name: "Restore backup?" }),
  );
  dialog.getByText(/overwrites all current Scope permissions/u);
  dialog.getByText("Scope permissions: 1 added, 2 changed, 3 removed.");
});

for (const scenario of ["selected", "no", "pending"]) {
  const selected = scenario === "selected";
  const title =
    scenario === "pending"
      ? "Local bundle restore warns against repeating an uncertain restore"
      : `Local bundle restore reviews permissions and manifest with ${scenario} providers`;
  void test(title, async () => {
    const bundle = {
      ...backup,
      format: "local-bundle",
      personaCount: 2,
      includesScopePermissions: true,
    };
    const manifestDigest = "a".repeat(64);
    const worker = stub(({ operation, input }) => {
      if (operation === "admin.backup.list") return { items: [bundle] };
      if (operation === "admin.backup.restore") {
        assert.ok(
          adminOperationSchemas[operation].input.safeParse(input).success,
        );
        if (!input.dryRun && scenario === "pending") {
          return failure(
            "STORAGE_UNAVAILABLE",
            500,
            undefined,
            "RESTORE_PENDING",
          );
        }
        return input.dryRun
          ? {
              status: "planned",
              backup: bundle,
              configRevision: 2,
              manifestDigest,
              currentPersonas: ["later"],
              currentPersonaId: "later",
              restoredPersonas: ["mira", "yuki"],
              restoredPersonaId: "mira",
              restoredLearning: ["mira"],
              restoredEmbedding: ["yuki"],
              restoredWorkBoundary: [],
              restoredScopeGeneration: ["docs", "work"],
              restoredScopeEmbedding: ["log"],
              generationModel: selected ? "gpt-6-luna" : null,
              vectorProvider: selected
                ? {
                    providerId: "local",
                    endpoint: "http://localhost:8080/v1",
                    model: "embed",
                  }
                : null,
              notices: [{ code: "FORGOTTEN_MEMORIES_RETURN", values: {} }],
            }
          : {
              status: "restored",
              backup: bundle,
              notices: [
                {
                  code: "DAMAGED_DATABASE_PRESERVED",
                  values: { path: "/archive" },
                },
                {
                  code: "INCOMPLETE_PERSONAS_PRESERVED",
                  values: { path: "/incomplete/123" },
                },
                { code: "BUNDLE_CLEANUP_PENDING", values: {} },
              ],
            };
      }
      return undefined;
    });
    launch("backups", worker);
    await screen.findByText("Local bundle · 2 personas");
    fireEvent.click(screen.getByRole("button", { name: "Restore backup" }));
    const dialog = within(
      await screen.findByRole("dialog", { name: "Restore backup?" }),
    );
    dialog.getByText(/Current personas: later/u);
    dialog.getByText(/Restored personas: mira, yuki/u);
    dialog.getByText(
      /all local personas, queued conversations and Scope permissions/u,
    );
    const generation = selected
      ? "the currently selected generation model gpt-6-luna."
      : "the generation model you select later. No generation model is selected yet.";
    const vector = selected
      ? "the currently selected Vector provider local at http://localhost:8080/v1 (model embed)."
      : "the Vector provider you select later. No Vector provider is selected yet.";
    dialog.getByText(
      `Learning will be enabled for mira. Learning will send conversations and thoughts to ${generation}`,
    );
    dialog.getByText(
      `Embedding will be enabled for yuki. Embedding will send background texts and every message (including inspection queries) to ${vector}`,
    );
    dialog.getByText(
      `Restoring Scope permissions for docs, work enables generation. Memories and related knowledge will be sent to ${generation}`,
    );
    dialog.getByText(
      `Restoring Scope permissions for log enables embedding. Memories, related knowledge and search queries will be sent to ${vector}`,
    );
    dialog.getByText(/Memories forgotten/u);
    fireEvent.click(dialog.getByRole("button", { name: "Confirm restore" }));
    if (scenario === "pending") {
      await screen.findByText(
        /Restart the Worker and check whether the restore completed.*Do not repeat the restore unless it was rolled back/u,
      );
      return;
    }
    await screen.findByText(/preserved at \/archive/u);
    screen.getByText(
      /incomplete persona archive was preserved at \/incomplete\/123/u,
    );
    screen.getByText(/Cleanup is pending.*Do not repeat the restore/u);
    const apply = worker.calls.filter(
      ({ operation }) => operation === "admin.backup.restore",
    )[1];
    assert.equal(apply?.expectedConfigRevision, 2);
    assert.deepEqual(apply?.input, {
      backupId,
      confirmedBackupId: backupId,
      expectedConfigRevision: 2,
      confirmedManifestDigest: manifestDigest,
    });
  });
}

const logId = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
const pairedScopes = [
  { ...firstScope, logScopeId: logId },
  {
    ...firstScope,
    scopeId: logId,
    name: "Sample-log-7k2f9q",
    logOf: scopeId,
    allowCapture: true,
    allowGeneration: true,
    allowEmbedding: false,
  },
  globalScope,
];

void test("All scopes shows read-only permissions and opens the selected pair", async () => {
  const worker = stub(({ operation }) =>
    operation === "admin.scope.list" ? { items: pairedScopes } : undefined,
  );
  launch("scope", worker);
  const row = await screen.findByRole("row", { name: /Sample/u });
  assert.deepEqual(
    within(row)
      .getAllByText(/^(On|Off)$/u)
      .map((cell) => cell.textContent),
    ["On", "Off", "On", "Off", "On"],
  );
  assert.ok(!screen.queryByRole("switch"));
  fireEvent.click(row);
  assert.equal(window.localStorage.getItem("memnive-scope"), scopeId);
  screen.getByRole("switch", { name: "Allow AI for Sample (/sample) · Log" });
});

const here = (path: string) => ({ path });
const laptop = (path: string) => ({
  path,
  environment: { name: "Laptop", os: "Linux" },
});
/** Opens the list with these paths on the pair, and finds the pair's row. */
async function launchPaths(main: object[], log: object[]) {
  launch(
    "scope",
    stub(({ operation }) =>
      operation === "admin.scope.list"
        ? {
            items: [
              { ...pairedScopes[0], paths: main },
              { ...pairedScopes[1], paths: log },
              globalScope,
            ],
          }
        : undefined,
    ),
  );
  return screen.findByRole("row", { name: /Sample/u });
}

void test("The list shows one path of a pair, from this device if it has one", async () => {
  for (const [main, log, device] of [
    [[here("/shown")], [here("/other")], false],
    [[laptop("/other")], [here("/shown")], false],
    [[laptop("/shown")], [laptop("/other")], true],
    [[], [laptop("/shown")], true],
  ] as const) {
    const row = within(await launchPaths([...main], [...log]));
    row.getByText("/shown");
    assert.ok(!row.queryByText("/other"));
    assert.equal(!!row.queryByText(/Laptop/u), device);
    cleanup();
  }
});

void test("A Scope opens with its paths on every device", async () => {
  fireEvent.click(
    await launchPaths([laptop("/laptop"), here("/main")], [here("/log")]),
  );
  const other = within(screen.getByRole("region", { name: "Laptop" }));
  other.getByText("/laptop");
  for (const path of ["/main", "/log"]) {
    screen.getByText(path);
    assert.ok(!other.queryByText(path));
  }
  screen.getByRole("switch", { name: "Allow AI for Sample (/main) · Log" });
});

void test("A path on another device does not name the Scope to change or delete", async () => {
  fireEvent.click(await launchPaths([], [laptop("/laptop")]));
  screen.getByRole("switch", { name: "Allow AI for Sample · Log" });
  fireEvent.click(screen.getByText("Delete", { selector: "summary" }));
  const [purge] = screen.getAllByRole<HTMLButtonElement>("button", {
    name: "Delete selected Scope data",
  });
  await waitFor(() => assert.equal(purge!.disabled, false));
  fireEvent.click(purge!);
  within(
    await screen.findByRole("dialog", { name: "Delete selected Scope data?" }),
  ).getByText(/from Sample\./u);
});

void test("Capture is switched on the log and only there", async () => {
  let capture = true;
  const worker = stub(({ operation, input }) => {
    if (operation === "admin.scope.list")
      return {
        items: pairedScopes.map((scope) =>
          scope.scopeId === logId ? { ...scope, allowCapture: capture } : scope,
        ),
      };
    if (operation === "admin.scope.update") {
      capture = input.allowCapture === true;
      return { ...pairedScopes[1], allowCapture: capture };
    }
    return undefined;
  });
  launch("scope", worker);
  const choice = await screen.findByRole<HTMLSelectElement>("combobox", {
    name: "Scope",
  });
  await within(choice).findByRole("option", { name: "Sample" });
  fireEvent.change(choice, { target: { value: scopeId } });
  const captures = () =>
    screen.queryAllByRole<HTMLInputElement>("switch", { name: /Capture/u });
  await waitFor(() => assert.equal(captures()[0]?.disabled, false));
  assert.equal(captures().length, 1);
  assert.equal(captures()[0]!.checked, true);
  fireEvent.click(captures()[0]!);
  await waitFor(() => assert.equal(captures()[0]?.checked, false));
  assert.deepEqual(
    worker.calls
      .filter(({ operation }) => operation === "admin.scope.update")
      .map(({ input, expectedConfigRevision }) => ({
        input,
        expectedConfigRevision,
      })),
    [
      {
        input: { scopeId: logId, allowCapture: false },
        expectedConfigRevision: 2,
      },
    ],
  );
  // A Scope without a log saves no conversations.
  fireEvent.change(choice, { target: { value: otherScope } });
  await screen.findByRole("switch", { name: /Allow AI for global/u });
  assert.equal(captures().length, 0);
});

void test("Selecting a pair keeps its main name and sends the selected member ID", async () => {
  const worker = stub(({ operation }) =>
    operation === "admin.scope.list" ? { items: pairedScopes } : undefined,
  );
  launch(`records?scope=${logId}`, worker);
  const picker = screen.getByRole<HTMLSelectElement>("combobox", {
    name: "Scope",
  });
  await within(picker).findByRole("option", { name: "Sample" });
  assert.deepEqual(
    Array.from(picker.options, (option) => option.value),
    ["", scopeId, otherScope],
  );
  assert.equal(picker.value, scopeId);
  screen.getByRole("button", { name: "Log", pressed: true });
  fireEvent.change(picker, { target: { value: otherScope } });
  await waitFor(() =>
    assert.ok(!screen.queryByRole("group", { name: "Scope contents" })),
  );
  fireEvent.change(picker, { target: { value: scopeId } });
  screen.getByRole("button", { name: "Knowledge", pressed: true });
  fireEvent.click(screen.getByRole("button", { name: "Log", pressed: false }));
  screen.getByRole("button", { name: "Log", pressed: true });
  assert.equal(picker.value, scopeId);
  assert.equal(window.localStorage.getItem("memnive-scope"), logId);
  // Returning to this Scope restores its cached results. Search it again.
  fireEvent.click(screen.getByRole("button", { name: "Find records" }));
  await waitFor(() =>
    assert.equal(
      worker.calls.filter((call) => call.operation === "memory.find").at(-1)
        ?.scopeId,
      logId,
    ),
  );
});

void test("A deletion conflict requires a new preview and confirmation", async () => {
  let previews = 0;
  const worker = stub(({ operation }) => {
    if (operation === "admin.scope.list") return { items: pairedScopes };
    if (operation === "admin.scope.delete.preview")
      return {
        scopeId,
        configRevision: ++previews,
        name: "Sample",
        logScope: { scopeId: logId, name: "Sample-log-7k2f9q" },
        references: { directoryPaths: [], pendingSessionIds: [] },
      };
    if (operation === "admin.scope.delete") return failure("CONFLICT", 409);
    return undefined;
  });
  launch("scope", worker);
  fireEvent.click(await screen.findByRole("row", { name: /Sample/u }));
  fireEvent.click(screen.getByText("Delete", { selector: "summary" }));
  const preview = screen.getByRole("button", {
    name: "Preview scope deletion",
  });
  fireEvent.click(preview);
  const label = "Type Sample to confirm deletion";
  fireEvent.change(await screen.findByLabelText(label), {
    target: { value: "Sample" },
  });
  fireEvent.click(
    screen.getByRole("button", { name: "Delete scope and memories" }),
  );
  await screen.findByText(
    "Scope settings changed. Preview scope deletion again.",
  );
  assert.ok(!screen.queryByRole("dialog", { name: "Delete scope" }));
  fireEvent.click(preview);
  assert.equal(
    (await screen.findByLabelText<HTMLInputElement>(label)).value,
    "",
  );
  assert.equal(previews, 2);
});

void test("Deleting a Scope with a newline in its name asks for its ID and sends its exact name", async () => {
  const name = "Sam\nple";
  const worker = stub(({ operation }) => {
    if (operation === "admin.scope.list")
      return { items: [{ ...firstScope, name }, globalScope] };
    if (operation === "admin.scope.delete.preview")
      return {
        scopeId,
        configRevision: 2,
        name,
        references: { directoryPaths: [], pendingSessionIds: [] },
      };
    if (operation === "admin.scope.delete") return { status: "completed" };
    return undefined;
  });
  launch(`scope?scope=${scopeId}`, worker);
  fireEvent.click(await screen.findByText("Delete", { selector: "summary" }));
  fireEvent.click(
    screen.getByRole("button", { name: "Preview scope deletion" }),
  );
  const typed = await screen.findByLabelText(
    `Type the Scope ID ${scopeId} to confirm deletion`,
  );
  const remove = screen.getByRole<HTMLButtonElement>("button", {
    name: "Delete scope and memories",
  });
  fireEvent.change(typed, { target: { value: name } });
  assert.ok(remove.disabled);
  fireEvent.change(typed, { target: { value: scopeId } });
  assert.equal(remove.disabled, false);
  fireEvent.click(remove);
  await screen.findByText("Scope and its memories deleted.");
  const deletion = worker.calls.find(
    ({ operation }) => operation === "admin.scope.delete",
  );
  assert.equal(deletion?.input.confirmedName, name);
});

void test("An unusable Scope deletion preview is an error and cannot be confirmed", async () => {
  const valid = {
    scopeId,
    configRevision: 2,
    name: "Sample",
    references: { directoryPaths: [], pendingSessionIds: [] },
  };
  const { references: _, ...incomplete } = valid;
  const replies: unknown[] = [
    incomplete,
    { ...valid, scopeId: logId },
    failure("DB_BUSY", 503),
    valid,
  ];
  const worker = stub(({ operation }) => {
    if (operation === "admin.scope.list") return { items: pairedScopes };
    if (operation === "admin.scope.delete.preview") return replies.shift();
    return undefined;
  });
  launch("scope", worker);
  fireEvent.click(await screen.findByRole("row", { name: /Sample/u }));
  fireEvent.click(screen.getByText("Delete", { selector: "summary" }));
  const preview = screen.getByRole<HTMLButtonElement>("button", {
    name: "Preview scope deletion",
  });
  const invalid = /scope deletion preview is invalid/u;
  for (const message of [invalid, invalid, /read queue is full/u]) {
    fireEvent.click(preview);
    // The error of the attempt before is gone as soon as another starts.
    assert.ok(!screen.queryByRole("alert"));
    assert.match((await screen.findByRole("alert")).textContent, message);
    assert.ok(!screen.queryByRole("dialog"));
    assert.ok(!screen.queryByText(/preview ready/u));
    await waitFor(() => assert.equal(preview.disabled, false));
  }
  fireEvent.click(preview);
  await screen.findByRole("dialog", { name: "Delete scope" });
  assert.ok(!screen.queryByRole("alert"));
  assert.ok(
    !worker.calls.some(({ operation }) => operation === "admin.scope.delete"),
  );
});

for (const outcome of ["result", "error"]) {
  void test(`Closing Delete discards a pending preview's ${outcome}`, async () => {
    const valid = {
      scopeId,
      configRevision: 2,
      name: "Sample",
      references: { directoryPaths: [], pendingSessionIds: [] },
    };
    const finish: Array<(reply: unknown) => void> = [];
    const worker = stub(({ operation }) => {
      if (operation === "admin.scope.list") return { items: pairedScopes };
      if (operation === "admin.scope.delete.preview")
        return new Promise((resolve) => finish.push(resolve));
      return undefined;
    });
    launch("scope", worker);
    fireEvent.click(await screen.findByRole("row", { name: /Sample/u }));
    const fold = screen.getByText("Delete", { selector: "summary" });
    const folded = fold.parentElement as HTMLDetailsElement;
    const preview = screen.getByRole<HTMLButtonElement>("button", {
      name: "Preview scope deletion",
    });
    const toggle = async () => {
      const toggled = new Promise((resolve) =>
        folded.addEventListener("toggle", resolve, { once: true }),
      );
      await act(async () => {
        fireEvent.click(fold);
        await toggled;
      });
    };
    await toggle();
    fireEvent.click(preview);
    await waitFor(() => assert.equal(finish.length, 1));
    assert.equal(preview.disabled, true);
    await toggle();
    assert.equal(folded.open, false);
    // Giving it up frees the page without waiting for the reply.
    await waitFor(() => assert.equal(preview.disabled, false));
    await act(async () =>
      finish[0]!(outcome === "result" ? valid : failure("DB_BUSY", 503)),
    );
    await toggle();
    assert.ok(!screen.queryByRole("dialog"));
    assert.ok(!screen.queryByRole("alert"));

    fireEvent.click(preview);
    await waitFor(() => assert.equal(finish.length, 2));
    finish[1]!(valid);
    await screen.findByRole("dialog", { name: "Delete scope" });
  });
}

void test("A timed-out purge refreshes Scope permissions and the next write clears the error", async () => {
  const message =
    "Request timed out. Refresh and verify the result before retrying.";
  let writes = 0;
  const worker = stub(({ operation, input }) => {
    if (operation === "admin.scope.list")
      return {
        items: [{ ...firstScope, allowGeneration: writes === 0 }, globalScope],
      };
    if (operation === "admin.data.purge") {
      if (input.dryRun) return { status: "planned", scopeId };
      writes += 1;
      if (writes === 1)
        return Response.json(
          { schemaVersion: 1, error: { code: 504, message } },
          { status: 504 },
        );
      return { status: "purged", scopeId };
    }
    return undefined;
  });
  launch(`scope?scope=${scopeId}`, worker);
  const permission = await screen.findByRole<HTMLInputElement>("switch", {
    name: "Allow AI for Sample (/sample)",
  });
  assert.ok(permission.checked);
  fireEvent.click(screen.getByText("Delete", { selector: "summary" }));
  const purge = async () => {
    const button = screen.getByRole<HTMLButtonElement>("button", {
      name: "Delete selected Scope data",
    });
    await waitFor(() => assert.ok(!button.disabled));
    fireEvent.click(button);
    const dialog = within(screen.getByRole("dialog"));
    fireEvent.click(dialog.getByRole("radio", { name: "All records" }));
    fireEvent.change(
      await dialog.findByLabelText("Type Sample to confirm deletion"),
      { target: { value: "Sample" } },
    );
    fireEvent.click(dialog.getByRole("button", { name: "Delete" }));
  };
  await purge();
  await screen.findByText(message);
  await waitFor(() => assert.ok(!permission.checked));
  assert.equal(writes, 1);
  assert.equal(
    worker.calls.filter(({ operation }) => operation === "admin.scope.list")
      .length,
    2,
  );
  await purge();
  await screen.findByText("Data in Sample (/sample) deleted.");
  assert.ok(!screen.queryByRole("alert"));
  assert.equal(writes, 2);
});

void test("Scope deletion and purge use distinct scopes and confirmations", async () => {
  let removed = false;
  const worker = stub(({ operation, input }) => {
    // The list cannot be read again, yet the deleted Scope leaves it.
    if (operation === "admin.scope.list" && removed)
      return failure("STORAGE_UNAVAILABLE", 500);
    if (operation === "admin.scope.list") return { items: pairedScopes };
    if (operation === "admin.scope.delete.preview")
      return {
        scopeId,
        configRevision: 7,
        name: "Sample",
        logScope: { scopeId: logId, name: "Sample-log-7k2f9q" },
        references: {
          directoryPaths: ["/sample"],
          pendingSessionIds: ["pending-1"],
        },
      };
    if (operation === "admin.scope.delete") {
      removed = true;
      return { status: "completed" };
    }
    if (operation === "admin.data.purge")
      return {
        status: input.dryRun ? "planned" : "purged",
        scopeId: input.scopeId,
      };
    return undefined;
  });
  launch("scope", worker);
  const choice = await screen.findByRole<HTMLSelectElement>("combobox", {
    name: "Scope",
  });
  await within(choice).findByRole("option", { name: "Sample" });
  fireEvent.change(choice, { target: { value: scopeId } });
  fireEvent.click(screen.getByRole("button", { name: "Log" }));
  // Deleting stays folded until it is asked for.
  const fold = screen.getByText("Delete", { selector: "summary" });
  const folded = fold.parentElement as HTMLDetailsElement;
  assert.equal(folded.open, false);
  fireEvent.click(fold);
  assert.equal(folded.open, true);
  // From the Log selection, purge the Knowledge column.
  const [purge] = screen.getAllByRole<HTMLButtonElement>("button", {
    name: "Delete selected Scope data",
  });
  await waitFor(() => assert.equal(purge!.disabled, false));
  fireEvent.click(purge!);
  const dialog = within(
    await screen.findByRole("dialog", { name: "Delete selected Scope data?" }),
  );
  dialog.getByText(/Sample \(\/sample\)/u);
  dialog.getByText("Conversations saved in persona memory are kept.");
  // Nothing is deleted until one of the two is chosen.
  const confirm = dialog.getByRole<HTMLButtonElement>("button", {
    name: "Delete",
  });
  assert.equal(confirm.disabled, true);
  fireEvent.click(dialog.getByRole("radio", { name: "All records" }));
  const deletions = () =>
    worker.calls
      .filter(({ operation }) =>
        ["admin.data.purge", "admin.knowledge.delete"].includes(operation),
      )
      .map(({ operation, scopeId: scope, input, expectedConfigRevision }) => ({
        operation,
        scope,
        input,
        expectedConfigRevision,
      }));
  // The preview runs first. The Worker does not count a main Scope's records.
  const typed = await dialog.findByLabelText("Type Sample to confirm deletion");
  dialog.getByText("Not counted");
  const planned = {
    operation: "admin.data.purge",
    scope: scopeId,
    input: { scopeId, confirmedScopeId: scopeId, dryRun: true },
    expectedConfigRevision: 2,
  };
  assert.deepEqual(deletions(), [planned]);
  fireEvent.change(typed, { target: { value: "sample" } });
  assert.equal(confirm.disabled, true);
  fireEvent.change(typed, { target: { value: "Sample" } });
  fireEvent.click(confirm);
  await screen.findByText("Data in Sample (/sample) deleted.");
  assert.deepEqual(deletions(), [
    planned,
    {
      operation: "admin.data.purge",
      scope: scopeId,
      input: { scopeId, confirmedScopeId: scopeId, confirmedName: "Sample" },
      expectedConfigRevision: 2,
    },
  ]);
  fireEvent.click(
    screen.getByRole("button", { name: "Preview scope deletion" }),
  );
  assert.equal(
    worker.calls.filter((call) => call.operation === "admin.scope.delete")
      .length,
    0,
  );
  const confirmation = await screen.findByLabelText(
    "Type Sample to confirm deletion",
  );
  screen.getByText(/also deletes its log/u);
  screen.getByRole("dialog", { name: "Delete scope" });
  screen.getByText("Conversations saved in persona memory are kept.");
  fireEvent.change(confirmation, { target: { value: "Wrong" } });
  const remove = screen.getByRole<HTMLButtonElement>("button", {
    name: "Delete scope and memories",
  });
  assert.equal(remove.disabled, true);
  fireEvent.change(confirmation, { target: { value: "Sample" } });
  fireEvent.click(remove);
  await screen.findByText("Scope and its memories deleted.");
  assert.equal(window.location.hash, "#/scope");
  await waitFor(() =>
    assert.equal(window.localStorage.getItem("memnive-scope"), null),
  );
  assert.equal(choice.value, "");
  assert.ok(!within(choice).queryByRole("option", { name: "Sample" }));
  const deletion = worker.calls.find(
    ({ operation }) => operation === "admin.scope.delete",
  );
  assert.deepEqual(deletion?.input, {
    scopeId,
    confirmedName: "Sample",
    expectedConfigRevision: 7,
    expectedLogScopeId: logId,
  });
  assert.equal(deletion?.expectedConfigRevision, 7);
  assert.equal(deletion?.scopeId, undefined);
  screen.getByRole("button", { name: "global" });
});

void test("Deleting every record of a log shows their number and warns before the page closes", async () => {
  const purged = Promise.withResolvers<unknown>();
  let previews = 0;
  const worker = stub(({ operation, input }) => {
    if (operation === "admin.scope.list") return { items: pairedScopes };
    if (operation !== "admin.data.purge") return undefined;
    if (!input.dryRun) return purged.promise;
    return ++previews === 1
      ? failure("DB_BUSY", 503)
      : { scopeId: input.scopeId, status: "planned", recordCount: 150 };
  });
  /** Whether closing the page now asks first. */
  const warns = () => {
    const event = new dom.window.Event("beforeunload", { cancelable: true });
    window.dispatchEvent(event);
    return event.defaultPrevented;
  };
  launch(`scope?scope=${scopeId}`, worker);
  fireEvent.click(await screen.findByText("Delete", { selector: "summary" }));
  const open = screen.getAllByRole<HTMLButtonElement>("button", {
    name: "Delete selected Scope data",
  })[1]!;
  await waitFor(() => assert.ok(!open.disabled));
  fireEvent.click(open);
  const dialog = within(screen.getByRole("dialog"));
  const confirm = dialog.getByRole<HTMLButtonElement>("button", {
    name: "Delete",
  });
  fireEvent.click(dialog.getByRole("radio", { name: "All records" }));
  await dialog.findByRole("alert");
  assert.ok(confirm.disabled);
  fireEvent.click(dialog.getByRole("button", { name: "Retry" }));
  await dialog.findByText("150");
  const calls = () =>
    worker.calls.filter(({ operation }) => operation === "admin.data.purge");
  assert.deepEqual(calls()[1]?.input, {
    scopeId: logId,
    confirmedScopeId: logId,
    dryRun: true,
  });
  // The other column's name does not confirm this one.
  const typed = dialog.getByLabelText(
    "Type Sample-log-7k2f9q to confirm deletion",
  );
  fireEvent.change(typed, { target: { value: "Sample" } });
  assert.ok(confirm.disabled);
  fireEvent.change(typed, { target: { value: "Sample-log-7k2f9q" } });
  assert.equal(warns(), false);
  fireEvent.click(confirm);
  await waitFor(() => assert.equal(calls().length, 3));
  assert.deepEqual(calls()[2]?.input, {
    scopeId: logId,
    confirmedScopeId: logId,
    confirmedName: "Sample-log-7k2f9q",
  });
  assert.equal(warns(), true);
  await act(async () =>
    purged.resolve({ scopeId: logId, status: "purged", recordCount: 150 }),
  );
  await screen.findByText("Data in Sample · Log deleted.");
  assert.equal(warns(), false);
});

/** Opens the purge of a Scope whose name the caller may change. */
async function openPurge(name: () => string) {
  const worker = stub(({ operation, input }) => {
    if (operation === "admin.scope.list")
      return { items: [{ ...firstScope, name: name() }, globalScope] };
    if (operation === "admin.data.purge")
      return { status: input.dryRun ? "planned" : "purged", scopeId };
    return undefined;
  });
  launch(`scope?scope=${scopeId}`, worker);
  fireEvent.click(await screen.findByText("Delete", { selector: "summary" }));
  const open = async () => {
    const button = () =>
      screen.getByRole<HTMLButtonElement>("button", {
        name: "Delete selected Scope data",
      });
    await waitFor(() => assert.ok(!button().disabled));
    fireEvent.click(button());
    const dialog = within(screen.getByRole("dialog"));
    fireEvent.click(dialog.getByRole("radio", { name: "All records" }));
    const typed =
      await dialog.findByLabelText<HTMLInputElement>(/to confirm deletion$/u);
    return {
      typed,
      prompt: typed.labels![0]!.textContent,
      confirm: dialog.getByRole<HTMLButtonElement>("button", {
        name: "Delete",
      }),
    };
  };
  const purges = () =>
    worker.calls
      .filter(
        ({ operation, input }) =>
          operation === "admin.data.purge" && !input.dryRun,
      )
      .map(({ input }) => input);
  return { open, purges };
}

void test("A renamed Scope discards the purge preview and what was typed", async () => {
  let name = "Sample";
  const { open, purges } = await openPurge(() => name);
  const before = await open();
  fireEvent.change(before.typed, { target: { value: "Sample" } });
  assert.ok(!before.confirm.disabled);
  name = "Renamed";
  fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
  await waitFor(() => assert.ok(!screen.queryByRole("dialog")));
  const after = await open();
  assert.equal(after.prompt, "Type Renamed to confirm deletion");
  assert.equal(after.typed.value, "");
  assert.ok(after.confirm.disabled);
  fireEvent.change(after.typed, { target: { value: "Renamed" } });
  fireEvent.click(after.confirm);
  await screen.findByText(/^Data in Renamed .*deleted\.$/u);
  assert.deepEqual(purges(), [
    { scopeId, confirmedScopeId: scopeId, confirmedName: "Renamed" },
  ]);
});

for (const [name, phrase, refused] of [
  [" Sample ", " Sample ", ["", "Sample"]],
  ["   ", scopeId, ["", "   "]],
  ["Sam\nple", scopeId, ["", "Sample", "Sam ple"]],
] as const)
  void test(`Purging the Scope named ${JSON.stringify(name)} asks for ${phrase === name ? "that exact name" : "its ID"}, once`, async () => {
    const { open, purges } = await openPurge(() => name);
    const { typed, prompt, confirm } = await open();
    assert.equal(
      prompt,
      `Type ${phrase === name ? name : `the Scope ID ${scopeId}`} to confirm deletion`,
    );
    for (const value of refused) {
      fireEvent.change(typed, { target: { value } });
      assert.ok(confirm.disabled, JSON.stringify(value));
    }
    fireEvent.change(typed, { target: { value: phrase } });
    // Both clicks arrive before the page is drawn again.
    act(() => {
      confirm.click();
      confirm.click();
    });
    await screen.findByText(/^Data in .*deleted\.$/u);
    assert.deepEqual(purges(), [
      { scopeId, confirmedScopeId: scopeId, confirmedName: name },
    ]);
  });

void test("Deleting knowledge asks for the column and comes back with AI off", async () => {
  let deleted = false;
  const worker = stub(({ operation, input }) => {
    if (operation === "admin.scope.list")
      return {
        items: pairedScopes.map((scope) =>
          deleted && scope.scopeId === logId
            ? { ...scope, allowGeneration: false }
            : scope,
        ),
      };
    if (operation === "admin.knowledge.delete") {
      deleted = true;
      return { scopeId: input.scopeId, topics: 5 };
    }
    return undefined;
  });
  launch("scope", worker);
  const choice = await screen.findByRole<HTMLSelectElement>("combobox", {
    name: "Scope",
  });
  await within(choice).findByRole("option", { name: "Sample" });
  fireEvent.change(choice, { target: { value: scopeId } });
  const ai = () =>
    screen.getByRole<HTMLInputElement>("switch", {
      name: "Allow AI for Sample (/sample) · Log",
    });
  await waitFor(() => assert.equal(ai().disabled, false));
  assert.equal(ai().checked, true);
  fireEvent.click(screen.getByText("Delete", { selector: "summary" }));
  // The second button belongs to the Log column.
  const open = () => {
    fireEvent.click(
      screen.getAllByRole("button", { name: "Delete selected Scope data" })[1]!,
    );
    return within(
      screen.getByRole("dialog", { name: "Delete selected Scope data?" }),
    );
  };
  let dialog = open();
  dialog.getByText(/Sample · Log/u);
  // A choice that was cancelled is not there the next time.
  fireEvent.click(dialog.getByRole("radio", { name: "All records" }));
  fireEvent.click(dialog.getByRole("button", { name: "Close dialog" }));
  dialog = open();
  assert.equal(
    dialog.getByRole<HTMLButtonElement>("button", { name: "Delete" }).disabled,
    true,
  );
  fireEvent.click(dialog.getByRole("radio", { name: "Knowledge only" }));
  const sent = () =>
    worker.calls
      .filter(
        ({ operation, input }) =>
          operation === "admin.knowledge.delete" ||
          (operation === "admin.data.purge" && !input.dryRun),
      )
      .map(({ operation, scopeId: scope, input, expectedConfigRevision }) => ({
        operation,
        scope,
        input,
        expectedConfigRevision,
      }));
  assert.deepEqual(sent(), []);
  fireEvent.click(dialog.getByRole("button", { name: "Delete" }));
  await screen.findByText("Knowledge in Sample · Log deleted. AI is off.");
  assert.deepEqual(sent(), [
    {
      operation: "admin.knowledge.delete",
      scope: logId,
      input: { scopeId: logId },
      expectedConfigRevision: 2,
    },
  ]);
  await waitFor(() => assert.equal(ai().checked, false));
  assert.ok(!screen.queryByRole("dialog"));
});

void test("A scope on a later list page is selectable and persists across navigation", async () => {
  const worker = stub(({ operation, input }) =>
    operation === "admin.scope.list"
      ? input.cursor
        ? { items: [firstScope] }
        : { items: [globalScope], nextCursor: "more" }
      : undefined,
  );
  launch("records", worker);
  const scope = screen.getByRole<HTMLSelectElement>("combobox", {
    name: "Scope",
  });
  await within(scope).findByRole("option", { name: "Sample" });
  fireEvent.change(scope, { target: { value: scopeId } });
  assert.equal(window.localStorage.getItem("memnive-scope"), scopeId);
  await act(async () => {
    window.location.hash = "#/overview";
    window.dispatchEvent(new dom.window.HashChangeEvent("hashchange"));
  });
  await screen.findByRole("button", { name: "Overview", current: "page" });
  assert.equal(scope.value, scopeId);
  await act(async () => {
    window.location.hash = "#/records";
    window.dispatchEvent(new dom.window.HashChangeEvent("hashchange"));
  });
  assert.equal(
    screen.getByRole<HTMLSelectElement>("combobox", { name: "Scope" }).value,
    scopeId,
  );
});

void test("A refreshed list clears a deleted Scope, including its saved choice and deep link", async () => {
  let listed = true;
  const worker = stub(({ operation }) =>
    operation === "admin.scope.list"
      ? { items: listed ? [firstScope, globalScope] : [globalScope] }
      : undefined,
  );
  launch(`backups?scope=${scopeId}`, worker);
  const choice = screen.getByRole<HTMLSelectElement>("combobox", {
    name: "Scope",
  });
  await within(choice).findByRole("option", { name: "Sample" });
  assert.equal(choice.value, scopeId);
  listed = false;
  fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
  // The saved choice goes last: the picker is empty a moment before it.
  await waitFor(() =>
    assert.equal(window.localStorage.getItem("memnive-scope"), null),
  );
  assert.equal(choice.value, "");
  assert.equal(window.location.hash, "#/backups");
});

void test("A fresh Dashboard restores the shared Log selection and a scope link overrides it", async () => {
  window.localStorage.setItem("memnive-scope", logId);
  window.history.replaceState(null, "", "#/settings");
  const worker = stub(({ operation }) =>
    operation === "admin.scope.list" ? { items: pairedScopes } : undefined,
  );
  render(<App dashboardApi={worker.api} />);
  await screen.findByRole("button", { name: "Log", pressed: true });
  window.location.hash = `/records?scope=${otherScope}`;
  await waitFor(() =>
    assert.equal(
      screen.getByRole<HTMLSelectElement>("combobox", { name: "Scope" }).value,
      otherScope,
    ),
  );
  assert.equal(window.localStorage.getItem("memnive-scope"), otherScope);
  await waitFor(() =>
    assert.ok(
      worker.calls.some(
        (call) =>
          call.operation === "memory.find" && call.scopeId === otherScope,
      ),
    ),
  );
});
