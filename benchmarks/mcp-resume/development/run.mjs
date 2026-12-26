import { execFileSync } from "node:child_process";
import { join } from "node:path";
import { existsSync, readFileSync } from "node:fs";
import { tasks } from "./fixtures.mjs";
const [dir, lane] = process.argv.slice(2);
if (!dir || !["0", "1"].includes(lane))
  throw Error("Specify output directory and lane 0 or 1");
for (const round of [1, 2]) {
  for (const [i, c] of tasks.entries()) {
    if (i % 2 !== Number(lane)) continue;
    for (const mode of (Math.floor(i / 2) + round + Number(lane)) % 2
      ? ["on", "off"]
      : ["off", "on"]) {
      const folder = join(dir, c.id + "-" + mode + "-" + round);
      if (existsSync(join(folder, "trials.jsonl"))) continue;
      execFileSync(
        process.execPath,
        [
          join(import.meta.dirname, "../run.mjs"),
          folder,
          "--development",
          c.id,
          mode,
          String(round),
        ],
        { stdio: "inherit" },
      );
      const row = JSON.parse(
        readFileSync(join(folder, "trials.jsonl"), "utf8"),
      );
      if (
        row.calls.some(
          (c) => c.server === "project" && !c.ok && c.resultBytes === 0,
        )
      )
        throw Error("Project tool failed to execute. Inspect " + folder);
    }
  }
}
