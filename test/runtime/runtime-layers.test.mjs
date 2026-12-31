import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { readdir, readFile } from "node:fs/promises";
import { test } from "node:test";
import {
  workerLayerViolations,
  moduleDependencyViolations,
} from "./runtime-layer-checks.mjs";

const sourceRoot = new URL("../../crates/memnive/src/", import.meta.url);

function rustSources(directory) {
  return sourceFiles(directory, ".rs");
}

async function sourceFiles(directory, extension) {
  const files = [];
  for (const entry of await readdir(directory, { withFileTypes: true })) {
    const url = new URL(
      entry.name + (entry.isDirectory() ? "/" : ""),
      directory,
    );
    if (entry.isDirectory()) files.push(...(await sourceFiles(url, extension)));
    else if (entry.name.endsWith(extension)) files.push(url);
  }
  return files;
}

const acyclicRules = [
  [/^worker(?:\/|\.rs$)/u, ["hook", "integration"]],
  [/^platform(?:\/|\.rs$)/u, ["integration"]],
  [/^(?:scope_host|history)(?:\/|\.rs$)/u, ["hook"]],
  [/^host(?:\/|\.rs$)/u, ["hook", "worker", "integration", "capture"]],
  [/^capture(?:\/|\.rs$)/u, ["worker"]],
  [
    /^ipc\/client\.rs$/u,
    ["worker", "platform", "keys", "providers", "worker_logs"],
  ],
  [/^ipc\//u, ["worker"]],
  [/^(?:api|providers)\//u, ["worker", "ipc"]],
  [/^presentation\//u, ["worker", "ipc", "providers", "platform", "keys"]],
  [/^release(?:\/|\.rs$)/u, ["host_setup"]],
];

// Keep remaining edges visible. Removing one requires deleting its entry.
const existingDependencies = new Map([
  // Capture reads WorkerSettings. Switch recovery also finishes backup journals.
  ["capture.rs", ["crate::worker::WorkerSettings"]],
  ["capture/persona.rs", ["crate::worker::WorkerSettings"]],
  ["capture/remote_persona.rs", ["crate::worker::WorkerSettings"]],
  [
    "capture/switch.rs",
    ["crate::worker::WorkerSettings", "crate::worker::recover_replacement"],
  ],
  ["capture/urgent.rs", ["crate::worker::WorkerSettings"]],
  // Legacy Codex settings, integration inventory and setup.
  ["platform/directories.rs", ["crate::integration::toml"]],
  ["worker/dispatcher/admin.rs", ["crate::integration::catalog"]],
  ["worker/relay/capture.rs", ["crate::integration::catalog"]],
  ["worker/dispatcher/setup.rs", ["crate::integration"]],
  ["worker/dispatcher/setup_tests.rs", ["crate::integration::test_support"]],
  // Tests exercise real Hook events.
  [
    "worker/dispatcher/persona/creation.rs",
    ["crate::hook::Host", "crate::hook::capture_event"],
  ],
  [
    "worker/dispatcher/persona_embedding_tests.rs",
    [
      "crate::hook::Host",
      "crate::hook::capture_event",
      "crate::hook::persona_context_limit",
    ],
  ],
  [
    "worker/dispatcher/persona_learning_tests.rs",
    ["crate::hook::Host", "crate::hook::capture_event"],
  ],
  [
    "worker/dispatcher/tests.rs",
    [
      "crate::hook::CaptureOutput",
      "crate::hook::Host",
      "crate::hook::NUDGE_MESSAGE",
      "crate::hook::capture_event",
    ],
  ],
  [
    "worker/relay/tests/capture.rs",
    ["crate::hook::Host", "crate::hook::capture_event"],
  ],
  [
    "worker/relay/tests/persona.rs",
    [
      "crate::hook::Host",
      "crate::hook::PERSONA_CONTEXT_TIMEOUT",
      "crate::hook::capture_event",
      "crate::hook::persona_context_limit",
    ],
  ],
]);

function acyclicViolations(sources, file) {
  const rule = acyclicRules.find(([pattern]) => pattern.test(file));
  return rule
    ? moduleDependencyViolations(sources, file, rule[1], {
        includeMember: true,
      })
    : [];
}

const sourcesOnDisk = runtimeSources();

test("lower modules introduce no new dependencies on their consumers", async () => {
  const sources = await sourcesOnDisk;
  for (const file of new Set([
    ...sources.keys(),
    ...existingDependencies.keys(),
  ])) {
    assert.ok(sources.has(file), file);
    const allowed = existingDependencies.get(file) ?? [];
    assert.deepEqual(acyclicViolations(sources, file).sort(), allowed, file);
  }
});

test("capture settings do not exempt other Worker helpers", () => {
  const file = "capture/remote_persona.rs";
  const sources = new Map([
    ["lib.rs", "pub use worker::WorkerSettings;"],
    [file, "use crate::{WorkerSettings, worker::persona_query};"],
  ]);
  assert.deepEqual(acyclicViolations(sources, file).sort(), [
    "crate::worker::WorkerSettings",
    "crate::worker::persona_query",
  ]);
});

test("an existing integration import does not exempt another member", () => {
  const file = "worker/dispatcher/admin.rs";
  const sources = new Map([[file, "use crate::integration::{catalog, run};"]]);
  assert.deepEqual(acyclicViolations(sources, file).sort(), [
    "crate::integration::catalog",
    "crate::integration::run",
  ]);
});

test("IPC client rejects Worker and local storage dependencies", () => {
  const file = "ipc/client.rs";
  for (const module of [
    "worker",
    "platform",
    "keys",
    "providers",
    "worker_logs",
  ]) {
    const sources = new Map([[file, `use crate::${module};`]]);
    assert.deepEqual(
      acyclicViolations(sources, file),
      [`crate::${module}`],
      file,
    );
  }
  const safe = new Map([[file, "use crate::provider_credentials;"]]);
  assert.deepEqual(acyclicViolations(safe, file), [], file);
});

test("memnive-protocol only declares protocol dependencies", () => {
  const metadata = JSON.parse(
    execFileSync("cargo", ["metadata", "--format-version", "1", "--no-deps"], {
      cwd: new URL("../../crates/memnive-protocol/", import.meta.url),
      encoding: "utf8",
    }),
  );
  const protocol = metadata.packages.find(
    ({ name }) => name === "memnive-protocol",
  );
  const allowed = new Set(["serde", "serde_json", "jsonschema"]);
  for (const { name, rename } of protocol.dependencies) {
    assert.ok(allowed.has(name), name);
    if (rename) assert.ok(allowed.has(rename), rename);
  }
});

test("release submodules resolve bare aliases and glob names after character literals", () => {
  const file = "release/nested/source.rs";
  const bridge = "pub use crate::host_setup::Setup as X;";
  for (const source of [
    "use crate::bridge; fn f() { bridge::X::new(); }",
    "use crate::bridge as b; fn f(_: b::X) {}",
    "use crate::bridge::*; fn f(_: X) {}",
    "use crate::bridge::*; fn f() { X::new(); }",
    `const QUOTE: char = '"'; fn f(_: crate::host_setup::Setup) {}`,
    "fn f() { use crate::bridge as b; assert!(b::X::ready()); }",
  ]) {
    const sources = new Map([
      ["bridge.rs", bridge],
      [file, source],
    ]);
    assert.deepEqual(
      acyclicViolations(sources, file),
      ["crate::host_setup::Setup"],
      source,
    );
  }
  const safe = `fn f() { use crate::bridge as b; }
    fn g() { let _ = r#"b::X '#[path = "host_setup.rs"]'"#; b::X::new(); }
    // include_str!("host_setup.rs")
  `;
  assert.deepEqual(
    acyclicViolations(
      new Map([
        ["bridge.rs", bridge],
        [file, safe],
      ]),
      file,
    ),
    [],
  );
});

test("acyclic module checks resolve root re-exports, use trees and relative paths", () => {
  const lib = "pub use worker::{Worker, WorkerConnection, WorkerResponse};";
  for (const [file, source, modules] of [
    ["ipc/fixture.rs", "use crate::worker::WorkerClient;", ["worker"]],
    ["ipc/fixture.rs", "use crate::{Result, worker};", ["worker"]],
    ["ipc/fixture.rs", "use crate::Worker;", ["worker"]],
    ["ipc/fixture.rs", "fn f(_: crate::WorkerResponse) {}", ["worker"]],
    ["api/memory.rs", "use super::super::worker::session::Access;", ["worker"]],
    [
      "providers/fixture.rs",
      "use crate::{error, worker::generation};",
      ["worker"],
    ],
    ["release.rs", "use crate::host_setup;", ["host_setup"]],
    ["release.rs", '#[path = "host_setup.rs"] mod setup;', ["host_setup"]],
  ]) {
    const sources = new Map([
      ["lib.rs", lib],
      [file, source],
    ]);
    assert.notDeepEqual(
      moduleDependencyViolations(sources, file, modules),
      [],
      source,
    );
  }
  for (const [file, source, modules] of [
    ["ipc/fixture.rs", "// forwards frames to the worker endpoint", ["worker"]],
    ["ipc/fixture.rs", "use crate::platform::WorkerLease;", ["worker"]],
    ["api/memory.rs", "use crate::error::DispatchError;", ["worker"]],
  ]) {
    const sources = new Map([
      ["lib.rs", lib],
      [file, source],
    ]);
    assert.deepEqual(
      moduleDependencyViolations(sources, file, modules),
      [],
      source,
    );
  }
});

test("Worker forgetting defines its own contract", async () => {
  const contract = await readFile(
    new URL("../../contracts/src/worker-memory-forget.ts", import.meta.url),
    "utf8",
  );
  assert.doesNotMatch(contract, /from\s+["'][^"']*(?:mcp|forgetting)\.js["']/u);
});

test("Worker layers cannot depend on presentation, MCP contracts or tool names", async () => {
  const sources = await sourcesOnDisk;
  for (const file of sources.keys()) {
    if (!/^worker(?:\/|\.rs$)/u.test(file)) continue;
    assert.deepEqual(workerLayerViolations(sources, file), [], file);
  }
});

test("Worker layer checks catch aliases, re-exports, use trees and source inclusion", () => {
  for (const source of [
    "use crate::presentation::mcp as display;",
    "pub use crate::presentation as display;",
    "use crate::{api::memory, presentation::{mcp as display}};",
    "use crate::mcp::contracts as validation;",
    "pub use crate::{mcp::{contracts as validation}};",
    "#[cfg(test)] mod tests { use crate::{presentation as display}; }",
    '#[path = "../mcp/contracts.rs"] mod validation;',
    '#[path = "../presentation/mcp/mod.rs"] mod display;',
    'const C: &str = include_str!("../../contracts/generated/mcp/memory-read.contract.v1.json");',
    'const C: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../contracts/generated/mcp/memory-admin.contract.v1.json"));',
    'include!("../mcp/contracts.rs");',
    "// memory_read memory_write memory_forget memory_admin",
    '#[cfg(test)] mod tests { const TOOL: &str = "memory_admin"; }',
  ]) {
    const sources = new Map([["worker/fixture.rs", source]]);
    assert.notDeepEqual(
      workerLayerViolations(sources, "worker/fixture.rs"),
      [],
      source,
    );
  }
  for (const exported of [
    "pub use crate::mcp::contracts as validation;",
    "pub use crate::{mcp::{contracts as validation}};",
    '#[path = "mcp/contracts.rs"] pub mod validation;',
    "pub use crate::mcp::*;",
  ]) {
    const sources = new Map([
      ["lib.rs", exported],
      ["worker/fixture.rs", "use crate::{validation as rules};"],
    ]);
    assert.notDeepEqual(
      workerLayerViolations(sources, "worker/fixture.rs"),
      [],
      exported,
    );
  }
  const sources = new Map([
    ["lib.rs", "pub use crate::bridge::display as formatter;"],
    ["bridge.rs", "pub use crate::presentation as display;"],
    ["worker.rs", "use crate::formatter as render;"],
  ]);
  assert.notDeepEqual(workerLayerViolations(sources, "worker.rs"), []);
  const nested = new Map([
    ["bridge.rs", "pub mod inner { pub use crate::mcp::contracts as rules; }"],
    ["worker.rs", "use crate::bridge::{inner::rules as validation};"],
  ]);
  assert.notDeepEqual(workerLayerViolations(nested, "worker.rs"), []);
  for (const source of [
    "use crate::representation::{Model as View};",
    "pub use crate::{representation, api::memory as rules};",
    '#[path = "representation.rs"] mod view;',
    'const C: &str = include_str!("representation.json");',
    "// representation and memory_reader are ordinary words",
  ])
    assert.deepEqual(
      workerLayerViolations(new Map([["worker.rs", source]]), "worker.rs"),
      [],
      source,
    );
});

async function runtimeSources() {
  return new Map(
    await Promise.all(
      (await rustSources(sourceRoot)).map(async (file) => [
        file.href.slice(sourceRoot.href.length),
        await readFile(file, "utf8"),
      ]),
    ),
  );
}

test("layer checks terminate on a same-named function import and cyclic aliases", () => {
  for (const check of [workerLayerViolations]) {
    const sources = new Map([
      ["lib.rs", "pub use crate::bridge::b as a;"],
      ["bridge.rs", "pub use crate::a as b;"],
      ["entry/mod.rs", "use contract::{Contract, contract};"],
      ["entry/contract.rs", "use crate::models::Value;"],
      ["worker.rs", "use crate::a;"],
    ]);
    assert.deepEqual(check(sources, "entry/contract.rs"), []);
    assert.deepEqual(check(sources, "worker.rs"), []);
  }
});
