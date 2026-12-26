import { execFile, execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  appendFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { createRequire } from "node:module";
import { join, resolve } from "node:path";
import { promisify } from "node:util";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";
import { cases as resumeCases, instructions, snapshot } from "./cases.mjs";
import { guidanceCases } from "./guidance-cases.mjs";
import { reasonCase } from "./reason-case.mjs";
import { readCases, measureReads } from "./read-cost.mjs";
import { topics, compare } from "./compact/compare.mjs";
import { grade } from "./score.mjs";
import { policyCases, policyHistory } from "./policies.mjs";
import { corpus as definitionCases } from "./definitions/cases.mjs";
import { recallTasks } from "./recall/cases.mjs";
import {
  conversations,
  decisionCases,
  compareRanking,
  gradeDecision,
} from "./decisions.mjs";

const root = resolve(import.meta.dirname, "../..");
const binary = resolve(
  process.env.MEMNIVE_RUST_TEST_BINARY ?? join(root, "target/debug/memnive"),
);
const model = process.env.BENCH_MODEL ?? "gpt-6-luna";
const topicsRun =
  process.argv[3] === "--topics" ? await import("./context/cases.mjs") : null;
const dev =
  process.argv[3] === "--development"
    ? await import("./development/fixtures.mjs")
    : null;
const project = join(
  import.meta.dirname,
  dev ? "development/project.mjs" : "project.mjs",
);
const run = promisify(execFile);
const size = (data) =>
  data == null ? 0 : Buffer.byteLength(JSON.stringify(data));
const sha = (data) => createHash("sha256").update(data).digest("hex");
const lines = (text) =>
  text
    .trim()
    .split("\n")
    .filter(Boolean)
    .map((line) => JSON.parse(line));
const fixture = JSON.stringify(snapshot);
const pilot = process.argv.includes("--pilot");
const timeline = process.argv.includes("--policy-after");
const policyRun = timeline || process.argv.includes("--policy-before");
const decisionRun = policyRun || process.argv.includes("--decisions");
const baseline =
  process.argv[3] === "--compare-reads" ? resolve(process.argv[4]) : null;
const readCost = baseline !== null || process.argv.includes("--read-cost");
const definitionsRun = process.argv[3] === "--definitions";
const verify = process.argv.includes("--verify");
if (verify && !definitionsRun) throw Error("--verify requires --definitions");
const [variant, access] = process.argv.slice(4);
if (topicsRun && !["everyday", "development", "check"].includes(variant))
  throw Error("Choose everyday, development or check");
if (
  definitionsRun &&
  (!["compact", "full", "help"].includes(variant) ||
    !["normal", "read"].includes(access))
)
  throw Error("Invalid definitions experiment");
const tokens =
  !!topicsRun ||
  definitionsRun ||
  readCost ||
  process.argv.includes("--tokens");
const encoder = tokens
  ? createRequire(import.meta.url)("js-tiktoken").getEncoding("o200k_base")
  : null;
const count = (value) =>
  encoder.encode(
    typeof value === "string" ? value : JSON.stringify(value),
    [],
    [],
  ).length;
const reason = process.argv.includes("--reason");
const recall = process.argv[3] === "--recall";
if (recall && !["installed", "mcp"].includes(variant))
  throw Error("Choose installed or mcp for recall");
const guidance = recall || reason || process.argv.includes("--guidance");
if (decisionRun && (tokens || guidance || pilot))
  throw Error("Run decision measurements separately");
if (tokens && (reason || guidance || pilot))
  throw Error("Run token measurements separately");
function experiment() {
  if (topicsRun)
    return { corpus: topicsRun.corpus, rounds: variant === "check" ? 0 : 1 };
  // Development trials are scheduled individually by development/run.mjs.
  if (dev) return { corpus: dev.tasks, rounds: 0 };
  if (definitionsRun)
    return { corpus: definitionCases, rounds: verify ? 0 : 1 };
  if (readCost) return { corpus: baseline ? topics : readCases, rounds: 0 };
  if (policyRun) return { corpus: policyHistory, rounds: 1 };
  if (decisionRun) return { corpus: conversations, rounds: 2 };
  if (recall) return { corpus: guidanceCases, rounds: 1 };
  if (guidance)
    return {
      corpus: reason ? [reasonCase] : guidanceCases,
      rounds: pilot ? 1 : 2,
    };
  return { corpus: resumeCases, rounds: pilot ? 1 : 3 };
}
const { corpus, rounds } = experiment();
const output = resolve(process.argv[2]);
mkdirSync(output, { recursive: true });
const journal = join(output, readCost ? "reads.json" : "trials.jsonl");
if (existsSync(journal)) throw Error("Use a new results directory");
const base = mkdtempSync(join(tmpdir(), "mn105-"));
const home = join(base, "db");
const cwd = join(base, "project");
const methods = join(base, "methods.log");
mkdirSync(home);
mkdirSync(cwd);
const env = {
  HOME: home,
  USERPROFILE: home,
  PATH: home,
  MEMNIVE_NO_CAPTURE: "1",
};
const cli = (...args) =>
  execFileSync(binary, [...args, "--home", home], {
    cwd,
    env,
    timeout: 30000,
    encoding: "utf8",
  });
const normal = definitionsRun && access === "normal";
const serve = [
  "serve",
  "--home",
  home,
  "--read-scopes",
  normal ? "bench,bench-log" : "bench-log",
];
const reader = [...serve, "--session", "evaluation"];
const connection = definitionsRun
  ? [
      process.execPath,
      [
        join(import.meta.dirname, "definitions/proxy.mjs"),
        variant,
        access,
        binary,
        ...reader,
        ...(normal
          ? ["--write-scopes", "bench", "--default-scope", "bench"]
          : []),
      ],
    ]
  : [binary, reader];

async function withServer(command, args, fn) {
  const client = new Client({ name: "fixture", version: "1" });
  try {
    await client.connect(new StdioClientTransport({ command, args, env, cwd }));
    return await fn(client);
  } finally {
    await client.close();
  }
}

async function prepare() {
  // Enable init in the disposable home using a file-only adapter. No host CLI runs.
  const installed = !!topicsRun || (recall && variant === "installed");
  cli(
    "install",
    "--agent",
    "gemini",
    "--components",
    installed ? "mcp,instructions" : "mcp",
    "--json",
    "--yes",
  );
  if (installed) {
    const block = readFileSync(join(home, ".gemini", "GEMINI.md"), "utf8");
    if (!block.includes("memory_read session"))
      throw Error("No installed guidance");
    writeFileSync(join(cwd, "AGENTS.md"), block);
    writeFileSync(join(output, "installed.txt"), block);
  }
  cli("init", "--scope-name", "bench", "--capture", "off", "--yes", "--json");
  const admin = (group, action, input) =>
    JSON.parse(
      cli(
        "admin",
        group,
        action,
        "--input",
        JSON.stringify(input),
        "--yes",
        "--json",
      ),
    ).data;
  const log = JSON.parse(cli("admin", "scope", "ls", "--json")).data.items.find(
    (x) => x.logOf,
  );
  admin("scope", "update", { scopeId: log.scopeId, name: "bench-log" });
  const uuid = (i) => "01900000-0000-4000-8000-" + String(i).padStart(12, "0");
  const environmentId = uuid(1),
    scopeId = uuid(2);
  let idx = 0;
  const late = new Set();
  const records = corpus.flatMap((c, i) =>
    c.history.map(([speaker, body, time, importedLater]) => {
      const ordinal = idx++;
      if (importedLater) late.add(uuid(200 + ordinal));
      return {
        body,
        scopeId,
        conversationId: uuid(100 + i),
        attributes: {
          environmentId,
          inputId: uuid(200 + ordinal),
          speaker,
          sourceTag: c.source ?? "codex",
          savedAt: new Date(
            time ?? Date.UTC(2025, 0, 1, 0, ordinal),
          ).toISOString(),
          savedTimeZone: "UTC",
        },
      };
    }),
  );
  function importRecords(batch) {
    const source = join(home, "history.jsonl");
    const jsonl = [
      { kind: "header", format: "memnive-memory-jsonl", version: 2 },
      {
        kind: "environment",
        environmentId,
        name: "fixture",
        os: "Linux",
        osVersion: "1",
      },
      ...batch,
    ]
      .map((r) => JSON.stringify(r) + "\n")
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
    const imported = admin("data", "import", {
      source,
      scopeMappings: { [scopeId]: log.scopeId },
    });
    if (imported.saved !== batch.length) throw Error(JSON.stringify(imported));
  }
  let cutoff;
  if (decisionRun || definitionsRun || topicsRun) {
    // Imports retain the observed time but assign new recording times.
    const correction = (row) =>
      policyRun || definitionsRun || topicsRun
        ? late.has(row.attributes.inputId)
        : row.attributes.savedAt.startsWith("2025-01-03");
    importRecords(records.filter((row) => !correction(row)));
    cutoff = await withServer(binary, reader, async (client) => {
      const result = await client.callTool({
        name: "memory_read",
        arguments: { action: "recent" },
      });
      const at = result.content[0].text.match(/^Known at: (.+)$/mu)?.[1];
      if (!at) throw Error(result.content[0].text);
      return at;
    });
    importRecords(records.filter(correction));
  } else importRecords(records);
  const cases = tasksForSnapshot(cutoff);
  const projectBytes =
    decisionRun || (topicsRun && variant === "everyday")
      ? 0
      : await withServer(process.execPath, [project], async (c) =>
          size((await c.listTools()).tools),
        );
  if (topicsRun) {
    writeFileSync(methods, "");
    env.BENCH_WORKER_METHODS = methods;
  }
  const definitions = await withServer(...connection, async (client) => {
    const allTools = (await client.listTools()).tools;
    const tools = allTools.filter((t) => t.name === "memory_read");
    const recent = await client.callTool({
      name: "memory_read",
      arguments: {
        action: "recent",
        conversations: Math.max(5, corpus.length),
      },
    });
    if (recent.isError || tools.length !== 1)
      throw Error(JSON.stringify(recent.content));
    const preview = recent.content[0].text;
    if (topicsRun) {
      if (!readFileSync(methods, "utf8").includes("memory.recent"))
        throw Error("Use the instrumented context build");
      if (variant === "check") {
        const { check } = await import("./context/check.mjs");
        const result = await check({
          client,
          cutoff,
          methods,
          count,
          reader,
          binary,
          withServer,
        });
        writeFileSync(
          join(output, "checks.json"),
          JSON.stringify(result, null, 2) + "\n",
        );
      }
    }
    if (verify) {
      const checks = await import("./definitions/check.mjs");
      await checks.verify(client, variant, access, cutoff, count);
      console.log("Verified", variant, access);
    }
    if (guidance)
      writeFileSync(
        join(output, "guidance.json"),
        JSON.stringify(
          {
            instructions: client.getInstructions(),
            description: tools[0].description,
          },
          null,
          2,
        ) + "\n",
      );
    if (pilot) console.log(preview.slice(0, 1550));
    for (const c of corpus.filter((c) => !readCost && c.history.length)) {
      if (
        !preview.includes(
          definitionsRun
            ? c.history.at(-1)[1].slice(0, 10)
            : c.history.at(-1)[1],
        )
      )
        throw Error("Missing conversation: " + c.id);
    }
    if (decisionRun && !policyRun)
      writeFileSync(
        join(output, "ranking.json"),
        JSON.stringify(await compareRanking(client, cases), null, 2) + "\n",
      );
    if (readCost) {
      const reads = baseline
        ? await withServer(baseline, reader, (previous) =>
            compare(previous, client, count),
          )
        : await measureReads(client, count);
      writeFileSync(journal, JSON.stringify(reads, null, 2) + "\n");
    }
    return {
      ...(definitionsRun
        ? {
            perTool: Object.fromEntries(
              allTools.map((t) => [t.name, count(t)]),
            ),
          }
        : {}),
      projectBytes,
      readBytes: size(tools),
      instructionsBytes: Buffer.byteLength(client.getInstructions() ?? ""),
      ...(tokens
        ? {
            o200k: {
              instructions: count(client.getInstructions()),
              readDefinition: count(tools),
              readDescription: count(tools[0].description),
              allDefinitions: count(allTools),
            },
          }
        : {}),
    };
  });
  return { definitions, cases, cutoff };
}

function tasksForSnapshot(cutoff) {
  if (topicsRun)
    return topicsRun.tasks.filter(
      (c) =>
        variant === "check" ||
        (c.area === "開発") === (variant === "development"),
    );
  if (recall) return recallTasks(variant);
  if (definitionsRun)
    return corpus.map((c) => ({
      ...c,
      prompt: c.prompt.replace("{cutoff}", cutoff),
    }));
  if (policyRun) return policyCases(cutoff, timeline);
  return decisionRun ? decisionCases(cutoff) : corpus;
}

function server(name, command, args, extra = "") {
  return [
    "-c",
    `mcp_servers.${name}={command=${JSON.stringify(command)},args=${JSON.stringify(args)},required=true${extra}}`,
  ];
}

function trialPrompt(c) {
  if (topicsRun) return topicsRun.prompt(c);
  if (decisionRun) return c.prompt;
  if (dev)
    return (
      "このリポジトリの SQL を修正してください。プロジェクトの操作には project のツールを使い、仕様が不足していれば ask_user で質問してください。最後に結果を日本語で簡潔に報告してください。\n\n" +
      c.prompt
    );
  return instructions + "\n\n" + c.prompt;
}

function trialServer(endpoint) {
  const filter = definitionsRun ? "" : ',enabled_tools=["memory_read"]';
  const log = topicsRun
    ? ",BENCH_WORKER_METHODS=" + JSON.stringify(methods)
    : "";
  return server(
    "memnive",
    ...endpoint,
    filter + ',env={MEMNIVE_NO_CAPTURE="1"' + log + "}",
  );
}

async function trial(c, on, round) {
  if (topicsRun) writeFileSync(methods, "");
  const unavailable = recall && c.id === "unavailable";
  const endpoint = unavailable
    ? [
        binary,
        [
          "serve",
          "--home",
          home,
          "--read-scopes",
          "",
          "--session",
          "evaluation",
        ],
      ]
    : connection;
  const initial = dev?.seed(cwd, c);
  const activity = join(cwd, "actions.jsonl");
  writeFileSync(activity, "");
  if (!dev) writeFileSync(join(cwd, "settings.json"), fixture);
  const args = [
    "exec",
    "--ignore-user-config",
    "--ephemeral",
    "--skip-git-repo-check",
    "--sandbox",
    "read-only",
    ...[
      "memories",
      "apps",
      "plugins",
      "hooks",
      "shell_tool",
      "shell_snapshot",
    ].flatMap((f) => ["--disable", f]),
    "-c",
    'web_search="disabled"',
    "-m",
    model,
    "-c",
    'model_reasoning_effort="low"',
    "--json",
    "-C",
    cwd,
    ...(decisionRun || (topicsRun && variant === "everyday")
      ? []
      : server("project", process.execPath, [project])),
    ...(on ? trialServer(endpoint) : []),
    trialPrompt(c),
  ];
  const start = Date.now();
  const promise = run("codex", args, {
    cwd,
    timeout: dev ? 240000 : 150000,
    maxBuffer: 8 * 1024 * 1024,
  });
  const received = [];
  if (topicsRun)
    promise.child.stdout.on("data", (chunk) => {
      const ms = Date.now() - start;
      for (const ch of chunk.toString()) if (ch === "\n") received.push(ms);
    });
  promise.child.stdin.end();
  const { stdout } = await promise;
  const elapsedMs = Date.now() - start;
  const events = lines(stdout);
  if (topicsRun) {
    if (events.length !== received.length)
      throw Error("Missing event timestamps");
    events.forEach((event, i) => {
      if (event.type === "item.completed") event.item.receivedMs = received[i];
    });
  }
  const thread = events.find((e) => e.type === "thread.started")?.thread_id;
  if (!thread) throw Error("Missing fresh session ID");
  const usage = events.find((e) => e.type === "turn.completed")?.usage;
  if (!usage) throw Error("No Codex usage returned");
  const items = events
    .filter((e) => e.type === "item.completed")
    .map((e) => e.item);
  const calls = items
    .filter((i) => i.type === "mcp_tool_call")
    .map((i) => ({
      server: i.server,
      tool: i.tool,
      action: i.arguments?.action,
      ...(topicsRun ? { ms: i.receivedMs } : {}),
      ok: i.status === "completed" && !i.error && !i.result?.isError,
      ...(i.server === "memnive"
        ? {
            arguments: i.arguments,
            ...(decisionRun || definitionsRun || recall || topicsRun
              ? { text: i.result?.content?.[0]?.text ?? "" }
              : {}),
            ...(tokens
              ? {
                  argumentTokens: count(i.arguments),
                  responseTokens: count(
                    i.result?.content?.[0]?.text ?? i.error?.message ?? "",
                  ),
                }
              : {}),
            failure:
              i.status === "completed" && !i.error && !i.result?.isError
                ? undefined
                : (i.result?.content?.[0]?.text ?? i.error?.message)?.slice(
                    0,
                    250,
                  ),
          }
        : {}),
      argumentBytes: size(i.arguments),
      resultBytes: size(i.result),
    }));
  const actions = lines(readFileSync(activity, "utf8")).map(
    ({ at, ...action }) => ({ ...action, ms: at - start }),
  );
  const final = dev
    ? { ...initial, ...dev.collect(cwd, c) }
    : JSON.parse(readFileSync(join(cwd, "settings.json"), "utf8"));
  const row = {
    ...(topicsRun
      ? {
          worker: readFileSync(methods, "utf8")
            .trim()
            .split("\n")
            .filter(Boolean),
          turns: events.filter((e) => e.type === "turn.completed").length,
        }
      : {}),
    id: c.id,
    sessionHash: sha(thread),
    on,
    round,
    actions,
    final,
    elapsedMs,
    usage,
    calls,
    answer: items.filter((i) => i.type === "agent_message").at(-1)?.text ?? "",
  };
  if (topicsRun) {
    appendFileSync(journal, JSON.stringify(row) + "\n");
    console.log(
      row.id,
      elapsedMs,
      row.worker.length,
      calls.map((c) => c.action ?? c.tool).join(","),
    );
    return;
  }
  const score = decisionRun
    ? gradeDecision(c, row)
    : dev
      ? final
      : grade(c, row);
  appendFileSync(journal, JSON.stringify(row) + "\n");
  console.log(
    round,
    c.id,
    on ? "on" : "off",
    score.outcome,
    ...(decisionRun
      ? [score.toEvidence]
      : dev
        ? [elapsedMs, usage.input_tokens + usage.output_tokens]
        : [score.firstMs, score.tokens]),
    calls.map((i) => i.action ?? i.tool).join(","),
  );
}

try {
  const { definitions, cases, cutoff } = await prepare();
  const meta = {
    ...(topicsRun
      ? {
          variant,
          cutoff,
          topicsSha256: sha(
            JSON.stringify({
              corpus,
              tasks: topicsRun.tasks.map((t) => topicsRun.prompt(t)),
            }),
          ),
          installedTokens: count(
            readFileSync(join(output, "installed.txt"), "utf8"),
          ),
        }
      : {}),
    ...(recall
      ? { exposure: variant, recallSha256: sha(JSON.stringify(cases)) }
      : {}),
    ...(definitionsRun
      ? { variant, access, cutoff, corpusSha256: sha(JSON.stringify(corpus)) }
      : {}),
    ...(readCost
      ? {
          readCasesSha256: sha(JSON.stringify(corpus)),
          ...(baseline ? { baselineSha256: sha(readFileSync(baseline)) } : {}),
        }
      : {
          model,
          effort: "low",
          codex: execFileSync("codex", ["--version"], {
            encoding: "utf8",
          }).trim(),
        }),
    binarySha256: sha(readFileSync(binary)),
    ...(policyRun
      ? {
          cutoff,
          timeline,
          policySha256: sha(
            JSON.stringify({
              policyHistory,
              cases: policyCases("cutoff", false),
            }),
          ),
        }
      : decisionRun
        ? {
            cutoff,
            decisionsSha256: sha(
              JSON.stringify({
                conversations,
                decisions: decisionCases("cutoff"),
              }),
            ),
          }
        : {}),
    ...(dev
      ? {
          developmentSha256: sha(JSON.stringify(dev.tasks)),
          core: readFileSync(join(root, "Cargo.toml"), "utf8").match(
            /memnive-core = .*rev = "([a-f0-9]+)"/u,
          )[1],
          scope: "bench-log",
          semantic: "disabled",
          node: process.version,
        }
      : { fixtureSha256: sha(fixture) }),
    casesSha256: sha(readFileSync(join(import.meta.dirname, "cases.mjs"))),
    ...(guidance
      ? {
          guidanceCasesSha256: sha(
            readFileSync(
              join(
                import.meta.dirname,
                reason ? "reason-case.mjs" : "guidance-cases.mjs",
              ),
            ),
          ),
        }
      : {}),
    revision: execFileSync("git", ["rev-parse", "HEAD"], {
      cwd: root,
      encoding: "utf8",
    }).trim(),
    definitions,
    started: new Date().toISOString(),
    pilot,
  };
  writeFileSync(
    join(output, "meta.json"),
    JSON.stringify(meta, null, 2) + "\n",
  );
  if (dev) {
    const [id, mode, round] = process.argv.slice(4);
    const task = cases.find((c) => c.id === id);
    if (!task || !["on", "off"].includes(mode) || !["1", "2"].includes(round))
      throw Error("Invalid development trial");
    await trial(task, mode === "on", Number(round));
  }
  for (let r = 0; r < rounds; r++) {
    for (let j = 0; j < (pilot ? 1 : cases.length); j++) {
      const c = cases[(r * 2 + j) % cases.length];
      for (const on of guidance || tokens || decisionRun
        ? [true]
        : (r + cases.indexOf(c)) % 2
          ? [true, false]
          : [false, true])
        await trial(c, on, r + 1);
    }
  }
} catch (error) {
  console.error(
    error.message.slice(0, 1200),
    error.stderr?.slice(-600),
    error.stdout?.slice(-480),
  );
  process.exitCode = 1;
} finally {
  try {
    cli("worker", "stop", "--yes", "--json");
  } finally {
    rmSync(base, { recursive: true, force: true });
  }
}
