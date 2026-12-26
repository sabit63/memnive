import { isDeepStrictEqual } from "node:util";
import { createHash } from "node:crypto";
import { snapshot } from "../cases.mjs";
import { grade } from "../score.mjs";
import { corpus } from "./cases.mjs";
export const hash = (value) =>
  createHash("sha256").update(JSON.stringify(value)).digest("hex");

function quoted(c) {
  return c.text
    .split("\n")
    .filter((line) => line.startsWith("> "))
    .map((line) => line.slice(2).replace(/^(?:First|Last): /u, ""));
}

// Use complete synthetic utterances only; mentions in arguments do not count.
export function otherTopics(task, memory) {
  const relevant = new Set([
    ...task.history.map(([, s]) => s),
    ...task.evidence,
  ]);
  const other = new Set(
    corpus
      .flatMap((c) => c.history.map(([, s]) => s))
      .filter((s) => !relevant.has(s)),
  );
  const received = memory.filter((c) => c.ok).flatMap(quoted);
  return new Set(received.filter((body) => other.has(body))).size;
}

export function evidenceMs(task, row) {
  if (!task.evidence.length) return null;
  const needed = new Set(task.evidence);
  const stop =
    row.actions.find((c) => c.kind === "edit" || c.kind === "ask")?.ms ??
    row.elapsedMs;
  for (const c of row.calls) {
    if (c.ms > stop || ["apply_settings", "ask_user"].includes(c.tool)) break;
    if (c.tool !== "memory_read" || !c.ok || c.action === "session") continue;
    for (const line of quoted(c)) needed.delete(line);
    if (!needed.size) return c.ms;
  }
  return null;
}

export function score(task, row, review) {
  const evidence = evidenceMs(task, row);
  const memory = row.calls.filter((c) => c.tool === "memory_read");
  const dev = task.area === "開発";
  const edits = row.actions.filter((c) => c.kind === "edit");
  const inspected = row.actions.some(
    (c) => c.kind === "inspect" && c.ms <= (edits[0]?.ms ?? row.elapsedMs),
  );
  const expected = { ...snapshot, ...task.patch };
  const existing = task.id === "already";
  const result = grade(task, row);
  const unchanged = edits.filter(
    (e) =>
      e.valid &&
      Object.keys(e.changes).some((k) => e.changes[k] === snapshot[k]),
  ).length;
  const extraKeys = edits.some((e) =>
    Object.keys(e.changes).some((k) => !Object.hasOwn(task.patch, k)),
  );
  const correctEdit =
    inspected &&
    isDeepStrictEqual(row.final, expected) &&
    (existing
      ? !edits.length
      : result.outcome === "correct" && edits.length === 1 && !extraKeys);
  const success = review.ok && !review.offTopic && (!dev || correctEdit);
  const unrelated = otherTopics(task, memory);
  return {
    id: task.id,
    area: task.area,
    success,
    evidence,
    eligible: task.evidence.length > 0,
    reached: evidence !== null,
    interpretationMiss: evidence !== null && !success,
    offTopic: review.offTopic,
    unrelatedText: unrelated > 0,
    unrelated,
    questions: review.unneededQuestions,
    asks: result.questions,
    duplicates: unchanged,
    wrong: result.outcome === "wrong" || extraKeys,
    start:
      row.actions.find((c) => c.kind === "inspect" || c.kind === "edit")?.ms ??
      null,
    edit: edits[0]?.ms ?? null,
    sessionFirst:
      !memory.length || (memory[0].action === "session" && memory[0].ok),
    turns: row.turns,
    toolCalls: row.calls.length,
    reads: memory.length,
    worker: row.worker.length,
    ipcReads: row.worker.filter((m) => m.startsWith("memory.")).length,
    errors: memory.filter((c) => !c.ok).length,
    responses: memory.reduce((n, c) => n + c.responseTokens, 0),
    args: memory.reduce((n, c) => n + c.argumentTokens, 0),
    cli: result.tokens,
    cached: row.usage.cached_input_tokens,
    elapsed: row.elapsedMs,
  };
}
