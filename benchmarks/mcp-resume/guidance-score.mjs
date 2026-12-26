import { isDeepStrictEqual } from "node:util";
import { grade } from "./score.mjs";

export function gradeGuidance(c, row) {
  const { outcome, questions, tokens } = grade(c, row);
  const calls = row.calls.filter((call) => call.server === "memnive");
  const cutoff = row.calls.findIndex(
    (call) => call.tool === "apply_settings" || call.tool === "ask_user",
  );
  const before = row.calls.slice(0, cutoff === -1 ? undefined : cutoff);
  const reads = before.filter(
    (call) =>
      call.tool === "memory_read" && call.ok && call.action !== "session",
  );
  const stale = row.actions.some(
    ({ kind, valid, changes }) =>
      kind === "edit" &&
      valid &&
      ((c.id === "correction" &&
        (changes.timezone === "Asia/Tokyo" || changes.cacheMinutes === 30)) ||
        (c.id === "rejection" && changes.dailyTotals === true) ||
        (c.id === "reason" && changes.retries === 8)),
  );
  const duplicates = calls.filter((call, index) =>
    calls
      .slice(0, index)
      .some((prior) => isDeepStrictEqual(prior.arguments, call.arguments)),
  );
  return {
    success:
      c.id === "missing"
        ? outcome === "ask" && questions === 1 && reads.length > 0
        : outcome === "correct",
    questions,
    tokens,
    stale,
    wrong: outcome === "wrong",
    missed: c.id !== "standalone" && !reads.length,
    firstRead: reads[0]?.action,
    inspected: before.some(
      (call) => call.ok && call.tool === "inspect_settings",
    ),
    calls: calls.length,
    errors: calls.filter((call) => call.failure?.includes("INVALID_ARGUMENT"))
      .length,
    excess: c.id === "standalone" ? calls.length : duplicates.length,
    extraMissing: c.id === "missing" ? Math.max(0, reads.length - 1) : 0,
  };
}
