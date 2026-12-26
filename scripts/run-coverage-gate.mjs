import { spawnSync } from "node:child_process";
import { createRequire } from "node:module";
import {
  buildTestArguments,
  repositoryRoot,
  resolveTestFiles,
} from "./test-runner.mjs";

const profile = process.argv[2] ?? "dashboard";
if (profile !== "dashboard" && profile !== "all") {
  throw new Error(
    "Only Dashboard JavaScript coverage remains; backend tests run in Cargo.",
  );
}
const require = createRequire(import.meta.url);
const result = spawnSync(
  process.execPath,
  [
    require.resolve("c8/bin/c8.js"),
    "--all",
    "--src",
    "packages/dashboard/src",
    "--include",
    "packages/dashboard/src/**/*.{ts,tsx}",
    "--exclude",
    "packages/dashboard/src/*main.tsx",
    "--check-coverage",
    "--lines",
    "85",
    "--branches",
    "80",
    "--report-dir",
    "reports/coverage/dashboard",
    "--",
    process.execPath,
    ...buildTestArguments(resolveTestFiles("dashboard")),
  ],
  { cwd: repositoryRoot, stdio: "inherit" },
);
if (result.error) throw result.error;
process.exitCode = result.status ?? 1;
