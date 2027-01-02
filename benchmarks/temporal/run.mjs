import assert from "node:assert/strict";
import { join } from "node:path";
import { readFileSync } from "node:fs";
import { dumpKnowledge } from "../run.mjs";
import { tokenCounter } from "../mcp-recall/report.mjs";
import { followUp, models, sha } from "../report.mjs";
import { arms, corpus, projects, usesVectors } from "./corpus.mjs";
import {
  binary,
  cache,
  parseOptions,
  results,
  runHome,
  save,
  version,
  withMcp,
  withGeneration,
} from "./runtime.mjs";
import { withVectors } from "./vectors.mjs";
import { graphDiagnostics, score, report } from "./report.mjs";

export function routes({ query, paraphrase, past, asOf }) {
  const search = { action: "search", query };
  const paths = {
    main: search,
    paraphrase: { ...search, query: paraphrase },
    timeline: { ...search, timeline: true },
    represented: {
      ...search,
      kinds: ["memory", "claim"],
      includeRepresented: true,
    },
  };
  if (past === "valid") paths.asOf = { ...search, validAt: asOf };
  if (past === "said") paths.asOf = { ...search, observedPeriod: { to: asOf } };
  return paths;
}

async function measure(home, arm, count) {
  const knowledge = {},
    samples = [];
  for (const project of projects)
    await withMcp(home, project, async ({ client, read, session }) => {
      const outside = projects.find((p) => p !== project);
      const rejection = await read(
        { action: "search", query: "案内", scopes: [outside] },
        true,
      );
      assert(
        rejection.isError && rejection.text.includes("Unknown Scope name"),
      );
      knowledge[project] = {
        session,
        rejection,
        ...(await dumpKnowledge(client)),
      };
      for (const task of corpus.tasks.filter((t) => t.project === project)) {
        for (const [route, args] of Object.entries(routes(task))) {
          const initial = await read(args);
          assert(
            initial.text.includes(
              "Semantic search: " +
                (usesVectors(arm) ? "available" : "disabled"),
            ),
            initial.text.slice(0, 300),
          );
          const calls = [initial];
          const next = route === "main" && followUp(initial.text);
          if (next) calls.push(await read(next));
          for (const call of calls) call.tokens = count(call.text);
          samples.push({ id: task.id, route, calls });
        }
      }
    });
  return { knowledge, samples };
}

export function scoreSamples(arm, embedding, samples, refs) {
  return samples.map(({ id, route, calls }) => {
    const task = corpus.tasks.find((t) => t.id === id);
    const { scenario, split, overlap, past } = task;
    return {
      id,
      route,
      arm,
      scenario,
      split,
      overlap,
      past,
      embedding,
      ...score(task, calls, refs, route === "timeline"),
    };
  });
}

export async function run(args, options = {}) {
  const {
    positionals: [mode, ...selected],
    consent,
    output = options.output,
    storage = options.storage ?? cache,
  } = parseOptions(args, "paid");
  const { file } = options;
  if (mode === "generate") {
    const [arm] = selected;
    assert(["luna", "haiku"].includes(arm) && consent && selected.length === 1);
    return withGeneration(
      arm,
      (v, generation) => runHome(arm, v, async () => {}, { generation }),
      { storage, output, file },
    );
  }
  assert(!consent && ["probe", "record", "replay"].includes(mode));
  const probe = mode === "probe";
  const requested = selected.length
    ? selected
    : probe
      ? arms.slice(0, 4)
      : arms;
  assert(
    requested.every((arm) => arms.includes(arm) && (!probe || !models[arm])),
  );
  const count = tokenCounter();
  const stamp = new Date().toISOString().replaceAll(":", "-");
  const dir = join(output ?? results, mode, stamp);
  assert.equal(new Set(requested).size, requested.length);
  const rows = [];
  const graphs = {};
  for (const arm of requested) {
    const graph = models[arm] ? { dir: join(storage, arm), arm } : null;
    const evaluate = (vectors) =>
      runHome(arm, vectors, (home) => measure(home, arm, count), { storage });
    const { result, refs, claimTexts, generationCalls } = usesVectors(arm)
      ? await withVectors(mode, evaluate, file, graph)
      : await evaluate(null);
    const embedding = usesVectors(arm) ? mode : "off";
    rows.push(...scoreSamples(arm, embedding, result.samples, refs));
    if (arm === "fixed" || graph)
      graphs[arm] = graphDiagnostics(refs, claimTexts);
    console.log(
      arm,
      result.samples.length,
      "samples",
      generationCalls,
      "generation calls",
    );
    if (!probe) {
      const dest =
        graph && !output ? join(graph.dir, "results", mode, stamp) : dir;
      save(join(dest, arm + ".json"), {
        ...version,
        binary: sha(readFileSync(binary)),
        arm,
        generationCalls,
        model: models[arm],
        embedding,
        refs: graph ? undefined : refs,
        ...result,
      });
    }
  }
  const summary = { ...report(rows), graphs };
  assert(rows.every((r) => r.foreign === 0));
  if (!probe) {
    save(join(dir, "report.json"), summary);
    console.log(dir);
  }
  console.log(rows.length, "samples", summary.pairs.length, "paired groups");
}
if (import.meta.main) await run(process.argv.slice(2));
