import assert from "node:assert/strict";
import test, { afterEach } from "node:test";
import React from "react";
import { App } from "../../packages/dashboard/src/app.js";
import { formatDate } from "../../packages/dashboard/src/view-shared.js";
import {
  historyPage,
  listPage,
  knownAt,
  scopeId,
  searchPage,
  topic,
  topicItem,
  topicRef,
} from "./knowledge-fixtures.js";
import {
  cleanup,
  fireEvent,
  render,
  screen,
  stub,
  waitFor,
  within,
} from "./ui-fixture.js";
import "./records-view.test.js";
import "./sessions-view.test.js";
import "./search-filter-input.test.js";
afterEach(cleanup);
void test("A Topic row opens details at its Scope and snapshot", async () => {
  window.history.replaceState(null, "", `#/records?scope=${scopeId}`);
  window.localStorage.clear();
  const worker = stub(({ operation, input }) => {
    if (
      operation === "memory.find" &&
      input.targets &&
      (input.targets as Record<string, boolean>).topic
    )
      return { hits: [topicItem], knownAt, diagnostics: [] };
    if (operation === "memory.get")
      return { record: topic, scopeId, knownAt, ref: topicRef };
    if (operation === "memory.sources") return { items: [], knownAt };
    return undefined;
  });
  render(<App dashboardApi={worker.api} />);
  await screen.findByText("0 loaded");
  const inspector = within(screen.getByRole("main"));
  fireEvent.click(inspector.getByText("Search filters"));
  fireEvent.click(inspector.getByLabelText("Topic"));
  fireEvent.click(inspector.getByRole("button", { name: "Find records" }));
  fireEvent.click(await screen.findByRole("button", { name: "Observations" }));
  await screen.findByRole("button", {
    name: "Records",
    exact: true,
    current: "page",
  });
  await screen.findByRole("heading", { name: "Observations" });
  assert.deepEqual(
    worker.calls.find(({ operation }) => operation === "memory.get"),
    {
      schemaVersion: 1,
      operation: "memory.get",
      scopeId,
      input: { target: { ref: topicRef }, knownAt },
    },
  );
  fireEvent.change(screen.getByRole("combobox", { name: "Scope" }), {
    target: { value: "" },
  });
  await waitFor(() =>
    assert.ok(screen.queryByRole("heading", { name: "Observations" }) === null),
  );
});

void test("Graph and Records keep separate results until opening another screen", async () => {
  window.history.replaceState(null, "", "#/graph");
  window.localStorage.clear();
  const worker = stub(({ operation }) => {
    if (operation === "profile.history") return historyPage();
    if (operation === "profile.list") return listPage();
    if (operation === "memory.search") return searchPage();
    if (operation === "memory.find")
      return { hits: [topicItem], knownAt, diagnostics: [] };
  });
  render(<App dashboardApi={worker.api} />);
  const tabs = () =>
    within(screen.getByRole("navigation", { name: "Dashboard sections" }));
  const click = (name: string) =>
    fireEvent.click(tabs().getByRole("button", { name }));
  assert.equal(
    tabs().getByRole("button", { name: "Graph" }).getAttribute("aria-current"),
    "page",
  );
  await screen.findByRole("slider");
  fireEvent.change(screen.getByLabelText("Query"), {
    target: { value: "Antares" },
  });
  const at = "2026-11-15T09:00";
  const chipName = "Valid at " + formatDate(at);
  fireEvent.click(screen.getByText("Search filters"));
  fireEvent.change(screen.getByLabelText("Valid"), { target: { value: "at" } });
  fireEvent.change(screen.getByLabelText("Valid at"), {
    target: { value: at },
  });
  fireEvent.click(
    within(screen.getByRole("main")).getByRole("button", { name: "Search" }),
  );
  await screen.findByLabelText("Search hits");
  click("Records");
  await screen.findByText("1 loaded");
  assert.equal(screen.queryByRole("button", { name: chipName }), null);
  click("Graph");
  await screen.findByLabelText("Search hits");
  assert.ok(screen.getByRole("button", { name: chipName }));
  fireEvent.click(screen.getByText("Search filters"));
  assert.equal(screen.getByLabelText<HTMLSelectElement>("Valid").value, "at");
  assert.equal(screen.getByLabelText<HTMLInputElement>("Valid at").value, at);
  assert.equal(
    screen.getByLabelText<HTMLInputElement>("Query").value,
    "Antares",
  );
  click("Records");
  await screen.findByText("1 loaded");
  const reads = (operation: string) =>
    worker.calls.filter((c) => c.operation === operation).length;
  assert.equal(reads("memory.search"), 1);
  assert.equal(reads("memory.find"), 1);
  const sections = within(
    screen.getByRole("navigation", { name: "Dashboard sections" }),
  );
  fireEvent.click(sections.getByRole("button", { name: "Overview" }));
  await sections.findByRole("button", { name: "Overview", current: "page" });
  fireEvent.click(sections.getByRole("button", { name: "Records" }));
  await screen.findByText("1 loaded");
  assert.equal(reads("memory.find"), 2);
  click("Graph");
  await screen.findByRole("slider");
  assert.equal(screen.getByLabelText<HTMLInputElement>("Query").value, "");
  assert.equal(screen.queryByLabelText("Search hits"), null);
});
