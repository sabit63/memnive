import assert from "node:assert/strict";
import { execFile, execFileSync } from "node:child_process";
import { parseArgs, promisify } from "node:util";
import { setTimeout as delay } from "node:timers/promises";
import {
  constants,
  copyFileSync,
  cpSync,
  existsSync,
  renameSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  writeFileSync,
  rmSync,
} from "node:fs";
import { join, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";
import { idle } from "../run.mjs";
import { models, sha } from "../report.mjs";
import {
  arms,
  corpus,
  digest,
  input,
  projects,
  scopes,
  usesVectors,
} from "./corpus.mjs";
import { provider, withVectors } from "./vectors.mjs";

const execute = promisify(execFile);
const small = { records: corpus.records, projects, digest, input };
export const root = resolve(import.meta.dirname, "..", "..");
const debug = join(root, "target", "temporal-bench", "debug");
const exe = process.platform === "win32" ? ".exe" : "";
export const binary = join(debug, "memnive" + exe);
export const seed = join(debug, "examples", "temporal" + exe);
export const cache = join(root, "target", "temporal-db");
export const results = join(import.meta.dirname, "results");
export function parseOptions(args, consent) {
  const { positionals, values } = parseArgs({
    args,
    allowPositionals: true,
    options: {
      output: { type: "string" },
      storage: { type: "string" },
      [consent]: { type: "boolean", default: false },
    },
  });
  assert(values.output !== "" && values.storage !== "", "Expected a directory");
  return {
    positionals,
    consent: values[consent],
    output: values.output && resolve(values.output),
    // The seed process restores the graph from a temporary working directory.
    storage: values.storage && resolve(values.storage),
  };
}
export const load = (path) => JSON.parse(readFileSync(path, "utf8"));
export function save(path, value) {
  mkdirSync(resolve(path, ".."), { recursive: true });
  writeFileSync(path, JSON.stringify(value, null, 2) + "\n", { flag: "wx" });
}
export const version = {
  digest,
  core: readFileSync(join(root, "Cargo.toml"), "utf8").match(
    /memnive-core.*rev = "(\w+)"/u,
  )[1],
  node: process.version,
  provider,
};
const keys = { luna: "OPENAI_API_KEY", haiku: "ANTHROPIC_API_KEY" };
export const argsFor = (home, project) => [
  "serve",
  "--home",
  home,
  "--no-persona",
  "--read-scopes",
  scopes(project).join(","),
  "--session",
  "evaluation",
];
export const localEnv = (home) => ({
  HOME: home,
  USERPROFILE: home,
  PATH: home,
  TMPDIR: home,
  MEMNIVE_NO_CAPTURE: "1",
});
export async function withMcp(home, project, fn) {
  const client = new Client({ name: "temporal", version: "1" });
  try {
    await client.connect(
      new StdioClientTransport({
        command: binary,
        args: argsFor(home, project),
        cwd: home,
        env: localEnv(home),
      }),
    );
    const read = async (args, allowError = false) => {
      const start = performance.now();
      const response = await client.callTool({
        name: "memory_read",
        arguments: args,
      });
      const ms = performance.now() - start;
      const text = response.content.map((c) => c.text).join("\n");
      if (!allowError) assert(!response.isError, text);
      return { args, text, ms, isError: !!response.isError };
    };
    const session = await read({ action: "session" });
    const names = session.text
      .match(/^Read scopes: (.+)$/mu)?.[1]
      .replaceAll("`", "")
      .split(", ");
    assert.deepEqual(names?.sort(), scopes(project).sort(), session.text);
    assert.match(session.text, /Read only: true/u);
    return await fn({ client, read, session });
  } finally {
    await client.close();
  }
}

const stages = ["plan", "contents", "entity"];
const markedFailures = [
  "INVALID_RESPONSE",
  "INPUT_TOO_LARGE",
  "INPUT_REJECTED",
];
function readUsage(db) {
  return db
    .prepare(
      "SELECT name,stage,model_id model,result,count(*) calls,sum(input_tokens) input,sum(output_tokens) output,sum(cached_input_tokens) cached,sum(reasoning_output_tokens) reasoning,sum(duration_ms) ms FROM llm_usage JOIN scope USING(scope_id) GROUP BY name,stage,model_id,result ORDER BY name,stage,model_id,result",
    )
    .all()
    .map((row) => ({ ...row }));
}
function byStage(usage) {
  return Object.fromEntries(
    stages.map((stage) => [stage, usage.filter((r) => r.stage === stage)]),
  );
}

export function inspect(path, arm, { records: source, projects } = small) {
  const db = new DatabaseSync(path, { readOnly: true });
  try {
    const all = (sql) =>
      db
        .prepare(sql)
        .all()
        .map((row) => ({ ...row }));
    const rows = all(
      "SELECT lower(hex(input_id)) id, body, name scope, occurred_at at, saved_at saved FROM memory_input JOIN scope USING(scope_id)",
    );
    const records = new Map(source.map((r) => [r.body, r]));
    const refs = {};
    assert.equal(
      rows.length,
      source.filter((r) => r.log || arm !== "B").length,
    );
    for (const row of rows) {
      const r = records.get(row.body);
      assert(
        r &&
          row.scope === scopes(r.project)[Number(r.log)] &&
          row.at === r.at &&
          row.saved > r.at,
      );
      refs["m_" + row.id] = [r.id];
    }
    const logDerived = all(
      "SELECT s.name FROM extraction_done d JOIN memory_input m ON m.row_id=d.input_row_id JOIN scope s ON m.scope_id=s.scope_id WHERE s.name LIKE '%-log'",
    );
    assert.equal(logDerived.length, 0);
    const claims =
      all(`SELECT lower(hex(c.claim_id)) id, c.text, c.position, c.known_from recorded, m.body, m.saved_at saved,
 s.name scope,m.scope_id=c.scope_id sameScope FROM claim c JOIN claim_evidence ce ON ce.claim_row_id=c.row_id
 JOIN memory_input m ON m.row_id=ce.input_row_id JOIN scope s ON s.scope_id=c.scope_id`);
    const claimTexts = {};
    for (const c of claims) {
      assert(c.sameScope && projects.includes(c.scope), "Log-derived Claim");
      claimTexts["c_" + c.id] = c.text;
      (refs["c_" + c.id] ??= []).push(records.get(c.body).id);
    }
    for (const kind of ["topic", "entity"]) {
      const table = kind === "topic" ? "topic_member" : "entity_claim";
      for (const { id, claim } of all(
        `SELECT lower(hex(k.${kind}_id)) id,lower(hex(c.claim_id)) claim FROM ${kind} k JOIN ${table} l ON k.row_id=l.${kind}_row_id JOIN claim c ON c.row_id=l.claim_row_id`,
      ))
        (refs[kind[0] + "_" + id] ??= []).push(...refs["c_" + claim]);
    }
    if (arm === "fixed") {
      const expected = source.flatMap((r) =>
        r.claims.map((c) => ({ ...c, body: r.body, project: r.project })),
      );
      assert.equal(expected.length, claims.length);
      const links = all(
        `SELECT c.text,e.name,ec.is_target target,p.profile_row_id profile FROM entity_claim ec JOIN claim c ON c.row_id=ec.claim_row_id JOIN entity e ON e.row_id=ec.entity_row_id JOIN entity_profile_member p ON p.entity_row_id=e.row_id WHERE p.known_to IS NULL`,
      );
      const times = all(
        "SELECT c.text,t.axis,t.value,t.kind,t.resolved_at resolved FROM claim c JOIN claim_time t ON c.row_id=t.claim_row_id",
      );
      const profiles = new Map();
      for (const e of expected) {
        const c = claims.find((x) => x.text === e.text && x.body === e.body);
        assert(c && c.position === e.position && c.recorded >= c.saved);
        const related = links.filter((x) => x.text === c.text);
        assert.equal(related.length, 2);
        assert.equal(related.find((x) => !x.target).name, e.related);
        const target = related.find((x) => x.target);
        assert.equal(target.name, e.target);
        const key = e.project + "/" + e.profile;
        if (!profiles.has(key)) profiles.set(key, target.profile);
        assert.equal(profiles.get(key), target.profile);
        for (const [axis, value] of [
          ["valid_from", e.from],
          ["valid_to", e.to],
        ]) {
          const t = times.find((x) => x.text === c.text && x.axis === axis);
          assert.equal(t.kind, value ? "absolute" : "unbounded");
          assert.equal(t.value, value);
          assert.equal(t.resolved, value ? Date.parse(value) : null);
        }
      }
      assert.equal(profiles.size, new Set(profiles.values()).size);
    } else if (!models[arm]) assert.equal(claims.length, 0);
    for (const table of [
      "vector_failure",
      "claim_vector_failure",
      "entity_vector_failure",
    ])
      assert.equal(all("SELECT count(*) n FROM " + table)[0].n, 0, table);
    const usage = readUsage(db);
    assert(
      usage.every((u) => projects.includes(u.name) && u.model === models[arm]),
    );
    const prompts = all(
      "SELECT stage,hex(prompt_fingerprint) fingerprint,hex(generator_id) generator FROM llm_origin UNION SELECT stage,hex(prompt_fingerprint),hex(generator_id) FROM llm_request",
    );
    const failures = all(
      "SELECT stage, reason, count(*) count FROM llm_failure GROUP BY stage, reason ORDER BY stage, reason",
    );
    return {
      refs,
      claimTexts,
      usage,
      prompts,
      failures,
      claims: Object.keys(claimTexts).length,
    };
  } finally {
    db.close();
  }
}

const stallMs = 10 * 60_000;
export function progressMonitor() {
  let lastChange;
  const minimum = {},
    maximum = {};
  return ({ pending, completed }, now = performance.now()) => {
    lastChange ??= now;
    for (const [key, count] of Object.entries(pending)) {
      minimum[key] ??= count;
      if (count < minimum[key]) {
        minimum[key] = count;
        lastChange = now;
      }
    }
    for (const [key, count] of Object.entries(completed)) {
      maximum[key] ??= count;
      if (count > maximum[key]) {
        maximum[key] = count;
        lastChange = now;
      }
    }
    assert(now - lastChange < stallMs, "Indexing stalled for 10 minutes");
  };
}

// Work status caps each queue at 100. Count persisted work even while it stays capped.
function completedWork(db) {
  return db
    .prepare(
      `SELECT
    (SELECT count(*) FROM extraction_done) memories,
    (SELECT count(*) FROM llm_failure) failures,
    (SELECT count(*) FROM extraction_chunk WHERE status='done') chunks,
    (SELECT count(*) FROM entity_candidate WHERE compared_mark IS NOT NULL) comparisons,
    (SELECT count(*) FROM entity_profile_member) memberships,
    (SELECT count(*) FROM memory_vector) memoryVectors,
    (SELECT count(*) FROM claim_vector) claimVectors,
    (SELECT count(*) FROM entity_vector) entityVectors`,
    )
    .get();
}

function logProgress(queues, usage) {
  const stamp = new Date().toISOString();
  for (const [name, items] of Object.entries(queues)) {
    const work = items.map(
      ({ kind, stage, subject, pending, running }) =>
        `${kind}.${stage ?? subject}=${pending.count}${pending.more ? "+" : ""}/${Number(running)}`,
    );
    console.error(stamp, name, "pending/running", work.join(" "));
  }
  for (const [stage, rows] of Object.entries(byStage(usage))) {
    const sum = (key) =>
      rows.some((r) => r[key] === null)
        ? "?"
        : rows.reduce((n, r) => n + r[key], 0);
    console.error(
      stamp,
      stage,
      `calls=${sum("calls")} input=${sum("input")} output=${sum("output")} cached=${sum("cached")} reasoning=${sum("reasoning")}`,
    );
  }
}

export async function configure(
  cli,
  endpoint,
  generate,
  check,
  db,
  projects = small.projects,
) {
  await cli("config", "set", "queryVectorCache", "false", "--yes");
  await cli("config", "set", "waitHours", "0", "--yes");
  await cli(
    "provider",
    "add",
    "--vector",
    "--provider-id",
    "embedding",
    "--endpoint",
    endpoint,
    "--model-id",
    provider.model,
    "--dimensions",
    String(provider.dimensions),
    "--max-chars",
    String(provider.maxChars),
    "--min-similarity",
    String(provider.minSimilarity),
    "--entity-min-similarity",
    String(provider.entityMinSimilarity),
    "--yes",
  );
  if (generate)
    await cli(
      "provider",
      "add",
      "--generation",
      "--provider-id",
      generate,
      "--model",
      models[generate],
      "--yes",
    );
  await cli(
    "provider",
    "select",
    "--vector",
    "embedding",
    ...(generate ? ["--generation", generate] : []),
    "--yes",
  );
  assert.equal((await cli("provider", "test", "embedding")).status, "passed");
  const { items } = await cli("admin", "scope", "ls");
  assert.deepEqual(
    items.map((s) => s.name).sort(),
    projects.flatMap(scopes).sort(),
  );
  for (const { scopeId, logOf } of items)
    await cli(
      "admin",
      "scope",
      "update",
      "--input",
      JSON.stringify({
        scopeId,
        allowGeneration: Boolean(generate && !logOf),
        allowEmbedding: true,
      }),
      "--yes",
    );
  const monitor = progressMonitor();
  let nextLog = 0;
  let stable = 0;
  while (stable < 2) {
    check();
    const queues = {},
      pending = {};
    let ready = true;
    for (const { name, logOf } of items) {
      const status = await cli("admin", "work", "status", "--scope", name);
      queues[name] = status.items;
      for (const item of status.items)
        pending[[name, item.kind, item.stage ?? item.subject].join("/")] =
          item.pending.count;
      const generating = generate && !logOf;
      if (
        !idle(
          status.items,
          generating ? ["llm", "vector"] : ["vector"],
          generating ? markedFailures : [],
        )
      )
        ready = false;
    }
    if (generate && db && performance.now() >= nextLog) {
      logProgress(queues, readUsage(db));
      nextLog = performance.now() + 30_000;
    }
    monitor({ pending, completed: db ? completedWork(db) : {} });
    stable = ready ? stable + 1 : 0;
    if (stable < 2) await delay(500);
  }
}

export function graphMeta(dir, arm) {
  const backup = join(dir, "graph.db");
  const meta = load(join(dir, "meta.json"));
  assert.equal(meta.digest, digest);
  assert.deepEqual(meta.provider, provider);
  assert.equal(meta.model, models[arm]);
  assert.equal(sha(readFileSync(backup)), meta.dbHash);
  return meta;
}

export async function runHome(
  arm,
  vectors,
  fn,
  { generation, storage = cache } = {},
) {
  assert(arms.includes(arm));
  const generate = Boolean(generation);
  const dataset = generation?.dataset ?? small;
  const home = generation?.home ?? mkdtempSync(join(root, ".t"));
  const db = join(home, ".memnive", "data", "memory.sqlite3");
  const config = join(home, ".memnive", "config.json");
  const env = localEnv(home);
  const opts = {
    env,
    cwd: home,
    timeout: 120000,
    encoding: "utf8",
    maxBuffer: 16 * 1024 * 1024,
  };
  const cli = async (...args) => {
    if (args[0] !== "worker") generation?.signal.throwIfAborted();
    const { stdout } = await execute(
      binary,
      [...args, "--json", "--home", home],
      opts,
    );
    return JSON.parse(stdout).data;
  };
  const dir = generation?.dir ?? join(storage, arm);
  const backup = join(dir, "graph.db");
  try {
    if (models[arm] && !generate) {
      const meta = graphMeta(dir, arm);
      execFileSync(seed, ["restore", backup], opts);
      writeFileSync(config, JSON.stringify(meta.config), {
        mode: 0o600,
        flag: "wx",
      });
    } else {
      execFileSync(seed, [], {
        ...opts,
        input: JSON.stringify(dataset.input(arm)),
      });
    }
    const initial = inspect(db, arm, dataset);
    const pristine = load(config);
    if (generate) {
      assert(
        keys[arm] && process.env[keys[arm]],
        "Missing generation credential",
      );
      env[keys[arm]] = process.env[keys[arm]];
    }
    let result;
    try {
      if (usesVectors(arm)) {
        using stats = new DatabaseSync(db, { readOnly: true, timeout: 5000 });
        await configure(
          cli,
          vectors.endpoint,
          generate ? arm : null,
          vectors.check,
          stats,
          dataset.projects,
        );
      }
      const { items } = await cli("admin", "scope", "ls");
      for (const project of dataset.projects)
        for (const name of scopes(project)) {
          const scope = items.find((x) => x.name === name);
          assert.equal(scope.allowGeneration, generate && name === project);
          assert.equal(scope.allowEmbedding, usesVectors(arm));
        }
      result = await fn(home, initial.refs);
      vectors?.check();
    } finally {
      const { state } = await cli("worker", "stop", "--yes");
      // The stop reply can precede release of the Worker lease.
      if (state !== "stopped")
        assert.equal((await cli("worker", "status")).state, "stopped");
    }
    const final = inspect(db, arm, dataset);
    if (generate) {
      assert(final.claims > 0 && final.usage.length > 0, "Empty generation");
      execFileSync(seed, ["backup", backup], opts);
      const memories = dataset.records.filter((r) => !r.log);
      const meta = {
        ...version,
        digest: dataset.digest,
        model: models[arm],
        binary: sha(readFileSync(binary)),
        dbHash: sha(readFileSync(backup)),
        config: pristine,
        memories: memories.length,
        characters: memories.reduce((n, r) => n + [...r.body].length, 0),
        prompts: final.prompts,
        failures: final.failures,
        usage: byStage(final.usage),
        density: dataset.density?.(backup),
      };
      save(join(dir, "meta.json"), meta);
    } else
      assert.deepEqual(
        final.usage,
        initial.usage,
        "Unexpected generation during reuse",
      );
    return {
      result,
      refs: final.refs,
      claimTexts: final.claimTexts,
      generationCalls: generate
        ? final.usage.reduce((n, u) => n + u.calls, 0)
        : 0,
    };
  } finally {
    if (!generate)
      rmSync(home, {
        recursive: true,
        force: true,
        maxRetries: 5,
        retryDelay: 200,
      });
  }
}

function movePath(source, target) {
  try {
    renameSync(source, target);
  } catch (error) {
    if (error?.code !== "EXDEV") throw error;
    cpSync(source, target, {
      recursive: true,
      errorOnExist: true,
      force: false,
    });
    rmSync(source, { recursive: true, force: true });
  }
}

function retainFailure(home, storage, arm) {
  const failed = mkdtempSync(join(storage, "failed-" + arm + "-"));
  console.error("Generation failed. Diagnostics:", failed);
  for (const name of ["graph.db", "meta.json", "vectors.json"]) {
    const source = join(home, "graph", name);
    if (existsSync(source)) movePath(source, join(failed, name));
  }
  for (const name of ["data", "logs"]) {
    const source = join(home, ".memnive", name);
    if (existsSync(source)) movePath(source, join(failed, name));
  }
  mkdirSync(join(failed, "logs"), { recursive: true });
  const path = join(failed, "data", "memory.sqlite3");
  using db = existsSync(path)
    ? new DatabaseSync(path, { readOnly: true, timeout: 5000 })
    : null;
  save(join(failed, "usage.json"), byStage(db ? readUsage(db) : []));
}

export async function withGeneration(
  arm,
  generate,
  { storage = cache, output = results, file, dataset = small } = {},
) {
  const destination = join(storage, arm);
  const summary = join(output, arm + "-generation.json");
  assert(
    !existsSync(destination) && !existsSync(summary),
    "Generation already saved",
  );
  mkdirSync(storage, { recursive: true });
  const home = mkdtempSync(join(root, ".t"));
  const dir = join(home, "graph");
  const controller = new AbortController();
  const signals = ["SIGINT", "SIGTERM", "SIGHUP"];
  function interrupt(name) {
    controller.abort(Error("Interrupted by " + name));
  }
  for (const name of signals) process.on(name, interrupt);
  let published = false;
  try {
    mkdirSync(dir);
    await withVectors(
      "record",
      (v) => generate(v, { home, dir, signal: controller.signal, dataset }),
      file,
      { dir, arm, digest: dataset.digest },
    );
    controller.signal.throwIfAborted();
    mkdirSync(output, { recursive: true });
    movePath(dir, destination);
    published = true;
    copyFileSync(
      join(destination, "meta.json"),
      summary,
      constants.COPYFILE_EXCL,
    );
  } catch (error) {
    if (published) movePath(destination, dir);
    retainFailure(home, storage, arm);
    throw error;
  } finally {
    for (const name of signals) process.off(name, interrupt);
    rmSync(home, { recursive: true, force: true });
  }
}
