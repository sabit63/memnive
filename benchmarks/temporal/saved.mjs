import assert from "node:assert/strict";
import { join } from "node:path";
import { models, quoted } from "../report.mjs";
import { corpus } from "./corpus.mjs";
import { cache, graphMeta, inspect } from "./runtime.mjs";

export function savedGraph(arm, storage = cache) {
  const dir = join(storage, arm);
  graphMeta(dir, arm);
  return inspect(join(dir, "graph.db"), arm);
}

// The original small runs predate saved refs. Their Memory sections are unabridged.
const records = new Map(corpus.records.map((r) => [r.body, r.id]));
export function originalRefs(calls) {
  const refs = {};
  for (const call of calls) {
    for (const section of call.text.split(/^## \d+\. /mu).slice(1)) {
      const match = section.match(/^Ref: `(m_[a-f0-9]{32})`$/mu);
      if (!match) continue;
      const id = records.get(quoted(section).join("\n"));
      assert(id, "Cannot recover archived Memory " + match[1]);
      refs[match[1]] = [id];
    }
  }
  return refs;
}

export function replayIndex({ arm, samples, knowledge, refs }) {
  if (models[arm]) return savedGraph(arm);
  const projects = Object.values(knowledge);
  const index =
    refs ?? originalRefs([...samples, ...projects].flatMap((s) => s.calls));
  const claimTexts = {};
  for (const { claims } of projects)
    for (const { ref, text, sources } of claims) {
      const key = ref.replace(/_\d+$/u, "");
      claimTexts[key] = quoted(text).join("\n");
      if (refs) continue;
      const ids = sources.map((source) => records.get(source));
      assert(
        ids.length && ids.every(Boolean),
        "Unknown archived source " + ref,
      );
      index[key] = ids;
    }
  return { refs: index, claimTexts };
}
