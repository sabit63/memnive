import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { test } from "node:test";
import {
  buildTestArguments,
  resolveTestFiles,
} from "../../scripts/test-runner.mjs";
import { declaredTestFiles } from "./runtime-layer-checks.mjs";

test("all registered test files exist", () => {
  buildTestArguments(resolveTestFiles("all"));
});

test("a missing test file fails even alongside an existing file", () => {
  assert.throws(
    () =>
      buildTestArguments([
        "test/runtime/test-runner.test.mjs",
        "test/runtime/missing.test.mjs",
      ]),
    /Registered test file is missing: test\/runtime\/missing\.test\.mjs/u,
  );
});

test("only the release target registers cli_worker tests", async () => {
  const sources = new Map(
    await Promise.all(
      ["integration.rs", "release.rs"].map(async (target) => [
        target,
        await readFile(
          new URL(`../../crates/memnive/tests/${target}`, import.meta.url),
          "utf8",
        ),
      ]),
    ),
  );
  const owners = [...sources.keys()].filter((target) =>
    declaredTestFiles(sources, target).includes("cli_worker.rs"),
  );
  assert.deepEqual(owners, ["release.rs"]);
});
