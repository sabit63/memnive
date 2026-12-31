import { spawnSync } from "node:child_process";

const libThreads = process.platform === "win32" ? "2" : "4";
const steps = [
  [
    "test",
    "--locked",
    "--workspace",
    "--all-features",
    "--lib",
    "--",
    `--test-threads=${libThreads}`,
  ],
  [
    "test",
    "--locked",
    "--workspace",
    "--all-features",
    "--bins",
    "--test",
    "*",
    "--examples",
    "--",
    "--test-threads=1",
  ],
  [
    "test",
    "--locked",
    "--workspace",
    "--all-features",
    "--doc",
    "--",
    "--test-threads=1",
  ],
];

for (const args of steps) {
  const result = spawnSync("cargo", args, { stdio: "inherit" });
  if (result.error) throw result.error;
  if (result.status !== 0) process.exit(result.status ?? 1);
}
