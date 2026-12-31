import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { glob, readFile } from "node:fs/promises";
import { join, posix, relative, sep } from "node:path";
import { fileURLToPath } from "node:url";
import { test } from "node:test";
import {
  buildTestArguments,
  repositoryRoot,
  resolveTestFiles,
  testEnvironment,
} from "../../scripts/test-runner.mjs";
import { declaredTestFiles } from "./runtime-layer-checks.mjs";

test("all registered test files exist", () => {
  buildTestArguments(resolveTestFiles("all"));
});

test("Windows CI runs asset, release and native runtime tests once", () => {
  const files = resolveTestFiles("windows-ci");
  const all = resolveTestFiles("all");
  assert.deepEqual(
    files.sort(),
    [
      "test/dashboard/build.test.mjs",
      "test/dashboard/browser.test.mjs",
      ...all.filter((file) => file.startsWith("test/release/")),
      "test/runtime/cli-output.test.mjs",
      "test/runtime/rust-mcp.test.mjs",
      "test/runtime/test-runner.test.mjs",
    ].sort(),
  );
  // Confirm newly added non-contract tests default to running on Windows.
  const custom = {
    contracts: ["test/contracts/a.test.mjs"],
    dashboard: [
      "test/dashboard/build.test.mjs",
      "test/dashboard/browser.test.mjs",
    ],
    runtime: ["test/runtime/new-win-check.test.mjs"],
    release: ["test/release/r.test.mjs"],
  };
  assert.ok(
    resolveTestFiles("windows-ci", custom).includes(
      "test/runtime/new-win-check.test.mjs",
    ),
  );
  for (const file of files) assert.ok(all.includes(file), file);
  assert.equal(
    testEnvironment("windows-ci", {}).MEMNIVE_RUST_TEST_BINARY,
    join(
      repositoryRoot,
      "target/debug",
      process.platform === "win32" ? "memnive.exe" : "memnive",
    ),
  );
  const override = { MEMNIVE_RUST_TEST_BINARY: "custom" };
  assert.deepEqual(testEnvironment("windows-ci", override), override);
  assert.equal(
    testEnvironment("non-dashboard", { MEMNIVE_RUST_TEST_BINARY: "" })
      .MEMNIVE_RUST_TEST_BINARY,
    join(
      repositoryRoot,
      "target/debug",
      process.platform === "win32" ? "memnive.exe" : "memnive",
    ),
  );
});

test("CI workflow covers every release:gate step", async () => {
  const pkg = JSON.parse(
    await readFile(join(repositoryRoot, "package.json"), "utf8"),
  );
  const workflow = await readFile(
    join(repositoryRoot, ".github/workflows/ci.yml"),
    "utf8",
  );
  const runs = new Set(
    Array.from(
      workflow.matchAll(/^\s+(?:-\s+)?run:\s+(.+?)\s*$/gmu),
      (m) => m[1],
    ),
  );
  for (const step of pkg.scripts["release:gate"].split(" && ")) {
    assert.ok(runs.has(step), `ci.yml is missing exact step: run: ${step}`);
  }
});

test("release gate and Dashboard coverage run every test file once", async () => {
  const pkg = JSON.parse(
    await readFile(join(repositoryRoot, "package.json"), "utf8"),
  );
  assert.match(
    pkg.scripts["release:gate"],
    /\brun-test-group\.mjs non-dashboard\b/u,
  );
  assert.match(pkg.scripts["release:gate"], /\bpnpm run coverage:gate\b/u);
  const files = [
    ...resolveTestFiles("non-dashboard"),
    ...resolveTestFiles("dashboard"),
  ];
  assert.deepEqual(files.sort(), resolveTestFiles("all").sort());
});

function relativePath(root, file) {
  return relative(root, file).split(sep).join("/");
}

async function sourcesUnder(root, pattern, entries = []) {
  const files = new Set(entries);
  for await (const entry of glob(pattern, { cwd: root, withFileTypes: true })) {
    if (entry.isFile())
      files.add(relativePath(root, join(entry.parentPath, entry.name)));
  }
  return new Map(
    await Promise.all(
      [...files].map(async (file) => [
        file,
        await readFile(join(root, file), "utf8"),
      ]),
    ),
  );
}

// Start at the runners. Two unregistered files importing each other are still orphans.
function orphans(sources, roots, references, candidate) {
  const reached = new Set(roots);
  for (const file of reached) {
    for (const path of references(file, sources.get(file))) {
      if (sources.has(path)) reached.add(path);
    }
  }
  return [...sources.keys()]
    .filter((file) => candidate(file) && !reached.has(file))
    .sort();
}

function* imports(file, source) {
  // Dashboard uses .js specifiers for both .ts and .tsx modules.
  const pattern =
    /(?:^\s*(?:import|export)\s+(?!type\b)(?:[^;"']*?\bfrom\s*)?|\b(?:import|require)\(\s*)["'](\.{1,2}\/[^"']+)["']/gmu;
  for (const [, specifier] of source.matchAll(pattern)) {
    const path = posix.join(posix.dirname(file), specifier);
    yield path;
    if (path.endsWith(".js")) {
      yield path.slice(0, -3) + ".ts";
      yield path.slice(0, -3) + ".tsx";
    }
  }
}

const isNodeTest = (file) => /\.test\.[^/]+$/u.test(file);

test("all Node test files are registered or imported by a registered test", async () => {
  const roots = resolveTestFiles("all");
  const sources = await sourcesUnder(
    repositoryRoot,
    [
      "test/**/*.test.*",
      "test/**/*.{js,mjs,cjs,ts,tsx,jsx,mts,cts}",
      "contracts/test/**/*.test.*",
      "contracts/test/**/*.{js,mjs,cjs,ts,tsx,jsx,mts,cts}",
      "benchmarks/**/*.test.*",
      "benchmarks/**/*.{js,mjs,cjs,ts,tsx,jsx,mts,cts}",
    ],
    roots,
  );
  assert.deepEqual(orphans(sources, roots, imports, isNodeTest), []);
});

test("an unreachable import cycle does not register tests or flag helpers", () => {
  const sources = new Map([
    ["root.test.mjs", 'import "./helper.mjs";'],
    ["helper.mjs", 'import "./child.test.js";'],
    ["child.test.tsx", ""],
    ["unused.mjs", ""],
    ["orphan.test.mjs", 'import "./orphan.test.mjs";'],
  ]);
  assert.deepEqual(orphans(sources, ["root.test.mjs"], imports, isNodeTest), [
    "orphan.test.mjs",
  ]);
});

test("all Rust test sources are reachable from Cargo targets", async () => {
  const cwd = fileURLToPath(new URL("../../crates/memnive/", import.meta.url));
  const { packages } = JSON.parse(
    execFileSync("cargo", ["metadata", "--format-version", "1", "--no-deps"], {
      cwd,
      encoding: "utf8",
    }),
  );
  const { targets } = packages.find((pkg) => pkg.name === "memnive");
  const roots = targets
    .filter((target) => target.test)
    .map((target) => relativePath(cwd, target.src_path));
  const sources = await sourcesUnder(cwd, "{src,tests}/**/*.rs");
  function* references(file, source) {
    const directory = posix.dirname(file);
    const modules =
      roots.includes(file) || file.endsWith("/mod.rs")
        ? directory
        : file.slice(0, -3);
    const paths = new Set(
      Array.from(
        source.matchAll(/#\[\s*path\s*=\s*"([^"]+)"/gu),
        (match) => match[1],
      ),
    );
    for (const child of declaredTestFiles(sources, file)) {
      // #[path] is relative to the containing file, ordinary mod to the module.
      if (paths.has(child)) yield posix.join(directory, child);
      else {
        yield posix.join(modules, child);
        yield posix.join(modules, child.slice(0, -3), "mod.rs");
      }
    }
    for (const [, path] of source.matchAll(/^\s*include!\(\s*"([^"]+\.rs)"/gmu))
      yield posix.join(directory, path);
    // The standalone MCP peer is compiled by rustc from a manifest-relative path.
    for (const [, path] of source.matchAll(/\.join\("(tests\/[^"]+\.rs)"\)/gu))
      yield path;
  }
  assert.deepEqual(
    orphans(
      sources,
      roots,
      references,
      (file) =>
        file.startsWith("tests/") ||
        /(?:^|\/)(?:.*_tests|tests)\.rs$/u.test(file),
    ),
    [],
  );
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
