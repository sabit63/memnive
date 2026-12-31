// Benchmark-only stdio bridge. All arms run the same server on the same data.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { createInterface } from "node:readline";
import { once } from "node:events";

const period =
  'For when something was said, use observedPeriod on search/find, e.g. {"from":"2024-07-01T00:00:00Z","to":"2024-08-01T00:00:00Z"}. Use full RFC 3339 timestamps. knownAt is the recording cutoff. validPeriod is for Claim applicability.';
const choice =
  period +
  " Prefer observedPeriod for reliable time bounds or recurring topics with a known period. Otherwise, for approximate dates, prefer nearTime on search.";
export const variants = {
  period,
  near: period + " For approximate dates, prefer nearTime on search.",
  conditional:
    choice + " If a period filter misses relevant evidence, retry without it.",
  choice,
};

export function variantTools(tools, arm) {
  assert.ok(Object.hasOwn(variants, arm));
  const t = tools.find((t) => t.name === "memory_read");
  // Historical probes predate E. Strip the shipped E before replaying each arm.
  const stop = "Stop when answered.";
  const base = t?.description.replace(choice + " " + stop, stop);
  assert.ok(
    base?.includes("Use sources only for c_/t_ refs. " + stop),
    "Unexpected memory_read description",
  );
  assert.ok(
    !base.includes("observedPeriod on search/find"),
    "Unexpected time guidance",
  );
  return tools.map((tool) =>
    tool !== t
      ? tool
      : {
          ...t,
          description: base.replace(stop, variants[arm] + " " + stop),
        },
  );
}

// Insertions never see the agent's question, expected evidence or result content.
if (import.meta.main) {
  const [arm, command, ...args] = process.argv.slice(2);
  assert.ok(Object.hasOwn(variants, arm));
  const child = spawn(command, args, { stdio: ["pipe", "pipe", "inherit"] });
  const exit = once(child, "exit");
  process.stdin.pipe(child.stdin);
  const reader = createInterface({ input: child.stdout, crlfDelay: Infinity });
  for await (const line of reader) {
    const packet = JSON.parse(line);
    let output = line;
    if (Array.isArray(packet.result?.tools)) {
      packet.result.tools = variantTools(packet.result.tools, arm);
      output = JSON.stringify(packet);
    }
    if (!process.stdout.write(output + "\n"))
      await once(process.stdout, "drain");
  }
  process.stdin.unpipe(child.stdin);
  process.stdin.pause();
  const [code] = await exit;
  process.exitCode = code ?? 1;
}
