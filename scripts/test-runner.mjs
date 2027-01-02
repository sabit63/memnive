import { spawn } from "node:child_process";
import { statSync } from "node:fs";
import { resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { testGroups } from "./test-groups.mjs";

export const repositoryRoot = resolve(
  fileURLToPath(new URL("..", import.meta.url)),
);

const TYPESCRIPT_TEST_PATTERN = /\.test\.(?:ts|tsx)$/u;

/**
 * Return test files in their first-seen order, without running a file twice.
 *
 * Keeping deduplication here lets `all` and direct group runs agree on the
 * invocation when a file belongs to more than one group.
 */
export function dedupeTestFiles(files) {
  return [...new Set(files)];
}

/**
 * Resolve a named group.  `all` is the historical union of every group.
 */
export function resolveTestFiles(group, groups = testGroups) {
  if (group === "all") {
    return dedupeTestFiles(Object.values(groups).flat());
  }
  if (group === "non-dashboard") {
    const dashboard = new Set(groups.dashboard);
    return resolveTestFiles("all", groups).filter(
      (file) => !dashboard.has(file),
    );
  }
  if (group === "windows-ci") {
    // Exclude only OS-independent groups; new tests default to running on Windows.
    const linuxOnly = new Set([
      ...groups.contracts,
      "benchmarks/report.test.mjs",
      "benchmarks/mcp-recall/report.test.mjs",
      "benchmarks/temporal/temporal.test.mjs",
      "test/runtime/runtime-layers.test.mjs",
    ]);
    return dedupeTestFiles([
      "test/dashboard/build.test.mjs",
      "test/dashboard/browser.test.mjs",
      ...resolveTestFiles("non-dashboard", groups).filter(
        (file) => !linuxOnly.has(file),
      ),
    ]);
  }
  const files = groups[group];
  return files === undefined ? undefined : dedupeTestFiles(files);
}

export function testEnvironment(group, env = process.env) {
  const result = { ...env };
  if (
    ["all", "non-dashboard", "runtime", "release", "windows-ci"].includes(group)
  ) {
    if (!result.MEMNIVE_RUST_TEST_BINARY) {
      result.MEMNIVE_RUST_TEST_BINARY = resolve(
        repositoryRoot,
        "target/debug",
        process.platform === "win32" ? "memnive.exe" : "memnive",
      );
    }
  }
  return result;
}

/**
 * Build the exact node test invocation used by run-test-group and the
 * coverage runner.  Additional arguments are placed after `--test` and
 * before file names, which lets Node consume options such as
 * `--test-name-pattern` without changing the existing file ordering.
 */
export function buildTestArguments(files, testArgs = []) {
  const uniqueFiles = dedupeTestFiles(files);
  for (const file of uniqueFiles) {
    if (
      !statSync(resolve(repositoryRoot, file), {
        throwIfNoEntry: false,
      })?.isFile()
    )
      throw new Error(`Registered test file is missing: ${file}`);
  }
  const requiresTypeScriptLoader = uniqueFiles.some((file) =>
    TYPESCRIPT_TEST_PATTERN.test(file),
  );

  return [
    ...(requiresTypeScriptLoader ? ["--import=tsx"] : []),
    "--test",
    // Windows ACL and process checks spawn PowerShell; CPU-count concurrency
    // overwhelms subprocess startup. Explicit testArgs can override this default.
    ...(process.platform === "win32" ? ["--test-concurrency=4"] : []),
    ...testArgs,
    ...uniqueFiles,
  ];
}

export function buildTestInvocation({
  files,
  testArgs = [],
  node = process.execPath,
} = {}) {
  if (!Array.isArray(files)) {
    throw new TypeError("files must be an array");
  }
  return {
    command: node,
    args: buildTestArguments(files, testArgs),
    cwd: repositoryRoot,
  };
}

/**
 * Spawn the Node test runner and resolve with the same status semantics as
 * the original run-test-group script: a signal is reported as status 1, and
 * an absent exit code is treated as failure.
 */
export function runTests({
  files,
  testArgs = [],
  env = process.env,
  stdio = "inherit",
} = {}) {
  const invocation = buildTestInvocation({ files, testArgs });
  return new Promise((resolveResult) => {
    const child = spawn(invocation.command, invocation.args, {
      cwd: invocation.cwd,
      env,
      stdio,
    });
    child.once("error", (error) => {
      resolveResult({ status: 1, signal: null, error });
    });
    child.once("exit", (code, signal) => {
      resolveResult({
        status: signal ? 1 : (code ?? 1),
        code,
        signal,
        error: undefined,
      });
    });
  });
}

export { TYPESCRIPT_TEST_PATTERN };
