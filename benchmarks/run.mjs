import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  renameSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";
import { corpus, tasks } from "./corpus.mjs";
import {
  profiles,
  models,
  embeds,
  sha,
  corpusSha256,
  knowledgeCounts,
  claimIndex,
  refs,
  quoted,
  routes,
  followUp,
  score,
  validate,
} from "./report.mjs";

const root = resolve(import.meta.dirname, "..");
const binary = resolve(
  process.env.MEMNIVE_RUST_TEST_BINARY ??
    join(root, "target/context-bench/debug/memnive"),
);
const keys = { luna: "OPENAI_API_KEY", haiku: "ANTHROPIC_API_KEY" };
const timeout = Number(process.env.BENCH_INDEX_TIMEOUT_MS ?? 900_000);

function errorMessage(error) {
  let message = [error.message, error.stdout].filter(Boolean).join("\n");
  for (const key of Object.values(keys))
    if (process.env[key])
      message = message.replaceAll(process.env[key], "[redacted]");
  return message;
}

function bestEffort(label, fn) {
  try {
    return fn();
  } catch (error) {
    console.error(label, errorMessage(error).slice(0, 1600));
  }
}

function tokenCounter() {
  const require = createRequire(
    join(root, "target/guidance-tokens/package.json"),
  );
  const encoder = require("js-tiktoken").getEncoding("o200k_base");
  return (value) =>
    encoder.encode(
      typeof value === "string" ? value : JSON.stringify(value),
      [],
      [],
    ).length;
}

export function configure(cli, profile, provider) {
  // init requires an MCP integration. Only the disposable home is modified.
  cli("install", "--agent", "gemini", "--components", "mcp", "--yes");
  cli("init", "--scope-name", "bench", "--capture", "off", "--yes");
  cli("config", "set", "waitHours", "0", "--yes");
  if (embeds(profile)) {
    cli("config", "set", "queryVectorCache", "false", "--yes");
    if (models[profile])
      cli(
        "provider",
        "add",
        "--generation",
        "--provider-id",
        profile,
        "--model",
        provider.generationModel,
        "--yes",
      );
    cli(
      "provider",
      "add",
      "--vector",
      "--provider-id",
      "embedding",
      "--endpoint",
      process.env.BENCH_VECTOR_ENDPOINT ??
        "http://127.0.0.1:5455/v1/embeddings",
      "--model-id",
      provider.vectorModel,
      "--dimensions",
      String(provider.vectorDimensions),
      "--max-chars",
      String(provider.vectorMaxChars),
      "--yes",
    );
    cli(
      "provider",
      "select",
      ...(models[profile] ? ["--generation", profile] : []),
      "--vector",
      "embedding",
      "--yes",
    );
    for (const id of models[profile] ? [profile, "embedding"] : ["embedding"])
      assert.equal(
        cli("provider", "test", id)?.status,
        "passed",
        "Provider test failed for " + id,
      );
  }
  const log = cli("admin", "scope", "ls").items.find((item) => item.logOf);
  const update = (changes) =>
    cli(
      "admin",
      "scope",
      "update",
      "--input",
      JSON.stringify({ scopeId: log.scopeId, ...changes }),
      "--yes",
    );
  update({ name: "bench-log" });
  if (embeds(profile))
    update({ allowGeneration: !!models[profile], allowEmbedding: true });
  return log.scopeId;
}

// `enabled` names the queue kinds the profile turns on: llm, vector.
export function idle(items, enabled, allowedLlmFailures = []) {
  let ready = true;
  for (const { kind, blocked, pending, running } of items) {
    if (
      !enabled.includes(kind) &&
      blocked?.code === "SCOPE_PERMISSION_REQUIRED" &&
      !running
    )
      continue;
    const marked =
      kind === "llm" &&
      blocked?.values?.count > 0 &&
      allowedLlmFailures.includes(blocked.code);
    if (blocked && !marked) {
      if (blocked.code !== "VECTORS_PENDING")
        throw Error("Background work blocked: " + blocked.code);
      ready = false;
      continue;
    }
    if (running || pending.count !== 0) ready = false;
  }
  return ready;
}

async function waitForIndexing(status, enabled, signal) {
  const deadline = Date.now() + timeout;
  let stable = 0;
  while (Date.now() < deadline) {
    const { items } = status(
      Math.max(1, Math.min(30_000, deadline - Date.now())),
    );
    stable = idle(items, enabled) ? stable + 1 : 0;
    if (stable === 2) return;
    await delay(Math.min(1000, deadline - Date.now()), undefined, { signal });
  }
  throw Error("Indexing timed out after " + timeout + " ms");
}

const uuid = (i) => "01900000-0000-4000-8000-" + String(i).padStart(12, "0");
export function batches() {
  const result = [[], []];
  let ordinal = 0;
  for (const [i, conversation] of corpus.entries()) {
    for (const [speaker, body] of conversation.history) {
      result[conversation.importedLater ? 1 : 0].push({
        body,
        scopeId: uuid(2),
        conversationId: uuid(100 + i),
        attributes: {
          environmentId: uuid(1),
          inputId: uuid(200 + ordinal),
          speaker,
          sourceTag: conversation.source ?? "codex",
          savedAt: new Date(
            conversation.savedAt ?? Date.UTC(2025, 0, 1, 0, ordinal),
          ).toISOString(),
          savedTimeZone: "UTC",
        },
      });
      ordinal++;
    }
  }
  return result;
}

function importBatch(cli, source, scopeId, batch) {
  const jsonl = [
    { kind: "header", format: "memnive-memory-jsonl", version: 2 },
    {
      kind: "environment",
      environmentId: uuid(1),
      name: "fixture",
      os: "Linux",
      osVersion: "1",
    },
    ...batch,
  ]
    .map((record) => JSON.stringify(record) + "\n")
    .join("");
  writeFileSync(
    source,
    jsonl +
      JSON.stringify({
        kind: "footer",
        recordCount: batch.length,
        sha256: sha(jsonl),
      }) +
      "\n",
  );
  const input = { source, scopeMappings: { [uuid(2)]: scopeId } };
  assert.equal(
    cli("admin", "data", "import", "--input", JSON.stringify(input), "--yes")
      .saved,
    batch.length,
  );
}

async function read(client, args, calls, allowError = false) {
  const start = performance.now();
  const result = await client.callTool({
    name: "memory_read",
    arguments: args,
  });
  const ms = performance.now() - start;
  const text = result.content.map((part) => part.text).join("\n");
  const call = { args, text, ms, isError: !!result.isError };
  calls?.push(call);
  if (!allowError) assert.ok(!call.isError, text);
  return text;
}

export function nextPage(text) {
  const match = text.match(/^\x60{3}json\n(.+)\n\x60{3}\s*$/mu);
  if (!match) {
    assert.ok(
      /(?:Complete\. No further content\.|candidates shown\. Narrow the query or raise limit\.)$/u.test(
        text.trimEnd(),
      ),
      "Incomplete memory_read",
    );
    return null;
  }
  const next = JSON.parse(match[1]);
  assert.equal(next.name, "memory_read");
  assert.ok(next.arguments.cursor, "Missing cursor");
  return next.arguments;
}

export async function pages(client, args, calls) {
  const seen = new Set();
  const output = [];
  while (args) {
    const text = await read(client, args, calls);
    output.push(text);
    const next = nextPage(text);
    if (next) {
      assert.equal(next.action, args.action);
      assert.ok(!seen.has(next.cursor), "Repeated cursor");
      seen.add(next.cursor);
    }
    args = next;
  }
  return output.join("\n");
}

export function parseClaim(text) {
  const position = text.match(/^Position: (`?)(\w+)\1$/mu)?.[2] ?? null;
  const validity = text.match(/^Validity: (.+)$/mu)?.[1];
  assert.ok(validity, "Missing Claim validity");
  return { position, validity };
}

// A single source span may straddle the Markdown page budget.
function sourceTexts(text) {
  const spans = [];
  for (const section of text.split(/^## \d+\. /mu)) {
    const body = quoted(section).join("\n");
    if (!body) continue;
    if (section.startsWith("Memory evidence (continued)")) {
      assert.ok(spans.length);
      spans[spans.length - 1] += body;
    } else spans.push(body);
  }
  return spans;
}

export async function dumpKnowledge(client) {
  const calls = [];
  const knowledge = { claims: [], topics: [], entities: [], calls };
  for (const [kind, list] of [
    ["claim", knowledge.claims],
    ["topic", knowledge.topics],
    ["entity", knowledge.entities],
  ]) {
    const found = await pages(
      client,
      {
        action: "find",
        kinds: [kind],
        observedPeriod: { from: "1970-01-01T00:00:00Z" },
      },
      calls,
    );
    for (const ref of new Set(refs(found))) {
      assert.ok(ref.startsWith(kind[0] + "_"));
      const text = await pages(client, { action: "get", ref }, calls);
      assert.ok(refs(text).includes(ref), "Unreadable " + ref);
      const record = { ref, text };
      if (kind === "claim") {
        const sources = await pages(client, { action: "sources", ref }, calls);
        Object.assign(record, parseClaim(text), {
          sources: sourceTexts(sources),
        });
      }
      list.push(record);
    }
  }
  return knowledge;
}

export async function measure(client, methods, count, claims) {
  const samples = [];
  for (const task of tasks) {
    for (const [route, args] of Object.entries(routes(task))) {
      const calls = [];
      writeFileSync(methods, "");
      const first = await read(client, args, calls);
      const next = route === "searchThenSources" && followUp(first);
      if (next) await read(client, next, calls);
      const worker = readFileSync(methods, "utf8").split("\n").filter(Boolean);
      assert.ok(worker.length >= calls.length, "Use the instrumented build");
      // Tokenization and log processing are outside the timed SDK calls.
      for (const call of calls) {
        call.argumentTokens = count(call.args);
        call.responseTokens = count(call.text);
      }
      const total = (field) => calls.reduce((n, c) => n + c[field], 0);
      samples.push({
        id: task.id,
        route,
        calls,
        worker,
        ms: total("ms"),
        argumentTokens: total("argumentTokens"),
        responseTokens: total("responseTokens"),
        ...score(task, calls, claims),
      });
    }
  }
  return samples;
}

async function paginationAndForget(client, writer, calls) {
  const tool = async (name, args) => {
    const result = await writer.callTool({ name, arguments: args });
    assert.ok(!result.isError, result.content[0].text);
    return result.structuredContent;
  };
  const content = "波音の録音日誌。🎧".repeat(200) + "観察終了。";
  const { ref } = await tool("memory_write", {
    action: "remember",
    content,
    scope: "bench",
  });
  const get = { action: "get", ref };
  assert.match(await read(client, get, calls), /No readable record/u);
  const start = calls.length;
  const text = await pages(writer, { ...get, charBudget: 1200 }, calls);
  const saved = calls[start + 1]?.args;
  assert.ok(saved?.cursor);
  for (const page of calls.slice(start))
    assert.ok(Array.from(page.text).length <= 1200);
  assert.equal(quoted(text).join(""), content);
  const preview = await tool("memory_forget", {
    action: "preview",
    refs: [ref],
    scope: "bench",
  });
  await tool("memory_forget", preview.nextCalls[0].arguments);
  assert.match(await read(writer, get, calls), /No readable record/u);
  const retry = await read(writer, saved, calls, true);
  assert.doesNotMatch(retry, /波音|観察終了/u);
  assert.match(retry, /SEARCH_CHANGED|No readable record/u);
  return true;
}

export async function check(client, cutoff, withServer) {
  const calls = [];
  const {
    query,
    evidence: [proposal, amendment],
  } = tasks.find((t) => t.id === "change");
  const search = {
    action: "search",
    query,
    kinds: ["memory"],
    includeRepresented: true,
  };
  const past = await pages(
    client,
    { ...search, timeline: true, knownAt: cutoff },
    calls,
  );
  const current = await pages(client, { ...search, timeline: true }, calls);
  const anchor = refs(
    past.split(/^## /mu).find((section) => section.includes(proposal)) ?? "",
  )[0];
  assert.ok(anchor, "Missing original decision");
  const isolated = await pages(
    client,
    { ...search, conversationOf: anchor },
    calls,
  );
  await read(
    client,
    { action: "search", query, scopes: ["bench"] },
    calls,
    true,
  );
  const scopeDenied = calls.at(-1).isError;
  const invariants = {
    knownAt:
      past.includes(proposal) &&
      !past.includes(amendment) &&
      current.includes(proposal) &&
      current.includes(amendment),
    conversationOf:
      isolated.includes(proposal) && !isolated.includes(amendment),
    scopeDenied,
    paginationAndForget: await withServer(true, (writer) =>
      paginationAndForget(client, writer, calls),
    ),
  };
  return { invariants, invariantCalls: calls };
}

function definitions(client, tools, count) {
  const read = tools.filter((t) => t.name === "memory_read");
  assert.equal(read.length, 1);
  return {
    instructions: count(client.getInstructions() ?? ""),
    readDefinition: count(read),
    readDescription: count(read[0].description),
    allDefinitions: count(tools),
  };
}

async function run(dir, profile, common, count) {
  const started = new Date().toISOString();
  const semantic = embeds(profile);
  const provider = semantic
    ? {
        generationModel: models[profile],
        vectorModel: process.env.BENCH_VECTOR_MODEL ?? "text-embedding-bge-m3",
        vectorDimensions: 1024,
        vectorMaxChars: 1500,
      }
    : "lexical-only";
  const base = mkdtempSync(
    join(process.platform === "darwin" ? "/tmp" : tmpdir(), "mn105-"),
  );
  const home = join(base, "home");
  const cwd = join(base, "project");
  const methods = join(base, "methods.log");
  const env = {
    HOME: home,
    USERPROFILE: home,
    PATH: home,
    MEMNIVE_NO_CAPTURE: "1",
  };
  if (keys[profile]) env[keys[profile]] = process.env[keys[profile]];
  const execute = (args, timeoutMs = 30_000) =>
    JSON.parse(
      execFileSync(binary, [...args, "--json", "--home", home], {
        cwd,
        env,
        timeout: timeoutMs,
        stdio: "pipe",
        encoding: "utf8",
      }),
    ).data;
  const cli = (...args) =>
    execute(
      args,
      args[0] === "provider" && args[1] === "test" ? 120_000 : undefined,
    );
  const latest = { workStatus: null, sessions: null, usage: null };
  const status = (ms) => {
    latest.workStatus = execute(
      ["admin", "work", "status", "--scope", "bench-log"],
      ms,
    );
    return latest.workStatus;
  };
  const sessions = () =>
    cli("admin", "knowledge", "sessions", "--scope", "bench-log");
  const usage = () => cli("admin", "usage", "--scope", "bench-log");
  const controller = new AbortController();
  const { signal } = controller;
  function interrupt(name) {
    process.exitCode = name === "SIGINT" ? 130 : 143;
    controller.abort(Error("Interrupted by " + name));
  }
  async function withServer(write, fn) {
    signal.throwIfAborted();
    const args = [
      "serve",
      "--home",
      home,
      "--no-persona",
      "--read-scopes",
      write ? "bench,bench-log" : "bench-log",
      "--session",
      "evaluation",
    ];
    if (write) args.push("--write-scopes", "bench", "--default-scope", "bench");
    const client = new Client({ name: "benchmark", version: "1" });
    let closing;
    const close = () =>
      (closing ??= client.close().catch((error) => {
        console.error("MCP close failed", errorMessage(error));
      }));
    signal.addEventListener("abort", close);
    try {
      await client.connect(
        new StdioClientTransport({
          command: binary,
          args,
          cwd,
          env: { ...env, BENCH_WORKER_METHODS: methods },
          stderr: "ignore",
        }),
      );
      signal.throwIfAborted();
      return await fn(client);
    } finally {
      signal.removeEventListener("abort", close);
      await close();
    }
  }
  const save = (name, data, update = false) => {
    const json = JSON.stringify(data, null, 2) + "\n";
    for (const key of Object.values(keys))
      if (process.env[key] && json.includes(process.env[key]))
        throw Error("Refusing to save a credential");
    const file = join(dir, name + ".json");
    // Keep the previous checkpoint intact if writing the update fails.
    const target = update ? file + ".tmp" : file;
    writeFileSync(target, json, { flag: "wx" });
    if (update) renameSync(target, file);
  };
  process.on("SIGINT", interrupt);
  process.on("SIGTERM", interrupt);
  try {
    mkdirSync(dir, { recursive: true });
    mkdirSync(home);
    mkdirSync(cwd);
    writeFileSync(methods, "");
    const scopeId = configure(cli, profile, provider);
    const [first, last] = batches();
    async function index(batch) {
      const start = performance.now();
      importBatch(cli, join(home, "history.jsonl"), scopeId, batch);
      await waitForIndexing(
        status,
        [models[profile] && "llm", semantic && "vector"].filter(Boolean),
        signal,
      );
      return performance.now() - start;
    }
    let indexingMs = await index(first);
    const cutoff = await withServer(
      false,
      async (client) =>
        (await read(client, { action: "recent" })).match(
          /^Known at: (.+)$/mu,
        )?.[1],
    );
    assert.ok(cutoff, "Missing cutoff");
    assert.ok(
      readFileSync(methods, "utf8").includes("memory.recent"),
      "Use node benchmarks/build.mjs",
    );
    indexingMs += await index(last);
    await withServer(false, async (client) => {
      const knowledge = await dumpKnowledge(client);
      save("knowledge", knowledge);
      knowledge.workStatus = status();
      knowledge.generationUsage = latest.usage = usage();
      knowledge.sessions = latest.sessions = sessions();
      save("knowledge", knowledge, true);
      assert.match(
        await read(client, { action: "session" }),
        /Read scopes: `bench-log`/u,
      );
      const probe = await read(client, {
        action: "search",
        query: "対応キュー",
      });
      assert.match(
        probe,
        semantic
          ? /^Semantic search: available$/mu
          : /^Semantic search: disabled$/mu,
      );
      assert.equal(
        knowledge.sessions.items.reduce((n, item) => n + item.memories, 0),
        first.length + last.length,
      );
      const meta = {
        profile,
        started,
        indexingMs,
        cutoff,
        ...common,
        provider,
        ...(semantic && { queryVectorCache: false }),
        definitions: definitions(
          client,
          (await client.listTools()).tools,
          count,
        ),
        knowledgeCounts: knowledgeCounts(knowledge),
      };
      save("meta", meta);
      const samples = await measure(
        client,
        methods,
        count,
        claimIndex(knowledge.claims),
      );
      const queries = { samples };
      save("queries", queries);
      Object.assign(queries, await check(client, cutoff, withServer));
      save("queries", queries, true);
      validate({ meta, knowledge, queries }, profile);
      console.log(profile, samples.length, "samples", meta.knowledgeCounts);
    });
    signal.throwIfAborted();
  } catch (error) {
    const failure = signal.reason ?? error;
    bestEffort("Work status unavailable", status);
    latest.sessions =
      bestEffort("Sessions unavailable", sessions) ?? latest.sessions;
    latest.usage = bestEffort("Usage unavailable", usage) ?? latest.usage;
    bestEffort("Saving diagnostics failed", () =>
      save("diagnostics", { error: errorMessage(failure), ...latest }),
    );
    throw failure;
  } finally {
    bestEffort("Worker stop failed", () => cli("worker", "stop", "--yes"));
    if (process.env.BENCH_KEEP_HOME === "1")
      console.error("Kept benchmark home", home);
    else
      bestEffort("Removing " + base + " failed", () =>
        rmSync(base, {
          recursive: true,
          force: true,
          maxRetries: 5,
          retryDelay: 200,
        }),
      );
    process.off("SIGINT", interrupt);
    process.off("SIGTERM", interrupt);
  }
}

async function main([out, ...requested]) {
  const selected = requested.length ? requested : profiles;
  assert.ok(
    out &&
      selected.every((p) => profiles.includes(p)) &&
      new Set(selected).size === selected.length,
    "Usage: node benchmarks/run.mjs <output-dir> [" + profiles.join(" ") + "]",
  );
  assert.ok(
    Number.isSafeInteger(timeout) && timeout > 0,
    "BENCH_INDEX_TIMEOUT_MS must be a positive integer",
  );
  for (const profile of selected) {
    if (keys[profile] && !process.env[keys[profile]]?.trim())
      throw Error("Missing " + keys[profile]);
    for (const name of ["meta", "knowledge", "queries", "diagnostics"])
      assert.ok(
        !existsSync(join(out, profile, name + ".json")),
        "Use a new output directory for " + profile,
      );
  }
  const common = {
    revision: execFileSync("git", ["rev-parse", "HEAD"], {
      cwd: root,
      encoding: "utf8",
    }).trim(),
    core: readFileSync(join(root, "Cargo.toml"), "utf8").match(
      /memnive-core = .*rev = "([a-f0-9]+)"/u,
    )[1],
    binarySha256: sha(readFileSync(binary)),
    corpusSha256,
    node: process.version,
  };
  const count = tokenCounter();
  for (const profile of selected)
    await run(resolve(out, profile), profile, common, count);
}

if (import.meta.main) {
  try {
    await main(process.argv.slice(2));
  } catch (error) {
    console.error(errorMessage(error).slice(0, 1600));
    process.exitCode ||= 1;
  }
}
