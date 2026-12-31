// Only --live and --compare-live start Codex. Probes use a local Worker.
import assert from "node:assert/strict";
import { execFile, execFileSync } from "node:child_process";
import {
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { promisify } from "node:util";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";
import { sha } from "../report.mjs";
import { cases, fixture } from "./fixture.mjs";
import { variants, variantTools } from "./variants.mjs";

const root = resolve(import.meta.dirname, "../..");
const binary = resolve(
  process.env.MEMNIVE_RUST_TEST_BINARY ??
    join(root, "target/context-bench/debug/memnive"),
);
const seed = join(root, "target/context-bench/debug/examples/mcp-recall-graph");
const execute = promisify(execFile);
const read = (path) => readFileSync(path, "utf8");
const save = (path, value) =>
  writeFileSync(path, JSON.stringify(value, null, 2) + "\n", { flag: "wx" });
const model = "gpt-6.3-astra",
  effort = "medium";
const timeout = 180000;
const localEnv = (home) => ({
  HOME: home,
  USERPROFILE: home,
  PATH: home,
  MEMNIVE_NO_CAPTURE: "1",
});
function cli(home, ...args) {
  return execFileSync(binary, [...args, "--home", home, "--json"], {
    cwd: home,
    env: localEnv(home),
    stdio: "pipe",
    timeout: 30000,
  });
}

function hostInstructions(temp) {
  // All three hosts that install instruction files use the same generated block.
  const home = join(temp, "instructions");
  mkdirSync(home);
  try {
    cli(
      home,
      "install",
      "--agent",
      "gemini",
      "--components",
      "mcp,instructions",
      "--yes",
    );
    return read(join(home, ".gemini/GEMINI.md"));
  } finally {
    cli(home, "worker", "stop", "--yes");
  }
}

function argsFor(home) {
  return [
    "serve",
    "--home",
    home,
    "--no-persona",
    "--read-scopes",
    "work,work-log",
    "--session",
    "evaluation",
  ];
}

function transport(home, arm) {
  return arm
    ? {
        command: process.execPath,
        args: [
          join(import.meta.dirname, "variants.mjs"),
          arm,
          binary,
          ...argsFor(home),
        ],
      }
    : { command: binary, args: argsFor(home) };
}

async function probe(home, cwd, arm) {
  const client = new Client({ name: "mcp-recall-probe", version: "1" });
  try {
    await client.connect(
      new StdioClientTransport({
        ...transport(home, arm),
        cwd,
        env: localEnv(home),
      }),
    );
    const calls = [];
    const call = async (args) => {
      const r = await client.callTool({ name: "memory_read", arguments: args });
      const text = r.content[0].text;
      assert.ok(!r.isError, text);
      calls.push({ args, text });
      return text;
    };
    const session = await call({ action: "session" });
    assert.match(session, /work-log/);
    assert.match(session, /Read only: true/);
    const outside = { action: "search", query: "通知" };
    await call(outside);
    const period = (month) => ({
      from: "2025-" + month + "-01T00:00:00Z",
      to: new Date(Date.UTC(2025, Number(month), 1)).toISOString(),
    });
    await call({ ...outside, observedPeriod: period("01") });
    const follow = { action: "search", query: "渡り鳥", timeline: true };
    await call(follow);
    const timeline = await call({ ...follow, observedPeriod: period("04") });
    const ref = timeline.match(/^Ref: `(m_[0-9a-f]+)`/mu)?.[1];
    assert.ok(ref, "Missing anchor Memory in period");
    await call({ action: "context", ref });
    const graph = await call({
      action: "search",
      query: "渡り鳥",
      kinds: ["topic"],
    });
    const topic = graph.match(/^Ref: `(t_[^`]+)`/mu)?.[1];
    if (topic) {
      await call({ action: "related", ref: topic });
      await call({ action: "sources", ref: topic });
    }
    return {
      instructions: client.getInstructions(),
      tools: (await client.listTools()).tools,
      calls,
      topic,
    };
  } finally {
    await client.close();
  }
}

export function parseTurn(stdout) {
  const events = stdout
    .trim()
    .split("\n")
    .map((line) => JSON.parse(line));
  const end = events.at(-1);
  assert.equal(end?.type, "turn.completed", "No complete Codex turn");
  const completed = events
    .filter((e) => e.type === "item.completed")
    .map((e) => e.item);
  const answer = completed.findLast(
    (i) => i.type === "agent_message" && i.phase !== "commentary",
  )?.text;
  assert.ok(answer, "Missing final answer");
  // Parallel calls may complete in a different order. Count the first one sent.
  const starts = events.filter(
    (e) => e.type === "item.started" && e.item.type === "mcp_tool_call",
  );
  const responses = completed.filter((i) => i.type === "mcp_tool_call");
  assert.equal(starts.length, responses.length, "Incomplete MCP event stream");
  const calls = starts
    .map((e) => responses.find((r) => r.id === e.item.id))
    .map((i) => {
      assert.ok(i, "Missing matching MCP result");
      assert.equal(i.server, "memnive");
      assert.equal(i.tool, "memory_read");
      const text = i.result?.content.map((c) => c.text).join("\n") ?? "";
      return {
        args: i.arguments,
        text,
        status: i.status,
        ...(i.error ? { error: i.error.message } : {}),
      };
    });
  const ready = events.findIndex(
    (e) =>
      e.type === "item.completed" &&
      e.item.type === "mcp_tool_call" &&
      e.item.arguments.action === "session" &&
      e.item.status === "completed",
  );
  const lookup = starts.find((e) => e.item.arguments.action !== "session");
  const sessionReady = lookup
    ? ready >= 0 && ready < events.indexOf(lookup)
    : null;
  return { calls, answer, usage: end.usage, sessionReady };
}

async function trial({ home, cwd, host, arm }, task) {
  const { command, args: serverArgs } = transport(home, arm);
  const server =
    "mcp_servers.memnive={command=" +
    JSON.stringify(command) +
    ",args=" +
    JSON.stringify(serverArgs) +
    ",env={HOME=" +
    JSON.stringify(home) +
    ',MEMNIVE_NO_CAPTURE="1"},required=true}';
  const args = [
    "exec",
    "--ephemeral",
    "--ignore-user-config",
    "--ignore-rules",
    "--no-read-memories",
    "--no-subagents",
    "--web-search",
    "disabled",
    "--skip-git-repo-check",
    "--sandbox",
    "read-only",
    "-C",
    cwd,
    "-m",
    model,
    "--effort",
    effort,
    ...["shell_tool", "plugins", "hooks", "apps", "multi_agent_v2"].flatMap(
      (f) => ["--disable", f],
    ),
    "-c",
    "project_doc_max_bytes=0",
    "-c",
    "developer_instructions=" + JSON.stringify(host),
    "-c",
    server,
    "--json",
    "-",
  ];
  const start = Date.now();
  const turn = execute("codex", args, {
    cwd,
    timeout,
    maxBuffer: 16 * 1024 * 1024,
  });
  turn.child.stdin.end(task.question);
  const { stdout } = await turn;
  return { id: task.id, ms: Date.now() - start, ...parseTurn(stdout) };
}

async function run([mode, dir, profile = "both", reps = "2", ...ids]) {
  const compare = mode === "--compare-probe" || mode === "--compare-live";
  const live = mode === "--live" || mode === "--compare-live";
  assert.ok(
    (mode === "--probe" || compare || live) &&
      dir &&
      ["lexical", "graph", "both"].includes(profile) &&
      /^[1-9]$/u.test(reps),
    "Usage: node benchmarks/mcp-recall/run.mjs --[compare-](probe|live) NEW_DIR [both|lexical|graph] [trials] [case ids...]",
  );
  const arms = compare ? Object.keys(variants) : [null];
  const tasks = ids.length
    ? ids.map((id) => cases.find((t) => t.id === id))
    : cases;
  assert.ok(
    tasks.every(Boolean) && new Set(tasks).size === tasks.length,
    "Unknown or duplicate case",
  );
  const out = resolve(dir);
  mkdirSync(out);
  const temp = mkdtempSync(
    join(process.platform === "darwin" ? "/tmp" : tmpdir(), "mr11-"),
  );
  const cwd = join(temp, "project");
  const homes = [];
  try {
    mkdirSync(cwd);
    const host = hostInstructions(temp);
    const { jsonl, graph } = fixture();
    const input = join(temp, "input.jsonl");
    writeFileSync(input, jsonl);
    const meta = {
      ...(compare ? { suite: "choice" } : {}),
      revision: execFileSync("git", ["rev-parse", "HEAD"], {
        cwd: root,
        encoding: "utf8",
      }).trim(),
      binary: sha(readFileSync(binary)),
      fixture: sha(jsonl),
      graph: sha(JSON.stringify(graph)),
      cases: sha(JSON.stringify(cases)),
      host,
      started: new Date().toISOString(),
      ...(live
        ? {
            model,
            effort,
            codex: execFileSync("codex", ["--version"], {
              encoding: "utf8",
            }).trim(),
          }
        : {}),
      profile,
      reps: live ? Number(reps) : 0,
      tasks: tasks.map((t) => t.id),
    };
    for (const arm of arms) {
      const dest = arm ? join(out, arm) : out;
      if (arm) mkdirSync(dest);
      save(join(dest, "meta.json"), arm ? { ...meta, arm } : meta);
    }
    const jobs = [];
    for (const name of profile === "both" ? ["lexical", "graph"] : [profile]) {
      const home = join(temp, name);
      mkdirSync(home);
      const path = join(temp, name + ".json");
      save(path, name === "graph" ? graph : []);
      const refs = JSON.parse(
        execFileSync(
          seed,
          [input, path, join(home, ".memnive/data/memory.sqlite3")],
          { cwd, encoding: "utf8", timeout: 120000 },
        ),
      );
      homes.push(home);
      const result = await probe(home, cwd);
      assert.deepEqual(
        result.tools,
        variantTools(result.tools, "choice"),
        "Rebuild Memnive with the adopted memory_read description",
      );
      if (compare) save(join(out, name + "-probe.json"), result);
      assert.equal(
        Boolean(result.topic),
        name === "graph",
        "Graph probe mismatch",
      );
      for (const arm of arms) {
        const check = arm ? await probe(home, cwd, arm) : result;
        assert.deepEqual(check, {
          ...result,
          tools: arm ? variantTools(result.tools, arm) : result.tools,
        });
        save(join(out, arm ?? "", name + "-probe.json"), { ...check, refs });
      }
      console.log(name, result.calls.length, "local probes passed per arm");
      if (live)
        for (let n = 1; n <= Number(reps); n++)
          for (const task of tasks) {
            const offset = (jobs.length / arms.length) % arms.length;
            for (let i = 0; i < arms.length; i++)
              jobs.push({
                name,
                home,
                n,
                task,
                arm: arms[(offset + i) % arms.length],
              });
          }
    }
    let failures = 0;
    async function worker(queue) {
      while (queue.length) {
        const { name, home, n, task, arm } = queue.shift();
        const key = [name, task.id, n].join("-");
        try {
          const data = await trial({ home, cwd, host, arm }, task);
          save(join(out, arm ?? "", key + ".json"), data);
          console.log(
            arm ?? "",
            key,
            data.ms + "ms",
            data.calls.map((c) => c.args.action).join(","),
          );
        } catch (error) {
          failures++;
          console.error(
            arm ?? "",
            key,
            "failed",
            error.code ?? error.name,
            error instanceof assert.AssertionError ? error.message : "",
            error.stdout
              ?.split("\n")
              .filter((l) => l.includes('"type":"error"'))
              .at(-1)
              ?.slice(0, 250) ?? "",
          );
        }
      }
    }
    // Keep the original concurrency of three per read-only database.
    const queues = compare
      ? homes.map((home) => jobs.filter((job) => job.home === home))
      : [jobs];
    await Promise.all(
      queues.flatMap((queue) => Array.from({ length: 3 }, () => worker(queue))),
    );
    assert.equal(
      failures,
      0,
      "Some trials failed. Keep those separate from recall misses.",
    );
  } finally {
    for (const home of homes) {
      try {
        cli(home, "worker", "stop", "--yes");
      } catch {
        console.warn("Unable to stop test worker", home);
      }
    }
    rmSync(temp, { recursive: true, force: true });
  }
}
if (import.meta.main) await run(process.argv.slice(2));
