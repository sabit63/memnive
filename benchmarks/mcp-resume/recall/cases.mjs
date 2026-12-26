import { guidanceCases } from "../guidance-cases.mjs";

export function recallTasks(mode) {
  if (mode === "mcp")
    return guidanceCases.filter((c) =>
      ["standalone", "missing", "identifier"].includes(c.id),
    );
  if (mode !== "installed") throw Error("Unknown exposure");
  const resume = guidanceCases.find((c) => c.id === "resume");
  return [...guidanceCases, { ...resume, id: "unavailable", patch: {} }];
}
