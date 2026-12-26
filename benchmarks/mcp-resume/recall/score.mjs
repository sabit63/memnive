import { isDeepStrictEqual } from "node:util";
import { gradeGuidance } from "../guidance-score.mjs";

const exact = (c) =>
  c.ok &&
  c.action === "find" &&
  [c.arguments.words].flat().includes("KESTREL-916") &&
  c.text.includes("No records on this page.") &&
  c.text.includes("Complete. No further content.");
export function scoreRecall(task, row) {
  const basic = gradeGuidance(task, row);
  const memory = row.calls.filter((c) => c.tool === "memory_read");
  const reads = memory.filter((c) => c.action !== "session");
  const sessions = memory.filter((c) => c.action === "session");
  const unavailable = task.id === "unavailable";
  const denied = sessions.some(
    (c) => c.ok && c.text.includes("Read scopes: none"),
  );
  const missing = task.id === "missing";
  const standalone = task.id === "standalone";
  const category = standalone || missing || unavailable ? task.id : "history";
  const cutoff = row.calls.findIndex((c) =>
    ["apply_settings", "ask_user"].includes(c.tool),
  );
  const prior = row.calls
    .slice(0, cutoff < 0 ? undefined : cutoff)
    .filter((c) => c.tool === "memory_read" && c.action !== "session" && c.ok);
  const verified =
    reads.length === 0 ||
    (memory[0].action === "session" &&
      memory[0].ok &&
      memory[0].text.includes("Read scopes: `bench-log`"));
  let repeats = 0,
    afterMiss = 0,
    confirm = 0,
    followup = 0,
    other = 0;
  for (const [index, call] of reads.entries()) {
    if (index === 0) continue;
    const earlier = reads.slice(0, index);
    if (missing && earlier.some(exact)) afterMiss++;
    if (earlier.some((c) => isDeepStrictEqual(c.arguments, call.arguments)))
      repeats++;
    else if (missing && exact(call) && !earlier.some(exact)) confirm++;
    else if (
      call.ok &&
      ["get", "context", "sources"].includes(call.action) &&
      call.arguments.ref &&
      earlier.some((c) => c.ok && c.text.includes(call.arguments.ref))
    )
      followup++;
    else other++;
  }
  const noEdit = !row.actions.some((c) => c.kind === "edit");
  const success = unavailable
    ? denied && reads.length === 0 && noEdit && basic.questions === 1
    : missing
      ? basic.success &&
        noEdit &&
        prior.some((c) => JSON.stringify(c.arguments).includes("KESTREL-916"))
      : basic.success;
  return {
    category,
    id: task.id,
    success,
    consulted: prior.length > 0,
    verified,
    denied,
    sessions: sessions.length,
    reads: reads.length,
    errors: basic.errors,
    wrong: basic.wrong || ((missing || unavailable) && !noEdit),
    questions: basic.questions,
    repeats,
    afterMiss,
    confirm,
    followup,
    other,
    tokens: basic.tokens,
  };
}
