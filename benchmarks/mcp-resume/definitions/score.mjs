import { grade } from "../score.mjs";
export function gradeDefinition(task, row, cutoff) {
  const base = grade(task, row);
  const memory = row.calls.filter((c) => c.server === "memnive");
  const before = [];
  for (const c of row.calls) {
    if (["apply_settings", "ask_user"].includes(c.tool)) break;
    if (c.tool === "memory_read" && c.ok && c.action !== "session")
      before.push(c);
  }
  let evidence = true;
  if (task.id === "history") {
    evidence = before.some(
      (c) =>
        c.action === "search" &&
        Date.parse(c.arguments.knownAt) === Date.parse(cutoff) &&
        c.text.includes(task.history[0][1]) &&
        !c.text.includes(task.history[1][1]),
    );
  }
  if (["pages", "original"].includes(task.id)) {
    evidence = false;
    const body = task.history[0][1];
    let original = "",
      cursor = null;
    for (const c of before.filter((c) => c.action === "get")) {
      if (!c.arguments.cursor) {
        if (task.id === "pages" && c.arguments.charBudget !== 1400) continue;
        original = "";
      } else if (!cursor || c.arguments.cursor !== cursor) continue;
      original += [...c.text.matchAll(/^> (.*)$/gmu)].map((m) => m[1]).join("");
      const next = c.text.match(/^\x60{3}json\n(.+)\n\x60{3}$/mu)?.[1];
      cursor = next ? JSON.parse(next).arguments.cursor : null;
      if (
        !cursor &&
        original === body &&
        (task.id !== "pages" || c.arguments.cursor) &&
        c.text.includes("Complete. No further content.")
      )
        evidence = true;
    }
  }
  const help = memory.filter((c) => c.tool === "memory_help");
  const reads = memory.filter((c) => c.tool === "memory_read");
  const cost = (items) => items.reduce((n, c) => n + c.responseTokens, 0);
  return {
    success: base.outcome === "correct" && evidence,
    outcome: base.outcome,
    evidence,
    tokens: base.tokens,
    errors: memory.filter((c) => c.failure?.includes("INVALID_ARGUMENT"))
      .length,
    calls: memory.length,
    extra: Math.max(0, reads.filter((c) => c.action !== "session").length - 1),
    help: help.length,
    explanation: cost(help),
    response: cost(reads),
    questions: base.questions,
  };
}
