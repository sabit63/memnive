import assert from "node:assert/strict";
import { mkdir, readFile, readdir, rm, writeFile } from "node:fs/promises";
import { dirname, relative, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";
import Ajv2020 from "ajv/dist/2020.js";
import { z } from "zod";
import { contractRegistry } from "../contracts/dist/registry.js";

const root = fileURLToPath(new URL("../contracts/", import.meta.url));
const generated = resolve(root, "generated");
const mode = process.argv[2] ?? "check";
assert.ok(["generate", "check"].includes(mode));
const dialect = "https://json-schema.org/draft/2020-12/schema";
const ajv = new Ajv2020({
  allErrors: true,
  strict: true,
  allowUnionTypes: true,
  validateFormats: false,
});

function recursivelySort(value) {
  if (Array.isArray(value)) return value.map(recursivelySort);
  if (value === null || typeof value !== "object") return value;
  return Object.fromEntries(
    Object.keys(value)
      .sort()
      .map((key) => [key, recursivelySort(value[key])]),
  );
}

function assertClosedObjects(schema) {
  if (schema === null || typeof schema !== "object") return;
  if (schema.type === "object") {
    assert.ok(
      schema.additionalProperties === false ||
        (schema.additionalProperties !== null &&
          typeof schema.additionalProperties === "object"),
      "Contracts must reject unknown properties or define a typed map",
    );
  }
  for (const value of Object.values(schema)) assertClosedObjects(value);
}

// Zod emits chains of references for optional fields. Keep constraints and
// descriptions beside a reference intact, folding only pure local aliases.
function compactDefinitions(schema) {
  if (!schema.$defs) return;
  const defs = {};
  const refs = new Map();
  const aliases = new Map();
  for (const [name, value] of Object.entries(schema.$defs)) {
    const ref = "#/$defs/" + name;
    if (value.$ref && Object.keys(value).length === 1) {
      aliases.set(ref, value.$ref);
    } else {
      const key = "d" + refs.size;
      defs[key] = value;
      refs.set(ref, "#/$defs/" + key);
    }
  }
  schema.$defs = defs;
  function rewrite(node) {
    if (node === null || typeof node !== "object") return;
    if (typeof node.$ref === "string") {
      let ref = node.$ref;
      for (let depth = 0; aliases.has(ref); depth++) {
        assert.ok(depth < aliases.size, "Cyclic MCP schema alias");
        ref = aliases.get(ref);
      }
      node.$ref = refs.get(ref) ?? ref;
    }
    for (const child of Object.values(node)) rewrite(child);
  }
  rewrite(schema);
}

function schemaFor(source, shared = false) {
  const schema = z.toJSONSchema(source, {
    target: "draft-2020-12",
    unrepresentable: "throw",
    ...(shared ? { reused: "ref" } : {}),
  });
  // JSON Schema allows constraints beside $ref. AJV's strict type check also
  // needs the sibling's type even when the referenced definition declares it.
  function referenceConstraintTypes(node) {
    if (node === null || typeof node !== "object") return;
    if (node.$ref && node.type === undefined) {
      if (["minItems", "maxItems", "uniqueItems"].some((key) => key in node))
        node.type = "array";
      else if (["minLength", "maxLength", "pattern"].some((key) => key in node))
        node.type = "string";
      else if (["minimum", "maximum", "multipleOf"].some((key) => key in node))
        node.type = "number";
    }
    for (const child of Object.values(node)) referenceConstraintTypes(child);
  }
  if (shared) {
    compactDefinitions(schema);
    referenceConstraintTypes(schema);
  }
  assertClosedObjects(schema);
  ajv.compile(schema);
  return schema;
}

const artifacts = contractRegistry.map((entry) => {
  const $id = `urn:memnive:contract:${entry.family}:${entry.slug}:v1`;
  const shared =
    entry.kind === "operation" && entry.operationId.startsWith("mcp.memory-");
  let document;
  if (entry.kind === "operation") {
    document = {
      $schema: dialect,
      $id,
      kind: "operation",
      operationId: entry.operationId,
      inputSchema: schemaFor(entry.inputSchema, shared),
      outputSchema: schemaFor(entry.outputSchema, shared),
    };
    if (
      entry.operationId.endsWith(".list") &&
      entry.operationId !== "admin.config.list"
    ) {
      for (const key of ["limit", "cursor"])
        assert.ok(Object.hasOwn(document.inputSchema.properties, key));
      for (const key of ["items", "nextCursor"])
        assert.ok(Object.hasOwn(document.outputSchema.properties, key));
    }
  } else document = { ...schemaFor(entry.schema), $id };
  const suffix = entry.kind === "operation" ? "contract" : "schema";
  return {
    path: `${entry.family}/${entry.slug}.${suffix}.v1.json`,
    bytes: `${JSON.stringify(recursivelySort(document), null, 2)}\n`,
  };
});
assert.equal(
  new Set(artifacts.map(({ path }) => path)).size,
  artifacts.length,
  "Contract paths and IDs must be unique",
);

for (const entry of await readdir(resolve(root, "src"), {
  recursive: true,
  withFileTypes: true,
})) {
  if (!entry.isFile() || !entry.name.endsWith(".ts")) continue;
  const path = resolve(entry.parentPath, entry.name);
  const source = await readFile(path, "utf8");
  assert.doesNotMatch(
    source,
    /(?:from\s*|import\s*\(\s*)["']node:/u,
    `${path} imports a Node builtin`,
  );
  assert.doesNotMatch(
    source,
    /@memnive\/(?:core|runtime)/u,
    `${path} imports a higher workspace`,
  );
  assert.doesNotMatch(
    source,
    /z\.(?:coerce|preprocess)|\.(?:transform|refine|superRefine)\s*\(/u,
    `${path} uses a public-schema conversion or refinement`,
  );
}

if (mode === "generate") {
  await rm(generated, { recursive: true, force: true });
  for (const artifact of artifacts) {
    const path = resolve(generated, artifact.path);
    await mkdir(dirname(path), { recursive: true });
    await writeFile(path, artifact.bytes, "utf8");
  }
} else {
  const actual = (
    await readdir(generated, { recursive: true, withFileTypes: true })
  )
    .filter((entry) => entry.isFile())
    .map((entry) =>
      relative(generated, resolve(entry.parentPath, entry.name))
        .split(sep)
        .join("/"),
    );
  assert.deepEqual(actual.sort(), artifacts.map(({ path }) => path).sort());
  for (const artifact of artifacts) {
    assert.equal(
      await readFile(resolve(generated, artifact.path), "utf8"),
      artifact.bytes,
      `${artifact.path} is stale; run pnpm run contracts:generate`,
    );
  }
}
process.stdout.write(
  `contracts: ${mode}, ${artifacts.length} versioned artifacts compiled and matched\n`,
);
