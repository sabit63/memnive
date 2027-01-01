import assert from "node:assert/strict";
import test, { afterEach } from "node:test";
import React from "react";
import { adminOperationSchemas } from "@memnive/contracts";
import { App } from "../../packages/dashboard/src/app.js";
import {
  axisTicks,
  dayStarts,
  filterDays,
  sourceNames,
  usageGroups,
  usageSeries,
  usageSum,
  usageTotals,
  type UsageRow,
  type UsageSource,
} from "../../packages/dashboard/src/usage-data.js";
import { id, otherScope, scopeId } from "./knowledge-fixtures.js";
import {
  act,
  cleanup,
  failure,
  fireEvent,
  render,
  screen,
  stub,
  waitFor,
  within,
} from "./ui-fixture.js";

afterEach(cleanup);

const row = (changes: Partial<UsageRow> = {}): UsageRow => ({
  source: { kind: "scope", scopeId },
  stage: "contents",
  modelId: "gpt-6-luna",
  completed: true,
  calls: 3,
  durationMs: 120,
  inputTokens: 20,
  outputTokens: 10,
  cachedInputTokens: 4,
  reasoningOutputTokens: 6,
  ...changes,
});
const day = (rows: UsageRow[]) => ({ from: new Date(0), rows });

void test("Days run from local midnight to local midnight, oldest first, and end tomorrow", () => {
  assert.deepEqual(
    dayStarts(new Date(2026, 10, 1, 15, 30), 3).map((start) => [
      start.getMonth(),
      start.getDate(),
      start.getHours(),
    ]),
    [
      [9, 30, 0],
      [9, 31, 0],
      [10, 1, 0],
      [10, 2, 0],
    ],
  );
});

void test("Totals add the days up by Scope, stage, model and result", () => {
  const failed = row({ completed: false, calls: 1 });
  assert.deepEqual(usageTotals([day([row(), failed]), day([row()]), day([])]), [
    row({
      calls: 6,
      durationMs: 240,
      inputTokens: 40,
      outputTokens: 20,
      cachedInputTokens: 8,
      reasoningOutputTokens: 12,
    }),
    failed,
  ]);
});

void test("Groups put Scopes before Personas in name order, rows in stage order, and add each source up", () => {
  const persona = (personaId: string): UsageSource => ({
    kind: "persona",
    personaId,
  });
  const other: UsageSource = { kind: "scope", scopeId: otherScope };
  const names = new Map([
    [scopeId, "Zeta"],
    [otherScope, "Alpha"],
    ["p1", "Zeta"],
    ["p2", "Beta"],
  ]);
  const groups = usageGroups(
    [
      row({ source: persona("p1"), stage: "consolidation" }),
      row({ source: persona("p2"), stage: "reflection" }),
      row({ stage: "later" }),
      row({ stage: "entity" }),
      row({ completed: false, calls: 1 }),
      row({ modelId: "claude-haiku-5-5" }),
      row(),
      row({ stage: "plan" }),
      row({ source: other }),
      row({ source: persona("p1"), stage: "reflection" }),
    ],
    (source) =>
      names.get(source.kind === "scope" ? source.scopeId : source.personaId)!,
  );
  assert.deepEqual(
    groups.map(({ source }) => source),
    [other, { kind: "scope", scopeId }, persona("p2"), persona("p1")],
  );
  // A stage the order does not know follows the known ones.
  assert.deepEqual(
    groups[1]!.rows.map(({ stage, modelId, completed }) => [
      stage,
      modelId,
      completed,
    ]),
    [
      ["plan", "gpt-6-luna", true],
      ["contents", "claude-haiku-5-5", true],
      ["contents", "gpt-6-luna", true],
      ["contents", "gpt-6-luna", false],
      ["entity", "gpt-6-luna", true],
      ["later", "gpt-6-luna", true],
    ],
  );
  assert.deepEqual(
    groups[3]!.rows.map(({ stage }) => stage),
    ["reflection", "consolidation"],
  );
  assert.deepEqual(groups[1]!.total, {
    calls: 16,
    durationMs: 720,
    inputTokens: 120,
    outputTokens: 60,
    cachedInputTokens: 24,
    reasoningOutputTokens: 36,
  });
  assert.deepEqual(usageSum(groups.map(({ total }) => total)).calls, 28);
  assert.equal(usageSum([]).inputTokens, 0);
  // Sources with the same name keep their own rows.
  const same = usageGroups([row(), row({ source: other })], () => "Team");
  assert.deepEqual(
    same.map(({ rows }) => rows.length),
    [1, 1],
  );
});

void test("Sources of one kind that show the same name are told apart by their IDs", () => {
  const scope = (scopeId: string): UsageSource => ({ kind: "scope", scopeId });
  const persona = (personaId: string): UsageSource => ({
    kind: "persona",
    personaId,
  });
  const names: Record<string, string> = { a: "Team", b: "Team", c: "Solo" };
  const name = sourceNames(
    // A source that is listed twice is still one source.
    [
      scope("a"),
      scope("a"),
      scope("b"),
      scope("c"),
      persona("c"),
      persona("d"),
    ],
    (source) =>
      source.kind === "scope"
        ? names[source.scopeId]!
        : (names[source.personaId] ?? "Team"),
  );
  assert.equal(name(scope("a")), "Team (a)");
  assert.equal(name(scope("b")), "Team (b)");
  assert.equal(name(scope("c")), "Solo");
  // A Scope and a Persona may share a name: their kind tells them apart.
  assert.equal(name(persona("c")), "Solo");
  assert.equal(name(persona("d")), "Team");
  // A source the list does not hold keeps its plain name.
  assert.equal(name(persona("e")), "Team");
});

void test("A source filter keeps every day and only the rows of its kind", () => {
  const persona = row({ source: { kind: "persona", personaId: "mira" } });
  const days = [day([row(), persona]), day([persona]), day([])];
  assert.equal(filterDays(days, "all"), days);
  assert.deepEqual(
    filterDays(days, "scope").map(({ rows }) => rows),
    [[row()], [], []],
  );
  assert.deepEqual(
    filterDays(days, "persona").map(({ rows }) => rows),
    [[persona], [persona], []],
  );
});

void test("Series split tokens by type or by name, in name order, and fold the smallest past eight into Other", () => {
  const days = [
    day([row(), row({ modelId: "claude-haiku-5-5", inputTokens: 1 })]),
    day([]),
  ];
  assert.deepEqual(usageSeries(days, "type", String), {
    series: [
      { key: "input", label: "Input" },
      { key: "output", label: "Output" },
    ],
    values: [
      [21, 20],
      [0, 0],
    ],
  });
  assert.deepEqual(usageSeries(days, "model", String), {
    series: [
      { key: "id:claude-haiku-5-5", label: "claude-haiku-5-5" },
      { key: "id:gpt-6-luna", label: "gpt-6-luna" },
    ],
    values: [
      [11, 30],
      [0, 0],
    ],
  });
  // A model may itself be called Other, or carry the name the folded rest
  // goes by inside: the rest is still its own series.
  const names = ["Other", "other", "m3", "m4", "m5", "m6", "m7", "m8", "m9"];
  const many = usageSeries(
    [
      day(
        names.map((modelId, index) =>
          row({ modelId, inputTokens: 10 - index, outputTokens: 0 }),
        ),
      ),
    ],
    "model",
    String,
  );
  assert.deepEqual(
    many.series.map((item) => item.label).sort(),
    ["Other", "Other (2)", "m3", "m4", "m5", "m6", "m7", "other"].sort(),
  );
  assert.equal(many.series.at(-1)!.label, "Other (2)");
  assert.equal(new Set(many.series.map((item) => item.key)).size, 8);
  assert.equal(many.values[0]!.at(-1), 3 + 2);
  assert.equal(
    many.values[0]!.reduce((sum, value) => sum + value, 0),
    10 + 9 + 8 + 7 + 6 + 5 + 4 + 3 + 2,
  );
  // The rest is added up on its own, so a huge series does not swallow it.
  const huge = usageSeries(
    [
      day(
        Array.from({ length: 9 }, (_, index) =>
          row({
            stage: `s${index}`,
            inputTokens: index ? 1 : Number.MAX_SAFE_INTEGER,
            outputTokens: 0,
          }),
        ),
      ),
    ],
    "stage",
    String,
  );
  assert.equal(huge.series.at(-1)!.label, "Other (2)");
  assert.equal(huge.values[0]!.at(-1), 2);
});

void test("Scopes that show the same name stay separate series", () => {
  const split = usageSeries(
    [
      day([
        row(),
        row({ source: { kind: "scope", scopeId: otherScope }, inputTokens: 1 }),
      ]),
    ],
    "source",
    () => "Team",
  );
  assert.deepEqual(
    split.series.map((item) => item.label),
    ["Team", "Team"],
  );
  assert.deepEqual(
    new Set(split.series.map((item) => item.key)),
    new Set([`id:scope:${scopeId}`, `id:scope:${otherScope}`]),
  );
  assert.deepEqual(
    [...split.values[0]!].sort((a, b) => a - b),
    [11, 30],
  );
});

void test("Axis values are round and reach the largest day", () => {
  assert.deepEqual(axisTicks(0), [0, 1]);
  assert.deepEqual(axisTicks(3), [0, 1, 2, 3]);
  assert.deepEqual(axisTicks(30), [0, 10, 20, 30]);
  assert.deepEqual(axisTicks(95), [0, 25, 50, 75, 100]);
  assert.deepEqual(axisTicks(5_424_374), [0, 2_000_000, 4_000_000, 6_000_000]);
});

const usageItem = (scope: string, interval: number, changes = {}) => ({
  scopeId: scope,
  interval,
  batch: false,
  stage: "contents",
  modelId: scope === scopeId ? "gpt-6-luna" : "claude-haiku-5-5",
  completed: true,
  calls: 3,
  durationMs: 120,
  inputTokens: 20,
  outputTokens: 10,
  cachedInputTokens: 4,
  reasoningOutputTokens: 6,
  ...changes,
});
type UsageInput = { scopeId?: string; bounds: string[] };
/** A Worker whose Scopes each made calls today, and the first Scope one
 *  more three days ago. The rows follow the dates in the bounds, wherever
 *  those fall in a read. `instead` may answer a read its own way; `more`
 *  adds to today's calls of the first Scope. */
function usageWorker(
  instead?: (input: UsageInput) => unknown,
  more: () => number = () => 0,
) {
  const { input, output } = adminOperationSchemas["admin.usage.intervals"];
  const [earlier, , , today] = dayStarts(new Date(), 4).map((start) =>
    start.toISOString(),
  );
  return stub((call) => {
    if (call.operation === "admin.persona.usage.intervals")
      return { items: [], unavailablePersonaIds: [] };
    if (call.operation !== "admin.usage.intervals") return undefined;
    assert.ok(input.safeParse(call.input).success);
    const asked = call.input as UsageInput;
    // A chosen Scope is on the envelope too, and no other is.
    assert.equal(call.scopeId, asked.scopeId);
    const other = instead?.(asked);
    if (other !== undefined) return other;
    const value = {
      items: (asked.scopeId ? [asked.scopeId] : [scopeId, otherScope]).flatMap(
        (scope) =>
          asked.bounds.slice(0, -1).flatMap((from, interval) =>
            from === today
              ? [
                  usageItem(scope, interval, {
                    calls: scope === scopeId ? 3 + more() : 3,
                  }),
                ]
              : from === earlier && scope === scopeId
                ? [
                    usageItem(scope, interval, {
                      calls: 1,
                      inputTokens: 5,
                      outputTokens: 1,
                    }),
                  ]
                : [],
          ),
      ),
    };
    assert.ok(output.safeParse(value).success);
    return value;
  });
}
function open(worker: ReturnType<typeof stub>) {
  window.localStorage.clear();
  window.location.hash = "#/usage";
  render(<App dashboardApi={worker.api} />);
  return () =>
    worker.calls
      .filter(({ operation }) => operation === "admin.usage.intervals")
      .map(({ input }) => input as UsageInput);
}
function usageRow(model: string, calls: string) {
  const result = within(
    screen.getByRole("row", { name: (name) => name.includes(model) }),
  );
  result.getByRole("rowheader", { name: "contents" });
  result.getByRole("cell", { name: calls });
}
/** The numbers of the one row whose name starts this way, in column order. */
const counts = (name: RegExp) =>
  within(screen.getByRole("row", { name }))
    .getAllByRole("cell")
    .map((cell) => cell.textContent);
const shows = () => screen.queryByRole("group", { name: "Show" });
const chart = () =>
  within(screen.getByRole("region", { name: "Tokens per day" }));
const bars = () => chart().getAllByRole("button", { name: / tokens\./u });
function dayLabel(daysAgo: number) {
  const date = new Date();
  date.setDate(date.getDate() - daysAgo);
  return date.toLocaleDateString(undefined, {
    year: "numeric",
    month: "short",
    day: "numeric",
    weekday: "short",
  });
}
function dayButton(daysAgo: number) {
  const day = dayLabel(daysAgo);
  return chart().getByRole("button", { name: (label) => label.includes(day) });
}
/** The three numbers above the chart, each under its own name. */
function totals(input: number, output: number, calls: number) {
  assert.deepEqual(
    [...document.querySelectorAll(".usage-stats > div")].map((stat) => [
      stat.querySelector("dt")?.textContent,
      stat.querySelector("dd")?.textContent,
    ]),
    [
      ["Input tokens", String(input)],
      ["Output tokens", String(output)],
      ["Calls", String(calls)],
    ],
  );
}
const choose = (group: string, name: string) =>
  fireEvent.click(
    within(screen.getByRole("group", { name: group })).getByRole("button", {
      name,
    }),
  );
const scopes = () =>
  screen.getByRole("combobox", { name: "Scope", exact: true });
const refresh = () =>
  fireEvent.click(screen.getByRole("button", { name: "Refresh" }));

void test("Usage tokens charts each day of the period in one read, for every Scope and then for the chosen one", async () => {
  let more = 0;
  const reads = open(usageWorker(undefined, () => more));
  await screen.findByText("claude-haiku-5-5");
  usageRow("gpt-6-luna", "4");
  usageRow("claude-haiku-5-5", "3");
  // One read: the bounds are the local midnights around the last 30 days.
  assert.deepEqual(reads(), [
    { bounds: dayStarts(new Date(), 30).map((start) => start.toISOString()) },
  ]);
  totals(45, 21, 7);
  // Each Scope names its rows and holds what they add up to, in name order;
  // the last row adds up all of them.
  const table = within(screen.getByRole("region", { name: "Breakdown" }));
  table.getByRole("table", {
    name: "Usage in the last 30 days by source, stage and model",
  });
  assert.deepEqual(
    table.getAllByRole("rowheader").map((header) => header.textContent),
    ["Scope global", "contents", "Scope Sample", "contents", "Total"],
  );
  assert.deepEqual(counts(/^Scope global /u), [
    "3",
    "0.1s",
    "20",
    "10",
    "4",
    "6",
  ]);
  assert.deepEqual(counts(/^Scope Sample /u), [
    "4",
    "0.2s",
    "25",
    "11",
    "8",
    "12",
  ]);
  assert.deepEqual(counts(/^Total /u), ["7", "0.4s", "45", "21", "12", "18"]);
  // Only Scopes were read: there are no kinds of source to choose between.
  assert.equal(shows(), null);
  const legend = () => within(chart().getByRole("list", { name: "Series" }));
  assert.equal(bars().length, 30);
  for (const name of ["Input", "Output"]) legend().getByText(name);
  const label = (daysAgo: number) =>
    dayButton(daysAgo).getAttribute("aria-label")!;
  for (const value of ["6 tokens", "Input 5", "Output 1"])
    assert.ok(label(3).includes(value));
  assert.match(label(1), /\b0 tokens/u);
  for (const value of ["60 tokens", "Input 40", "Output 20"])
    assert.ok(label(0).includes(value));
  // The pointer and the keyboard read a day the same way, and Escape puts
  // the readout away.
  const readout = (daysAgo: number) => chart().queryByText(dayLabel(daysAgo));
  assert.equal(readout(0), null);
  fireEvent.focus(dayButton(0));
  assert.ok(readout(0));
  fireEvent.keyDown(dayButton(0), { key: "Escape" });
  assert.equal(readout(0), null);
  fireEvent.pointerEnter(dayButton(3));
  assert.ok(readout(3));
  fireEvent.pointerLeave(dayButton(3));
  assert.equal(readout(3), null);

  choose("Group by", "Model");
  for (const model of ["claude-haiku-5-5", "gpt-6-luna"]) {
    legend().getByText(model);
    assert.ok(label(0).includes(model + " 30"));
  }
  assert.match(label(0), /\b60 tokens/u);
  choose("Group by", "Source");
  for (const scope of ["global", "Sample"])
    legend().getByText(`Scope · ${scope}`);

  choose("Period", "7 days");
  await waitFor(() => assert.equal(bars().length, 7));
  assert.equal(reads().length, 2);
  assert.equal(reads()[1]!.bounds.length, 8);
  assert.match(label(3), /\b6 tokens/u);

  // A refresh shows what it read and keeps the period and the split.
  more = 10;
  refresh();
  await waitFor(() => totals(45, 21, 17));
  assert.equal(reads().length, 3);
  assert.equal(bars().length, 7);
  for (const [group, name] of [
    ["Period", "7 days"],
    ["Group by", "Source"],
  ] as const)
    within(screen.getByRole("group", { name: group })).getByRole("button", {
      name,
      pressed: true,
    });

  fireEvent.change(scopes(), { target: { value: otherScope } });
  await waitFor(() => {
    assert.equal(screen.queryByText("gpt-6-luna"), null);
    usageRow("claude-haiku-5-5", "3");
  });
  assert.equal(reads().at(-1)!.scopeId, otherScope);
  assert.equal(reads().at(-1)!.bounds.length, 8);
  // One Scope with one row: nothing to name the rows by or to add up.
  screen.getByRole("table", {
    name: "Usage in the last 7 days by stage and model",
  });
  assert.deepEqual(
    screen.getAllByRole("rowheader").map((header) => header.textContent),
    ["contents"],
  );
  // One Scope has no Scopes to split by.
  const groups = within(screen.getByRole("group", { name: "Group by" }));
  groups.getByRole("button", { name: "Type", pressed: true });
  for (const name of ["Model", "Stage"])
    groups.getByRole("button", { name, pressed: false });
  assert.equal(groups.queryByRole("button", { name: "Source" }), null);
});

void test("A read that fails shows the error and no numbers, for a new Scope and for a refresh", async () => {
  let down = false;
  open(
    usageWorker((input) =>
      input.scopeId === otherScope || down
        ? failure("SCOPE_DENIED", 403)
        : undefined,
    ),
  );
  const gone = () => {
    assert.equal(screen.queryByRole("table"), null);
    for (const value of ["45", "25"])
      assert.equal(screen.queryByText(value), null);
    assert.equal(
      screen.queryByRole("region", { name: "Tokens per day" }),
      null,
    );
  };
  await screen.findByText("claude-haiku-5-5");
  fireEvent.change(scopes(), { target: { value: otherScope } });
  await screen.findByRole("alert");
  gone();
  // The Scope it can read comes back as before.
  fireEvent.change(scopes(), { target: { value: scopeId } });
  await screen.findByText("gpt-6-luna");
  assert.equal(screen.queryByRole("alert"), null);
  // The same Scope, no longer readable: its old numbers go too.
  down = true;
  refresh();
  await screen.findByRole("alert");
  gone();
});

void test("An earlier read that answers late does not replace the chosen Scope's numbers", async () => {
  let late: (value: unknown) => void = () => undefined;
  const first = new Promise((resolve) => {
    late = resolve;
  });
  let held = false;
  open(
    usageWorker((input) => {
      if (input.scopeId || held) return undefined;
      held = true;
      return first;
    }),
  );
  await screen.findByRole("option", { name: "global" });
  fireEvent.change(scopes(), { target: { value: otherScope } });
  await waitFor(() => totals(20, 10, 3));
  await act(async () => {
    late({ items: [usageItem(scopeId, 29, { inputTokens: 999 })] });
    await first;
  });
  totals(20, 10, 3);
});

void test("A reply past the size limit is read again in halves and each row keeps its day", async () => {
  const reads = open(
    usageWorker((input) =>
      input.bounds.length > 16 ? failure("PAYLOAD_TOO_LARGE", 500) : undefined,
    ),
  );
  await screen.findByText("claude-haiku-5-5");
  // 31 bounds fail, then two halves that share the middle bound answer.
  const all = dayStarts(new Date(), 30).map((start) => start.toISOString());
  assert.deepEqual(
    new Set(reads().map((read) => read.bounds.join())),
    new Set([all, all.slice(0, 16), all.slice(15)].map((part) => part.join())),
  );
  // The numbers are those of one read: both dated rows are in the late
  // half, and land on their own days.
  totals(45, 21, 7);
  for (const [daysAgo, tokens] of [
    [18, 0],
    [15, 0],
    [3, 6],
    [0, 60],
  ] as const)
    assert.match(
      dayButton(daysAgo).getAttribute("aria-label")!,
      new RegExp(`\\b${tokens} tokens\\b`, "u"),
    );
});

void test("Usage formats durations at unit boundaries and marks only incomplete stages", async () => {
  const examples = [
    [400, "0.4s"],
    [999, "1.0s"],
    [1000, "1s"],
    [43500, "44s"],
    [59999, "1m 0s"],
    [60000, "1m 0s"],
    [70000, "1m 10s"],
    [3599999, "1h 0m"],
    [3600000, "1h 0m"],
    [3900000, "1h 5m"],
  ] as const;
  open(
    usageWorker(() => ({
      items: examples.map(([durationMs], index) =>
        usageItem(scopeId, 0, {
          modelId: `model-${index}`,
          durationMs,
          completed: index !== 0,
        }),
      ),
    })),
  );
  await screen.findByText("model-0");
  for (const [index, [, formatted]] of examples.entries()) {
    const cells = within(
      screen.getByRole("row", { name: new RegExp(`model-${index}\\b`, "u") }),
    );
    cells.getByRole("cell", { name: formatted });
    cells.getByRole("rowheader", {
      name: index === 0 ? "contents Incomplete" : "contents",
    });
  }
  // One Scope still adds its rows up.
  assert.equal(counts(/^Total /u)[0], "30");
  assert.equal(screen.queryByText("Completed"), null);
  assert.equal(screen.getAllByText("Incomplete").length, 1);
});

void test("All sources combine models and distinguish Scope and Persona even with identical names and IDs", async () => {
  const worker = stub(({ operation, input, scopeId: envelopeScope }) => {
    if (operation === "admin.usage.intervals")
      return { items: [usageItem(scopeId, 29)] };
    if (operation === "admin.persona.inventory")
      return { personas: [{ personaId: scopeId, seedName: "Sample" }] };
    if (operation !== "admin.persona.usage.intervals") return undefined;
    assert.equal(envelopeScope, undefined);
    const schema = adminOperationSchemas[operation];
    assert.ok(schema.input.safeParse(input).success);
    const { scopeId: personaId, ...item } = usageItem(scopeId, 29);
    return schema.output.parse({
      items: ["reflection", "consolidation"].map((stage) => ({
        ...item,
        personaId,
        stage,
      })),
      unavailablePersonaIds: [],
    });
  });
  open(worker);
  await screen.findByText("reflection");
  totals(60, 30, 9);
  const label = () => dayButton(0).getAttribute("aria-label")!;
  assert.match(label(), /Input 60.*Output 30/u);
  choose("Group by", "Model");
  assert.match(label(), /gpt-6-luna 90/u);
  choose("Group by", "Stage");
  for (const stage of ["contents", "reflection", "consolidation"])
    assert.ok(label().includes(`${stage} 30`));
  // The table says what each source is in words, the Scope first, and a
  // Persona's stages in the order they run.
  const sources = () =>
    screen.getAllByRole("rowheader").map((header) => header.textContent);
  assert.deepEqual(sources(), [
    "Scope Sample",
    "contents",
    "Persona Sample",
    "reflection",
    "consolidation",
    "Total",
  ]);
  for (const [kind, name] of [
    ["scope", "Scope"],
    ["persona", "Persona"],
  ] as const)
    assert.equal(
      screen
        .getByRole("rowheader", { name: `${name} Sample` })
        .querySelector(`[data-kind="${kind}"]`)?.textContent,
      name,
    );
  assert.deepEqual(counts(/^Persona Sample /u), [
    "6",
    "0.2s",
    "40",
    "20",
    "8",
    "12",
  ]);
  assert.equal(counts(/^Total /u)[0], "9");
  choose("Group by", "Source");
  assert.match(label(), /Persona · Sample 60/u);
  assert.match(label(), /Scope · Sample 30/u);

  // One kind of source at a time: the numbers, the chart and the table
  // follow, and nothing is read again.
  const personaCalls = () =>
    worker.calls.filter((call) => call.operation.startsWith("admin.persona."));
  const reads = worker.calls.length;
  const shown = (name: string) =>
    within(shows()!).getByRole("button", { name, pressed: true });
  shown("All");
  choose("Show", "Personas");
  shown("Personas");
  totals(40, 20, 6);
  assert.deepEqual(sources(), [
    "Persona Sample",
    "reflection",
    "consolidation",
    "Total",
  ]);
  assert.match(label(), /\b60 tokens\. Persona · Sample 60$/u);
  choose("Show", "Scopes");
  totals(20, 10, 3);
  // One row is its own total.
  assert.deepEqual(sources(), ["Scope Sample", "contents"]);
  assert.match(label(), /\b30 tokens\. Scope · Sample 30$/u);
  assert.equal(worker.calls.length, reads);
  assert.equal(personaCalls().length, 2);

  // One Scope is read alone, with no kinds to choose between.
  fireEvent.change(scopes(), { target: { value: scopeId } });
  await waitFor(() => totals(20, 10, 3));
  assert.equal(personaCalls().length, 2);
  assert.equal(shows(), null);
  assert.equal(screen.queryByText("reflection"), null);
  assert.deepEqual(sources(), ["contents"]);
  // Every source again keeps the kind that was chosen.
  fireEvent.change(scopes(), { target: { value: "" } });
  await waitFor(() => shown("Scopes"));
  assert.equal(personaCalls().length, 4);
  choose("Show", "All");
  totals(60, 30, 9);
});

void test("A period without usage says so and still charts its days", async () => {
  open(usageWorker(() => ({ items: [] })));
  await screen.findByText("No usage recorded in the last 30 days.");
  assert.equal(screen.queryByRole("table"), null);
  assert.equal(shows(), null);
  assert.equal(bars().length, 30);
  choose("Period", "7 days");
  await screen.findByText("No usage recorded in the last 7 days.");
});

void test("Persona interval retries keep their dates, missing IDs and Scope results when inventory fails", async () => {
  const worker = stub(({ operation, input }) => {
    if (operation === "admin.usage.intervals")
      return { items: [usageItem(scopeId, 29)] };
    if (operation === "admin.persona.inventory")
      return failure("INTERNAL", 500);
    if (operation !== "admin.persona.usage.intervals") return undefined;
    const bounds = input.bounds as string[];
    if (bounds.length > 16) return failure("PAYLOAD_TOO_LARGE", 500);
    const { scopeId: _ignored, ...item } = usageItem(scopeId, 14);
    return {
      items: [{ ...item, personaId: "mira", stage: "reflection" }],
      unavailablePersonaIds: ["broken"],
    };
  });
  open(worker);
  // Without the inventory a Persona shows its ID.
  await screen.findByRole("rowheader", { name: "Persona mira" });
  within(
    screen.getByText("Persona usage is incomplete").closest("p")!,
  ).getByText("The numbers leave out broken: its usage could not be read.");
  assert.equal(screen.queryByRole("alert"), null);
  totals(60, 30, 9);
  assert.equal(
    worker.calls.filter(
      (call) => call.operation === "admin.persona.usage.intervals",
    ).length,
    3,
  );
  assert.match(dayButton(15).getAttribute("aria-label")!, /30 tokens/u);
  assert.match(dayButton(0).getAttribute("aria-label")!, /60 tokens/u);
});

/** The interval of the day that many days ago, if the bounds reach it. */
const dayAt = (bounds: readonly string[], daysAgo: number) =>
  bounds.length - 2 - daysAgo;
const personaItem = (personaId: string, interval: number, stage: string) => {
  const { scopeId: _scope, ...item } = usageItem(scopeId, interval);
  return { ...item, personaId, stage };
};

void test("A chosen kind of source stays chosen in a period that has none of it", async () => {
  // The Scope's calls are ten days old; the Persona's are today's.
  open(
    stub(({ operation, input }) => {
      const bounds = input.bounds as string[];
      if (operation === "admin.usage.intervals")
        return {
          items:
            dayAt(bounds, 10) < 0
              ? []
              : [usageItem(scopeId, dayAt(bounds, 10))],
        };
      if (operation === "admin.persona.usage.intervals")
        return {
          items: [personaItem("mira", dayAt(bounds, 0), "reflection")],
          unavailablePersonaIds: [],
        };
      return undefined;
    }),
  );
  const shown = (name: string) =>
    within(shows()!).getByRole("button", { name, pressed: true });
  await screen.findByRole("rowheader", { name: "Persona mira" });
  totals(40, 20, 6);
  choose("Show", "Scopes");
  totals(20, 10, 3);

  // Seven days hold only the Persona: the Scopes' numbers are none, not
  // the Persona's, and the choice stays in view to take back.
  choose("Period", "7 days");
  await screen.findByText("No Scope usage recorded in the last 7 days.");
  shown("Scopes");
  totals(0, 0, 0);
  assert.equal(screen.queryByRole("table"), null);
  assert.equal(screen.queryByText("reflection"), null);
  assert.equal(bars().length, 7);
  assert.match(dayButton(0).getAttribute("aria-label")!, /\b0 tokens/u);
  refresh();
  await waitFor(() =>
    assert.equal(
      document.querySelector(".usage-view")?.getAttribute("aria-busy"),
      "false",
    ),
  );
  shown("Scopes");
  totals(0, 0, 0);
  // A period without tokens has no readout to show over its empty state.
  chart().getByText("No tokens in this period");
  fireEvent.focus(dayButton(0));
  assert.equal(chart().queryByText(dayLabel(0)), null);
  fireEvent.blur(dayButton(0));
  choose("Show", "Personas");
  totals(20, 10, 3);
  screen.getByRole("rowheader", { name: "Persona mira" });
  // With every source shown and one kind read, there is nothing to choose.
  choose("Show", "All");
  totals(20, 10, 3);
  assert.equal(shows(), null);
  choose("Period", "30 days");
  await waitFor(() => totals(40, 20, 6));
  shown("All");

  // The other way round: no Persona usage is not shown as the Scope's.
  choose("Show", "Personas");
  totals(20, 10, 3);
  choose("Period", "90 days");
  await waitFor(() => assert.equal(bars().length, 90));
  shown("Personas");
  totals(20, 10, 3);
});

void test("A Persona that half of a period could not read is left out of all of it", async () => {
  const [first] = dayStarts(new Date(), 30).map((start) => start.toISOString());
  const worker = stub(({ operation, input }) => {
    if (operation === "admin.usage.intervals")
      return { items: [usageItem(scopeId, 29)] };
    if (operation !== "admin.persona.usage.intervals") return undefined;
    const bounds = input.bounds as string[];
    if (bounds.length > 16) return failure("PAYLOAD_TOO_LARGE", 500);
    // The early half cannot read mira; the late half can.
    return bounds[0] === first
      ? {
          items: [personaItem("atlas", 0, "reflection")],
          unavailablePersonaIds: ["mira"],
        }
      : {
          items: [
            personaItem("mira", 14, "reflection"),
            personaItem("mira", 14, "consolidation"),
            personaItem("atlas", 14, "consolidation"),
          ],
          unavailablePersonaIds: [],
        };
  });
  open(worker);
  await screen.findByRole("rowheader", { name: "Persona atlas" });
  screen.getByText("The numbers leave out mira: its usage could not be read.");
  // What the notice leaves out is in no number, row or bar.
  assert.equal(screen.queryAllByRole("rowheader", { name: /mira/u }).length, 0);
  totals(60, 30, 9);
  assert.deepEqual(counts(/^Persona atlas /u), [
    "6",
    "0.2s",
    "40",
    "20",
    "8",
    "12",
  ]);
  assert.equal(counts(/^Total /u)[0], "9");
  assert.match(dayButton(0).getAttribute("aria-label")!, /\b60 tokens/u);
  assert.match(dayButton(29).getAttribute("aria-label")!, /\b30 tokens/u);
  choose("Group by", "Source");
  assert.deepEqual(
    within(chart().getByRole("list", { name: "Series" }))
      .getAllByRole("listitem")
      .map((item) => item.textContent),
    ["Persona · atlas", "Scope · Sample"],
  );
});

void test("Another Scope stops the reads of the one before, and no reply past the size limit is read again", async () => {
  let held = true;
  let trap = false;
  const worker = stub(({ operation, input }) => {
    if (operation === "admin.persona.usage.intervals")
      return held
        ? new Promise(() => undefined)
        : { items: [], unavailablePersonaIds: [] };
    if (operation === "admin.persona.inventory")
      return held ? new Promise(() => undefined) : { personas: [] };
    if (operation !== "admin.usage.intervals") return undefined;
    if (input.scopeId) return { items: [usageItem(otherScope, 29)] };
    if (held) return new Promise(() => undefined);
    if (trap) {
      // The Scope changes while the reply is on its way.
      fireEvent.change(scopes(), { target: { value: otherScope } });
      return failure("PAYLOAD_TOO_LARGE", 500);
    }
    return { items: [usageItem(scopeId, 29)] };
  });
  // Every read of the view goes out with the signal of its own round.
  const signals: [string, string | undefined, AbortSignal | undefined][] = [];
  const invoke = worker.api.invoke.bind(worker.api);
  worker.api.invoke = (method, params, options) => {
    if (/^admin\.(?:persona\.)?(?:usage\.intervals|inventory)$/u.test(method))
      signals.push([method, options?.scopeId, options?.signal]);
    return invoke(method, params, options);
  };
  const usageReads = () =>
    worker.calls.filter(
      ({ operation, scopeId: scope }) =>
        operation === "admin.usage.intervals" && !scope,
    ).length;
  open(worker);
  await screen.findByRole("option", { name: "global" });
  await waitFor(() => assert.equal(signals.length, 3));
  assert.deepEqual(signals.map(([method]) => method).sort(), [
    "admin.persona.inventory",
    "admin.persona.usage.intervals",
    "admin.usage.intervals",
  ]);
  assert.ok(signals.every(([, , signal]) => signal?.aborted === false));
  assert.equal(new Set(signals.map(([, , signal]) => signal)).size, 1);

  // None of the three has answered: all of them stop with the Scope.
  held = false;
  fireEvent.change(scopes(), { target: { value: otherScope } });
  assert.ok(signals.slice(0, 3).every(([, , signal]) => signal?.aborted));
  await waitFor(() => totals(20, 10, 3));
  assert.deepEqual(
    signals
      .slice(3)
      .map(([method, scope, signal]) => [method, scope, signal?.aborted]),
    [["admin.usage.intervals", otherScope, false]],
  );

  // A reply past the size limit that arrives after its round has stopped is
  // not read again in halves.
  fireEvent.change(scopes(), { target: { value: "" } });
  await screen.findByRole("rowheader", { name: "Scope Sample" });
  const before = usageReads();
  trap = true;
  refresh();
  await waitFor(() => {
    assert.equal(scopes().value, otherScope);
    totals(20, 10, 3);
    assert.equal(
      document.querySelector(".usage-view")?.getAttribute("aria-busy"),
      "false",
    );
  });
  assert.equal(usageReads(), before + 1);
  assert.equal(screen.queryByRole("alert"), null);
});

void test("Sources of one kind with the same name show their IDs in the table, the chart and the notice", async () => {
  const unnamed = [id(8), id(9)];
  open(
    stub(({ operation }) => {
      if (operation === "admin.usage.intervals")
        return {
          items: [scopeId, ...unnamed].map((scope) => usageItem(scope, 29)),
        };
      if (operation === "admin.persona.inventory")
        return {
          personas: ["p1", "p2", "p3"].map((personaId) => ({
            personaId,
            seedName: "Mira",
            icon: personaId === "p1" ? "cDE=" : null,
          })),
        };
      if (operation === "admin.persona.usage.intervals")
        return {
          items: ["p1", "p2"].map((personaId) =>
            personaItem(personaId, 29, "reflection"),
          ),
          unavailablePersonaIds: ["p3"],
        };
      return undefined;
    }),
  );
  const first = await screen.findByRole("rowheader", {
    name: "Persona Mira (p1)",
  });
  // A Persona's picture stands beside its name, and adds nothing to it.
  assert.equal(
    first.querySelector("img.persona-icon")?.getAttribute("src"),
    "data:image/png;base64,cDE=",
  );
  assert.equal(
    screen
      .getByRole("rowheader", { name: "Persona Mira (p2)" })
      .querySelector(".persona-icon"),
    null,
  );
  // Only a name that repeats within its kind gets the ID.
  assert.deepEqual(
    screen
      .getAllByRole("rowheader")
      .map((header) => header.textContent)
      .filter((name) => /^(?:Scope|Persona) /u.test(name)),
    [
      "Scope Sample",
      `Scope Unnamed Scope (${unnamed[0]})`,
      `Scope Unnamed Scope (${unnamed[1]})`,
      "Persona Mira (p1)",
      "Persona Mira (p2)",
    ],
  );
  screen.getByText(
    "The numbers leave out Mira (p3): its usage could not be read.",
  );
  choose("Group by", "Source");
  const series = [
    "Persona · Mira (p1)",
    "Persona · Mira (p2)",
    "Scope · Sample",
    `Scope · Unnamed Scope (${unnamed[0]})`,
    `Scope · Unnamed Scope (${unnamed[1]})`,
  ];
  assert.deepEqual(
    within(chart().getByRole("list", { name: "Series" }))
      .getAllByRole("listitem")
      .map((item) => item.textContent),
    series,
  );
  const label = dayButton(0).getAttribute("aria-label")!;
  for (const name of series) assert.ok(label.includes(`${name} 30`));
  // One kind at a time keeps the names it had beside the other.
  choose("Show", "Personas");
  screen.getByRole("rowheader", { name: "Persona Mira (p2)" });
});

void test("A notice names the first Personas it leaves out and counts the rest", async () => {
  open(
    stub(({ operation }) => {
      if (operation === "admin.usage.intervals")
        return { items: [usageItem(scopeId, 29)] };
      if (operation === "admin.persona.inventory")
        return { personas: [{ personaId: "p1", seedName: "Mira" }] };
      if (operation === "admin.persona.usage.intervals")
        return {
          items: [],
          unavailablePersonaIds: ["p1", "p2", "p3", "p4", "p5"],
        };
      return undefined;
    }),
  );
  const notice = await screen.findByText("Persona usage is incomplete");
  assert.equal(notice.closest("[role=status]")?.tagName, "P");
  screen.getByText(
    "The numbers leave out Mira, p2, p3 and 2 more: their usage could not be read.",
  );
  // The Scopes' numbers stay, and there are no Persona rows to choose.
  usageRow("gpt-6-luna", "3");
  assert.equal(shows(), null);
});

void test("Persona denials silently leave Scope usage, other errors warn and refresh clears the warning", async () => {
  let code = "INTERNAL";
  open(
    stub(({ operation }) => {
      if (operation === "admin.usage.intervals")
        return { items: [usageItem(scopeId, 29)] };
      if (operation.startsWith("admin.persona."))
        return failure(code, code === "INTERNAL" ? 500 : 403);
      return undefined;
    }),
  );
  const warning = /Persona usage is unavailable/u;
  await screen.findByText(warning);
  screen.getByText(
    "The numbers include only Scope usage. Refresh to try again.",
  );
  usageRow("gpt-6-luna", "3");
  for (code of ["SCOPE_DENIED", "PERMISSION_DENIED"]) {
    refresh();
    await waitFor(() => {
      assert.ok(!screen.queryByText(warning));
      assert.equal(
        screen
          .getByRole("table")
          .closest("[aria-busy]")
          ?.getAttribute("aria-busy"),
        "false",
      );
    });
    assert.equal(screen.queryByRole("alert"), null);
    assert.equal(shows(), null);
    usageRow("gpt-6-luna", "3");
  }
});
