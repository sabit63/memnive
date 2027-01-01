import { execFileSync } from "node:child_process";
import { posix, join } from "node:path";
import { fileURLToPath } from "node:url";

const manifest = fileURLToPath(
  new URL("./rust-syntax/Cargo.toml", import.meta.url),
);
const target = fileURLToPath(
  new URL("../../target/runtime-layers/", import.meta.url),
);
let parser;

function parseSources(sources) {
  if (!parser) {
    execFileSync("cargo", [
      "build",
      "--quiet",
      "--locked",
      "--manifest-path",
      manifest,
      "--target-dir",
      target,
    ]);
    parser = join(
      target,
      "debug",
      process.platform === "win32"
        ? "memnive-layer-syntax.exe"
        : "memnive-layer-syntax",
    );
  }
  return JSON.parse(
    execFileSync(parser, [], {
      input: JSON.stringify(Object.fromEntries(sources)),
      encoding: "utf8",
      maxBuffer: 64 * 1024 * 1024,
    }),
  );
}

function moduleName(file) {
  return [
    "crate",
    ...file
      .replace(/(?:^|\/)lib\.rs$|(?:\/mod)?\.rs$/u, "")
      .split("/")
      .filter(Boolean),
  ];
}

function absolute(path, scope) {
  if (path[0] === "crate") return path;
  const module = scope.filter((part) => !part.startsWith("@"));
  if (path[0] === "self") return [...module, ...path.slice(1)];
  let offset = 0;
  while (path[offset] === "super") {
    module.pop();
    offset++;
  }
  return [...module, ...path.slice(offset)];
}

function forbidden(path) {
  path = path.map((part) => part.replace(/\.rs$/u, ""));
  if (path.includes("presentation")) return "presentation";
  if (path.includes("mcp")) return "MCP contract or module";
  return undefined;
}

// Files outside the checked layer may re-export restricted names. Index them
// too, keeping imports inside a block scoped to that block's descendants.
const indices = new WeakMap();
function referenceIndex(sources) {
  if (indices.has(sources)) return indices.get(sources);
  const files = parseSources(sources);
  const aliases = new Map();
  const globs = new Map();
  function put(map, parts, target) {
    const key = parts.join("::");
    if (!map.has(key)) map.set(key, []);
    map.get(key).push(target);
  }
  for (const [file, groups] of Object.entries(files)) {
    for (const group of groups) {
      group.scope = [...moduleName(file), ...group.scope];
      for (const [path, alias] of group.imports) {
        const target = absolute(path, group.scope);
        if (alias === "*") put(globs, group.scope, target);
        else put(aliases, [...group.scope, alias], target);
      }
      for (const [name, literal] of group.modules) {
        if (!literal) continue;
        const filePath = posix.join(posix.dirname(file), literal);
        put(aliases, [...group.scope, name], moduleName(filePath));
      }
    }
  }
  const index = { files, aliases, globs };
  indices.set(sources, index);
  return index;
}

function layerViolations(sources, file, forbidden) {
  const { files, aliases, globs } = referenceIndex(sources);
  const violations = new Set();

  function resolve(path, seen, checkDirect) {
    const direct = checkDirect && forbidden(path);
    if (direct) return direct;
    for (let length = path.length; length > 0; length--) {
      const key = path.slice(0, length).join("::");
      for (const map of [aliases, globs]) {
        if (map === globs && length === path.length) continue;
        for (const target of map.get(key) ?? []) {
          // Track the actual import; a cycle may grow the path on each hop.
          if (seen.has(target)) continue;
          seen.add(target);
          const violation =
            forbidden(target) ||
            resolve([...target, ...path.slice(length)], seen, checkDirect);
          seen.delete(target);
          if (violation) return violation;
        }
      }
    }
  }

  function check(path, scope, isImport) {
    // An unqualified local (e.g. a variable named mcp) only establishes a
    // dependency if it resolves to an imported symbol.
    const checkDirect = isImport || path.length > 1;
    if (!["crate", "self", "super"].includes(path[0])) {
      while (scope.at(-1)?.startsWith("@")) {
        if (
          aliases.has([...scope, path[0]].join("::")) ||
          globs.has(scope.join("::"))
        ) {
          const violation = resolve(
            [...scope, ...path],
            new Set(),
            checkDirect,
          );
          if (violation) violations.add(violation);
        }
        scope = scope.slice(0, -1);
      }
    }
    const violation = resolve(absolute(path, scope), new Set(), checkDirect);
    if (violation) violations.add(violation);
  }

  for (const { scope, imports, paths, includes, modules } of files[file]) {
    for (const [path] of imports) check(path, scope, true);
    for (const path of paths) check(path, scope, false);
    for (const literal of [
      ...includes,
      ...modules.map(([, path]) => path).filter(Boolean),
    ]) {
      const violation = forbidden(literal.split(/[\\/]/u));
      if (violation) violations.add(violation);
    }
  }
  return [...violations];
}

export function workerLayerViolations(sources, file) {
  const violations = layerViolations(sources, file, forbidden);
  // This naming rule deliberately includes comments and literals.
  if (
    /\bmemory_(?:read|write|forget|admin|persona_context)\b/u.test(
      sources.get(file),
    )
  )
    violations.push("MCP tool name");
  return [...new Set(violations)];
}

export function moduleDependencyViolations(
  sources,
  file,
  modules,
  { includeMember = false } = {},
) {
  return layerViolations(sources, file, (path) => {
    const parts = path.map((part) => part.replace(/\.rs$/u, ""));
    const module = modules.find((name) =>
      path[0] === "crate" ? parts[1] === name : parts.includes(name),
    );
    if (module && includeMember && parts[0] === "crate" && parts.length > 2)
      return parts.slice(0, 3).join("::");
    return module && `crate::${module}`;
  });
}

// Cargo's two test targets declare their test files as external Rust modules.
export function declaredTestFiles(sources, target) {
  return referenceIndex(sources).files[target].flatMap(({ modules }) =>
    modules.map(([name, path]) => path ?? `${name}.rs`),
  );
}
