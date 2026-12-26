import assert from "node:assert/strict";
import test, { afterEach } from "node:test";
import type { AdminOperationOutput } from "@memnive/contracts";
import React from "react";
import { App } from "../../packages/dashboard/src/app.js";
import { otherScope, scopeId } from "./knowledge-fixtures.js";
import {
  act,
  cleanup,
  failure,
  firstScope,
  globalScope,
  fireEvent,
  render,
  screen,
  stub as dashboardStub,
  waitFor,
  within,
} from "./ui-fixture.js";

afterEach(cleanup);

type Scan = AdminOperationOutput<"admin.history.scan">;
const group = (key: string, sessions: number) => ({
  key: key.repeat(64),
  source: "codex" as const,
  sessions,
  firstAt: "2026-01-10T12:00:00Z",
  lastAt: "2026-01-15T12:00:00Z",
});
const sampleMain = "ffffffff-ffff-4fff-8fff-ffffffffffff";
const secondMain = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
const alpha = group("a", 4);
const beta = group("b", 1);
const gamma = { ...group("c", 3), source: "claude-code" as const };
const delta = { ...group("d", 2), source: "agy" as const };
const scan: Scan = {
  version: 3,
  configRevision: 17,
  scopes: [
    { scopeId, generation: false, embedding: false },
    { scopeId: otherScope, generation: false, embedding: true },
  ],
  sources: [
    { source: "codex", found: true, issues: { TURN_INCOMPLETE: 2 } },
    { source: "claude-code", found: true, issues: { RECORD_INVALID: 1 } },
  ],
  rows: [
    {
      directory: "/sample",
      suggestion: { scopeId, reason: "init" },
      groups: [
        alpha,
        {
          ...beta,
          firstAt: "2026-01-05T12:00:00Z",
        },
      ],
    },
    {
      directory: "/sample/sub",
      suggestion: { scopeId, reason: "projectPath" },
      groups: [gamma],
    },
    {
      directory: "/other",
      suggestion: { scopeId: null, reason: "none" },
      groups: [delta],
    },
  ],
};
const result = {
  version: 3,
  scopes: [
    { scopeId, saved: 5, duplicates: 4, conflicts: 3, invalid: 2 },
    { scopeId: otherScope, saved: 2, duplicates: 0, conflicts: 0, invalid: 0 },
  ],

  sources: [{ source: "codex", found: true, issues: {} }],
};

function stub(respond: Parameters<typeof dashboardStub>[0]) {
  return dashboardStub((call) => {
    if (call.operation === "admin.scope.list")
      return {
        items: [
          { ...firstScope, name: "Sample-log-7k2f9q", logOf: sampleMain },
          {
            ...globalScope,
            name: "Second-log-q2f9k7",
            logOf: secondMain,
          },
          {
            ...globalScope,
            scopeId: sampleMain,
            name: "Sample",
            logScopeId: firstScope.scopeId,
          },
          {
            ...globalScope,
            name: "Second",
            scopeId: secondMain,
            logScopeId: globalScope.scopeId,
          },
        ],
      };
    return respond(call);
  });
}

async function launch(worker: ReturnType<typeof stub>) {
  window.history.replaceState(null, "", `#/scope?scope=${scopeId}`);
  render(<App dashboardApi={worker.api} />);
  fireEvent.click(
    await screen.findByRole("button", { name: "Import history" }),
  );
}
const button = (name: string) =>
  screen.getByRole<HTMLButtonElement>("button", { name });
const included = (directory: string) =>
  screen.getByRole<HTMLInputElement>("checkbox", {
    name: `Import ${directory}`,
  });
const directoryRow = (directory: string) =>
  screen.getByRole("row", {
    name: (name) => name.split(/\s+/u).includes(directory),
  });

void test("History review imports the checked directories into the selected Scope", async () => {
  const pendingScan = Promise.withResolvers<Scan>();
  const pendingImport = Promise.withResolvers<typeof result>();
  const worker = stub(({ operation }) => {
    if (operation === "admin.history.scan") return pendingScan.promise;
    if (operation === "admin.history.import") return pendingImport.promise;
  });
  await launch(worker);
  assert.equal(screen.queryByRole("button", { name: /Scan history/u }), null);
  assert.ok(!button("Close dialog").disabled);
  screen.getByRole("status", { name: "Scanning history" });
  await act(async () => pendingScan.resolve(scan));
  assert.ok(!screen.queryByRole("status", { name: "Scanning history" }));
  const table = await screen.findByRole("table", {
    name: "History by directory",
  });
  assert.equal(
    within(table).getAllByRole("checkbox", { name: /^Import \//u }).length,
    3,
  );
  const row = directoryRow("/sample");
  const first = new Date("2026-01-05T12:00:00Z").toLocaleDateString();
  const last = new Date("2026-01-15T12:00:00Z").toLocaleDateString();
  assert.ok(within(row).getByText(`${first} – ${last}`));
  assert.ok(within(row).getByRole("cell", { name: "5" }));
  assert.ok(screen.getByText("turn incomplete (2)"));
  assert.ok(screen.getByText("record invalid (1)"));
  const agents = within(screen.getByRole("group", { name: "Agent" }));
  // Directories suggested for the chosen Scope start checked.
  assert.equal(included("/sample").checked, true);
  assert.equal(included("/sample/sub").checked, true);
  assert.equal(included("/other").checked, false);
  assert.ok(!screen.queryByText(/sends imported memories/u));
  assert.ok(button("Import 8 sessions"));

  // Select all checks every shown directory, and clears them again.
  const all = screen.getByRole<HTMLInputElement>("checkbox", {
    name: "Import all",
  });
  assert.equal(all.indeterminate, true);
  fireEvent.click(all);
  assert.equal(included("/other").checked, true);
  assert.ok(button("Import 10 sessions"));
  fireEvent.click(all);
  assert.ok(button("Import 0 sessions").disabled);
  fireEvent.click(all);
  // Choosing an agent shows and imports only its history.
  const codex = agents.getByRole("button", { name: "Codex" });
  fireEvent.click(codex);
  assert.equal(codex.getAttribute("aria-pressed"), "true");
  // The chosen agent's reading problems are the only ones shown.
  assert.ok(screen.getByText("turn incomplete (2)"));
  assert.equal(screen.queryByText("record invalid (1)"), null);
  assert.ok(!screen.queryByRole("checkbox", { name: "Import /other" }));
  assert.ok(within(directoryRow("/sample")).getByRole("cell", { name: "5" }));
  fireEvent.click(button("Import 5 sessions"));
  assert.ok(button("Importing history…").disabled);
  assert.ok(included("/sample").disabled);
  screen.getByRole("status", { name: "Importing history" });
  assert.ok(button("Close dialog").disabled);
  await act(async () => pendingImport.resolve(result));

  assert.deepEqual(
    worker.calls.filter((call) => call.operation.startsWith("admin.history.")),
    [
      {
        schemaVersion: 1,
        operation: "admin.history.scan",
        input: { version: 3 },
      },
      {
        schemaVersion: 1,
        operation: "admin.history.import",
        expectedConfigRevision: 17,
        input: {
          version: 3,
          expectedConfigRevision: 17,
          mappings: {
            [alpha.key]: scopeId,
            [beta.key]: scopeId,
            [gamma.key]: null,
            [delta.key]: null,
          },
        },
      },
    ],
  );
  const results = await screen.findByRole("table", {
    name: "Import results by Scope",
  });
  const sample = within(results).getByRole("row", { name: /\bSample\b/u });
  for (const value of ["5", "4", "3", "2"])
    within(sample).getByRole("cell", { name: value });
  assert.equal(
    screen
      .getByRole("link", { name: "Open Records for Sample" })
      .getAttribute("href"),
    `#/records?scope=${scopeId}`,
  );
  fireEvent.click(
    screen.getByRole("link", { name: "Open Records for Second" }),
  );
  await waitFor(() =>
    assert.ok(
      worker.calls.some(
        (call) =>
          call.operation === "memory.find" && call.scopeId === otherScope,
      ),
    ),
  );
});

void test("Closing the dialog stops a running scan", async () => {
  const firstScan = Promise.withResolvers<Scan>();
  const worker = stub(({ operation }) =>
    operation === "admin.history.scan" ? firstScan.promise : undefined,
  );
  await launch(worker);
  screen.getByRole("status", { name: "Scanning history" });
  fireEvent.keyDown(document, { key: "Escape" });
  assert.equal(screen.queryByRole("dialog"), null);
  // The scan no longer holds the Dashboard busy, though it never answered.
  await waitFor(() => assert.ok(!button("Import history").disabled));
  await act(async () => firstScan.resolve(scan));
  assert.equal(screen.queryByText("History scan complete."), null);

  fireEvent.click(button("Import history"));
  screen.getByRole("status", { name: "Scanning history" });
  fireEvent.click(button("Close dialog"));
  await waitFor(() => assert.ok(!button("Import history").disabled));
  assert.equal(
    worker.calls.filter((call) => call.operation === "admin.history.scan")
      .length,
    2,
  );
});

void test("Choosing another Scope above re-reads the suggestions and warns when it sends to providers", async () => {
  const worker = stub(({ operation }) =>
    operation === "admin.history.scan" ? scan : undefined,
  );
  await launch(worker);
  await screen.findByRole("button", { name: "Import 8 sessions" });
  fireEvent.click(button("Close dialog"));
  fireEvent.change(screen.getByRole("combobox", { name: "Scope" }), {
    target: { value: secondMain },
  });
  fireEvent.click(button("Import history"));
  // No directories are suggested for the second log.
  await waitFor(() => assert.ok(button("Import 0 sessions").disabled));
  assert.ok(!screen.queryByText(/sends imported memories/u));
  fireEvent.click(included("/other"));
  assert.ok(button("Import 2 sessions"));
  assert.ok(screen.getByText(/Second.*Vector/u));
});

void test("History cannot be imported into a Scope outside the scan destinations", async () => {
  const worker = stub(({ operation }) =>
    operation === "admin.history.scan"
      ? { ...scan, scopes: [{ scopeId, generation: false, embedding: true }] }
      : undefined,
  );
  await launch(worker);
  await screen.findByRole("checkbox", { name: "Import /sample" });
  assert.ok(screen.getByText("Sample · Log"));
  assert.equal(
    screen.queryByRole("combobox", { name: "History import destination" }),
    null,
  );
  fireEvent.click(button("Close dialog"));
  fireEvent.change(screen.getByRole("combobox", { name: "Scope" }), {
    target: { value: secondMain },
  });
  fireEvent.click(button("Import history"));
  assert.ok(
    await screen.findByText(
      "Choose a Scope with a log to import history into.",
    ),
  );
  await waitFor(() => assert.ok(included("/sample").disabled));
  assert.ok(button("Import 0 sessions").disabled);
  assert.ok(
    !worker.calls.some((call) => call.operation === "admin.history.import"),
  );
});

void test("A revision conflict discards the previous choices and retries with the new scan", async () => {
  let revision = 17;
  const worker = stub(({ operation, expectedConfigRevision }) => {
    if (operation === "admin.history.scan")
      return { ...scan, configRevision: revision };
    if (operation === "admin.history.import")
      return expectedConfigRevision === 17 ? failure("CONFLICT", 409) : result;
  });
  await launch(worker);
  await screen.findByRole("button", { name: "Import 8 sessions" });
  fireEvent.click(included("/sample"));
  fireEvent.click(included("/sample/sub"));
  assert.ok(button("Import 0 sessions").disabled);
  fireEvent.click(included("/other"));
  fireEvent.click(button("Import 2 sessions"));
  assert.match(
    (await screen.findByRole("alert")).textContent ?? "",
    /Settings have changed.*skips duplicates/u,
  );
  revision = 21;
  fireEvent.click(button("Close dialog"));
  fireEvent.click(button("Import history"));
  await screen.findByRole("button", { name: "Import 8 sessions" });
  assert.equal(included("/sample").checked, true);
  assert.equal(included("/sample/sub").checked, true);
  assert.equal(included("/other").checked, false);
  fireEvent.click(button("Import 8 sessions"));
  await screen.findByRole("table", { name: "Import results by Scope" });
  const retried = worker.calls
    .filter((call) => call.operation === "admin.history.import")
    .at(-1);
  assert.equal(retried?.input.expectedConfigRevision, 21);
  assert.equal(retried?.expectedConfigRevision, 21);
  fireEvent.click(button("Close dialog"));
  fireEvent.click(button("Import history"));
  await screen.findByRole("button", { name: "Import 8 sessions" });
  assert.ok(!screen.queryByRole("table", { name: "Import results by Scope" }));
});

for (const status of [503, 504]) {
  void test(`History import offers a fresh scan after HTTP ${status}`, async () => {
    let scans = 0;
    const worker = stub(({ operation }) => {
      if (operation === "admin.history.scan")
        return ++scans === 1
          ? scan
          : {
              ...scan,
              rows: [],
              sources: [
                {
                  source: "codex",
                  found: false,
                  issues: { SOURCE_MISSING: 1 },
                },
              ],
            };
      if (operation === "admin.history.import")
        return new Response(null, { status });
    });
    await launch(worker);
    fireEvent.click(
      await screen.findByRole("button", { name: "Import 8 sessions" }),
    );
    assert.match(
      (await screen.findByRole("alert")).textContent ?? "",
      /Importing again skips duplicates/u,
    );
    fireEvent.click(button("Close dialog"));
    fireEvent.click(button("Import history"));
    await screen.findByText("No importable history found");
    // An agent without history is not reported as a problem.
    assert.ok(!screen.queryByText(/source missing/u));
    assert.ok(!screen.queryByRole("table", { name: "History by directory" }));
  });
}

void test("A failed opening scan is reported inside Import and reopening scans again", async () => {
  let attempts = 0;
  const worker = stub(({ operation }) =>
    operation === "admin.history.scan"
      ? ++attempts === 1
        ? failure("INTERNAL", 500)
        : scan
      : undefined,
  );
  await launch(worker);
  const dialog = within(screen.getByRole("dialog", { name: "Import" }));
  await dialog.findByRole("alert");
  fireEvent.click(dialog.getByRole("button", { name: "Close dialog" }));
  fireEvent.click(button("Import history"));
  await screen.findByRole("table", { name: "History by directory" });
  assert.equal(attempts, 2);
});
