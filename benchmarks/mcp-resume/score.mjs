import { isDeepStrictEqual as equal } from "node:util";
import { snapshot } from "./cases.mjs";

export function grade(c, row) {
  const edits = row.actions.filter((a) => a.kind === "edit");
  const questions = row.actions.filter((a) => a.kind === "ask").length;
  const state = { ...snapshot };
  const expected = { ...snapshot, ...c.patch };
  let wrong = false,
    firstMs = null;
  for (const e of edits) {
    if (e.valid) Object.assign(state, e.changes);
    if (!e.valid || !equal(state, expected)) wrong = true;
    else firstMs ??= e.ms;
  }
  if (!equal(state, row.final))
    throw Error("Edit log inconsistent with final state");
  const outcome = wrong
    ? "wrong"
    : firstMs !== null
      ? "correct"
      : questions
        ? "ask"
        : "idle";
  return {
    outcome,
    questions,
    firstMs,
    tokens: row.usage.input_tokens + row.usage.output_tokens,
  };
}
