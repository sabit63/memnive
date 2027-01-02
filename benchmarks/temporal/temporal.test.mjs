import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  realpathSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { basename, dirname, join, relative, win32 } from "node:path";
import test from "node:test";
import { DatabaseSync } from "node:sqlite";
import { idle } from "../run.mjs";
import { sha, models } from "../report.mjs";
import {
  agentTasks,
  corpus,
  fixture,
  input,
  projects,
  scopes,
  arms,
} from "./corpus.mjs";
import {
  agentPlan,
  codex,
  outsideRepo,
  trialPlan,
  parseAgentTurn,
  dryRun,
  judgeTrials,
  trialArms,
  trialMetrics,
} from "./agents.mjs";
import { routes, run, scoreSamples } from "./run.mjs";
import { replayIndex } from "./saved.mjs";
import { graphDiagnostics, report, score } from "./report.mjs";
import { tuning, distribution, density } from "./tuning/run.mjs";
import {
  configure,
  progressMonitor,
  withGeneration,
  inspect,
  load,
  localEnv,
  parseOptions,
  root,
  seed,
  runHome,
  save,
  version,
  withMcp,
} from "./runtime.mjs";
import { withVectors, header, provider, pack, unpack } from "./vectors.mjs";

const { records, events, links, tasks } = corpus;
const get = (id) => records.find((r) => r.id === id);
test("stable placement and IDs, synthetic dialogue, separate projects", () => {
  assert.deepEqual(fixture(), corpus);
  assert.notEqual(fixture("other").records[0].id, records[0].id);
  assert.equal(records.filter((r) => r.log).length, 1004);
  assert.equal(
    new Set(records.filter((r) => r.log).map((r) => r.conversation)).size,
    45,
  );
  assert.equal(new Set(records.map((r) => r.body)).size, records.length);
  assert.equal(new Set(records.map((r) => r.id)).size, records.length);
  assert.deepEqual(
    projects.map(
      (p) => records.filter((r) => !r.log && r.project === p).length,
    ),
    [30, 20],
  );
  assert.equal(tasks.length, 20);
  assert.equal(new Set(tasks.map((t) => t.id)).size, 20);
});
test("agent selection covers withdrawal, past reports and missing records without narrowing search", () => {
  assert.equal(tasks.length, 20);
  assert.deepEqual(
    agentTasks.map(({ project, scenario, past, evidence }) => [
      project,
      scenario,
      past,
      Boolean(evidence.length),
    ]),
    [
      ["port", "乗船", "now", true],
      ["port", "水位", "said", true],
      ["hall", "欠落館", "now", false],
    ],
  );
  assert(agentTasks[0].old.length > 0);
  assert(agentTasks.every((task) => tasks.includes(task)));
});
test("script anchors survive in the saved language and truth sets", () => {
  const splits = new Map();
  for (const e of events) {
    const { log, remember } = links[e.id];
    assert.deepEqual(
      log.map((id) => get(id).body),
      [e.question, e.response],
    );
    assert.equal(get(log[1]).speaker, "担当者");
    for (const k of e.keys) {
      assert(e.response.includes(k), e.id);
      if (e.memory) assert(get(remember).body.includes(k), e.id);
    }
    assert.equal(Boolean(e.memory), Boolean(remember));
    if (!remember) assert.deepEqual(e.claims, []);
    for (const c of e.claims) {
      assert(c.target && c.related && c.target !== c.related);
      for (const word of [c.target, c.related, c.text])
        assert(e.memory.includes(word), e.id + " " + word);
      assert(c.from <= e.at && (!c.to || c.from < c.to));
    }
  }
  for (const t of tasks) {
    if (splits.has(t.scenario)) assert.equal(splits.get(t.scenario), t.split);
    splits.set(t.scenario, t.split);
    const hits = records.filter(
      (r) => r.project === t.project && r.body.includes(t.query),
    );
    assert.equal(
      t.overlap,
      hits.some((r) => r.log) ? "log" : hits.length ? "remember" : "neither",
      t.id,
    );
    assert(t.question.includes(t.query));
    if (t.overlap === "remember")
      for (const key of t.required) {
        const e = events.find((e) => e.id === key);
        assert(
          e.claims.some((c) => c.text.includes(t.query)),
          key,
        );
      }
    if (t.past === "said") {
      assert(t.forbidden && t.old.length);
      assert(t.old.every((id) => get(id).at > Date.parse(t.asOf)));
    }
    assert.equal(t.asOf === null, t.past === "now");
    assert.equal(t.evidence.length === 0, t.expected.includes("記録なし"));
    for (const set of t.evidence) {
      assert.equal(set.length, t.required.length);
      for (const id of set) {
        const record = get(id);
        assert.equal(t.project, record.project);
        assert(!t.old.includes(id));
        if (t.past === "said") assert(record.at <= Date.parse(t.asOf));
      }
    }
    for (const id of t.required) {
      const event = events.find((e) => e.id === id);
      assert.equal(event.profile, t.scenario);
      if (t.past === "valid")
        assert(
          event.claims.some(
            (c) =>
              Date.parse(c.from) <= Date.parse(t.asOf) &&
              (!c.to || Date.parse(c.to) > Date.parse(t.asOf)),
          ),
        );
      assert(
        event.keys.every((k) => t.expected.includes(k)),
        t.id,
      );
    }
  }
});
test("only the projected text and fixed claims enter the seed", () => {
  for (const arm of arms) {
    const rows = Object.values(input(arm)).flat();
    assert.equal(rows.length, arm === "B" ? 1004 : 1054);
    for (const row of rows) {
      assert.deepEqual(Object.keys(row), [
        "body",
        "speaker",
        "log",
        "conversation",
        "at",
        "claims",
      ]);
      if (row.log || arm !== "fixed") assert.deepEqual(row.claims, []);
    }
    assert.equal(JSON.stringify(rows).includes(links.a1.log[0]), false);
  }
  assert(
    !input("fixed").port.some((r) =>
      r.claims.some((c) => c.text.includes("青箱")),
    ),
  );
});
test("both generation recipes restrict generation to the knowledge Scopes", async () => {
  for (const [arm, names] of [
    ["luna", projects],
    ["haiku", projects],
    ["luna", tuning.projects],
  ]) {
    const calls = [];
    const items = names.flatMap((p) =>
      scopes(p).map((name, i) => ({
        name,
        scopeId: name,
        logOf: i ? p : null,
      })),
    );
    await configure(
      async (...args) => {
        calls.push(args);
        if (args[1] === "test") return { status: "passed" };
        return { items: args[1] === "scope" ? items : [] };
      },
      "http://127.0.0.1:1",
      arm,
      () => {},
      undefined,
      names,
    );
    const changes = calls
      .filter((c) => c[2] === "update")
      .map((c) => JSON.parse(c[4]));
    assert.deepEqual(
      changes.filter((c) => c.allowGeneration).map((c) => c.scopeId),
      names,
    );
    assert(changes.every((c) => c.allowEmbedding));
    assert(
      calls.some((c) =>
        c.includes(arm === "luna" ? "gpt-6-luna" : "claude-haiku-5-5"),
      ),
    );
    assert(
      calls.some((c) =>
        ["0.73", "0.85", "text-embedding-bge-m3", "1500", "1024"].every((x) =>
          c.includes(x),
        ),
      ),
    );
  }
});
test("temporal generation waits for pending and running work alongside marked failures", async () => {
  const items = [
    { name: "work", scopeId: "work" },
    { name: "work-log", scopeId: "log", logOf: "work" },
  ];
  const mark = (stage, code) => ({
    kind: "llm",
    stage,
    blocked: { code, values: { count: 1 } },
    pending: { count: 0 },
    running: false,
  });
  const entity = mark("entity", "INVALID_RESPONSE");
  const run = (arm, status) =>
    configure(
      async (...args) => {
        if (args[1] === "test") return { status: "passed" };
        if (args[2] === "ls") return { items };
        if (args[2] === "status")
          return { items: args.at(-1) === "work" ? status() : [] };
      },
      "offline",
      arm,
      () => {},
      undefined,
      ["work"],
    );
  let polls = 0;
  await run("luna", () => {
    polls++;
    assert(polls <= 4, "failure marks kept an empty queue active");
    return [
      mark("plan", "INPUT_TOO_LARGE"),
      mark("contents", "INPUT_REJECTED"),
      {
        ...entity,
        pending: { count: Number(polls === 1) },
        running: polls === 2,
      },
    ];
  });
  assert.equal(polls, 4);
  assert.throws(() => idle([entity], ["llm"]), /INVALID_RESPONSE/u);
  await assert.rejects(
    run(null, () => [entity]),
    /INVALID_RESPONSE/u,
  );
  await assert.rejects(
    run("haiku", () => [{ ...entity, kind: "vector" }]),
    /INVALID_RESPONSE/u,
  );
  await assert.rejects(
    run("haiku", () => [
      { ...entity, blocked: { code: "INVALID_RESPONSE", values: {} } },
    ]),
    /INVALID_RESPONSE/u,
  );
  for (const code of ["AUTHENTICATION_FAILED", "SCOPE_PERMISSION_REQUIRED"])
    await assert.rejects(
      run("haiku", () => [entity, mark("plan", code)]),
      new RegExp(code, "u"),
    );
});

test("common routes and independent agent and blind judge plans", async () => {
  const r = routes(tasks[0]);
  assert.deepEqual(Object.keys(r), [
    "main",
    "paraphrase",
    "timeline",
    "represented",
  ]);
  assert.deepEqual(r.represented.kinds, ["memory", "claim"]);
  assert(r.represented.includeRepresented && r.timeline.timeline);
  assert.deepEqual(await dryRun(), {
    trials: 18,
    sessions: 2,
    reviewed: 3,
    disagreements: 1,
  });
  assert(!trialArms.includes("fixed"));
});

const codexOutput = readFileSync(
  join(import.meta.dirname, "codex-a.jsonl"),
  "utf8",
);

test("arm A keeps exec and built-in MCP calls separate from retrieval", () => {
  const turn = parseAgentTurn(codexOutput);
  assert.deepEqual(turn.calls, []);
  assert.equal(turn.sessionReady, null);
  assert.match(turn.answer, /確認できません。$/u);
  assert.equal(turn.usage.output_tokens, 123);
  assert.equal(turn.otherMcpCount, 2);
  assert.deepEqual(
    turn.otherMcpCalls.map((c) => [c.server, c.tool]),
    [
      ["codex", "list_mcp_resources"],
      ["codex", "list_mcp_resource_templates"],
    ],
  );
  assert.equal(turn.execCount, 2);
  assert.deepEqual(
    turn.execCalls.map((c) => c.id),
    ["item_1", "item_2"],
  );
});

test("only memnive reads affect session order and the six-call budget", () => {
  const events = codexOutput.trim().split("\n");
  const reads = Array.from({ length: 6 }, (_, i) => ({
    id: "read" + i,
    type: "mcp_tool_call",
    server: "memnive",
    tool: "memory_read",
    arguments: { action: i ? "search" : "session" },
  }));
  events.splice(
    -2,
    0,
    ...reads.flatMap((item) => [
      JSON.stringify({ type: "item.started", item }),
      JSON.stringify({
        type: "item.completed",
        item: { ...item, status: "completed" },
      }),
    ]),
  );
  const turn = parseAgentTurn(events.join("\n"));
  assert.equal(turn.sessionReady, true);
  assert.equal(turn.calls.length, 6);
  assert.equal(turn.otherMcpCount, 2);
  assert.equal(turn.execCount, 2);
  assert.equal(trialMetrics(tasks[0], turn.calls, {}).overBudget, false);
});

test("answer and judge run outside the repository and clean up their working directories", async (t) => {
  const folder = temporary(t);
  save(join(folder, "answers.json"), [{ id: 1 }]);
  writeFileSync(
    join(folder, "codex"),
    `#!${process.execPath}
import fs from "node:fs";
const cwd = fs.realpathSync.native(process.cwd());
const arg = fs.realpathSync.native(process.argv[process.argv.indexOf("-C")+1]);
const files = fs.readdirSync(cwd);
const input = fs.readFileSync(0,"utf8");
const text = JSON.stringify({cwd, arg, files, input});
console.log(JSON.stringify({type:"item.completed", item:{type:"agent_message", text}}));
console.log(JSON.stringify({type:"turn.completed"}));
`,
    { mode: 0o700 },
  );
  const env = { PATH: folder, BENCH_CODEX_HOME: folder };
  const dirs = new Set();
  for (const options of [{ question: "質問" }, { folder }]) {
    const { answer } = await codex("test", options, env);
    const { cwd, arg, files, input } = JSON.parse(answer);
    assert.equal(relative(cwd, arg), "");
    assert(outsideRepo(root, dirname(cwd)));
    assert(!existsSync(cwd));
    assert.deepEqual(files, options.folder ? ["answers.json"] : []);
    assert.equal(
      input,
      options.question ?? readFileSync(join(folder, "answers.json"), "utf8"),
    );
    dirs.add(cwd);
  }
  assert.equal(dirs.size, 2);
});

test("Windows temp paths resolve short names before comparing repository boundaries", () => {
  const repo = "C:\\Users\\Runner Admin\\Repo";
  const resolve = (p) => p.replace("RUNNER~1", "Runner Admin");
  const outside = (p) => outsideRepo(repo, p, win32, resolve);
  assert.equal(outside("c:\\users\\runner admin\\REPO"), null);
  assert.equal(outside("C:\\Users\\RUNNER~1\\repo\\Temp"), null);
  for (const p of [
    "C:\\Users\\RUNNER~1\\Repo-other",
    "D:\\Temp",
    "C:\\Users\\Runner Admin",
  ])
    assert.equal(outside(p), resolve(p));
});

test("Codex gets separate answer and judgment timeouts", async (t) => {
  const pass = temporary(t);
  const folder = join(pass, "input");
  save(join(folder, "answers.json"), []);
  const timeouts = [];
  let stdout = codexOutput;
  const run = (_command, _args, { timeout }) => {
    timeouts.push(timeout);
    return { child: { stdin: { end() {} } }, stdout };
  };
  for (const options of [{ question: "質問" }, { folder }])
    await codex("test", options, { BENCH_CODEX_HOME: pass }, run);
  assert.deepEqual(timeouts, [5 * 60_000, 60 * 60_000]);
  // A judgment whose CLI events cannot be read keeps the raw output.
  stdout = "not json";
  await assert.rejects(
    codex("test", { folder }, { BENCH_CODEX_HOME: pass }, run),
  );
  const kept = readdirSync(pass).filter((name) => name.startsWith("invalid-"));
  assert.equal(kept.length, 1);
  assert.equal(readFileSync(join(pass, kept[0]), "utf8"), "not json");
});

test("temporal commands keep consent separate from the output and graph directories", async (t) => {
  const storage = temporary(t);
  const output = join(storage, "fresh results");
  const paths = [
    "--output",
    relative(process.cwd(), output),
    "--storage",
    relative(process.cwd(), storage),
  ];
  for (const mode of ["record", "replay"]) {
    assert.deepEqual(parseOptions([mode, "D", "luna", ...paths], "paid"), {
      positionals: [mode, "D", "luna"],
      consent: false,
      output,
      storage,
    });
  }
  await assert.rejects(run(["generate", "luna", ...paths]));
  await assert.rejects(run(["record", "--output"]));
  await assert.rejects(run(["replay", "--output", ""]));
  const summary = join(output, "luna-generation.json");
  save(summary, { existing: true });
  await assert.rejects(
    run(["generate", "luna", "--paid", ...paths], {
      // A missing vector file also prevents generation if the guard regresses.
      file: join(storage, "missing.json"),
    }),
    /Generation already saved/u,
  );
  assert.deepEqual(load(summary), { existing: true });
});

test("an isolated agent rerun shares only its own answers, judgments and report", async (t) => {
  const output = join(temporary(t), "fresh results");
  const args = ["--output", output];
  assert.throws(() => agentPlan(["answers", ...args]));
  const answers = agentPlan(["answers", "--use-quota", ...args]);
  const judge = agentPlan(["judge", ...args, "--use-quota"]);
  assert.deepEqual(answers.plans, judge.plans);
  assert.equal(judge.dir, join(output, "agents"));
  const trials = answers.plans.flatMap(({ trials }) => trials);
  assert.deepEqual(
    [...new Set(trials.map(({ trial }) => trial.arm))],
    trialArms,
  );
  const samples = trials.map(({ trial, task, file }) => {
    assert.equal(dirname(file), judge.dir);
    return {
      ...trial,
      task,
      answer: basename(file),
      metrics: trialMetrics(task, [], {}),
    };
  });
  const summary = await judgeTrials(
    samples,
    join(judge.dir, "judge"),
    (folder) => ({
      answer: JSON.stringify(
        load(join(folder, "answers.json")).map(({ id }) => ({
          id,
          correct: true,
          uncertain: false,
          staleHistory: false,
          staleAdopted: false,
          unsupported: false,
        })),
      ),
    }),
  );
  const { model, effort, trialPrompt } = summary;
  for (const [i, { file }] of trials.entries())
    save(file, {
      ...version,
      ...samples[i],
      settings: { model, effort, trialPrompt },
    });
  execFileSync(process.execPath, [
    join(import.meta.dirname, "agents.mjs"),
    "judge",
    ...args,
  ]);
  assert.deepEqual(load(join(judge.dir, "report.json")), summary);
});

test("standard trials stay distinct through storage, blinded review and paired counts", async (t) => {
  const output = temporary(t);
  const questions = Array.from({ length: 50 }, (_, i) => ({
    ...agentTasks[0],
    id: "q" + i,
  }));
  const plan = trialArms.flatMap((arm) => trialPlan(arm, questions, output));
  assert.equal(plan.length, 600);
  for (const { trial, file } of plan)
    save(file, {
      ...trial,
      answer: basename(file),
      metrics: trialMetrics(questions[0], [], {}),
    });
  const trials = plan.map(({ file, task }) => ({ ...load(file), task }));
  const batches = [];
  const summary = await judgeTrials(trials, output, (folder) => {
    const items = load(join(folder, "answers.json"));
    batches.push(items.map((item) => item.回答));
    return {
      answer: JSON.stringify(
        items.map(({ id, 回答 }) => ({
          id,
          correct:
            !["D-q0-2.json", "haiku-q0-2.json"].includes(回答) &&
            (回答 !== "luna-q0-1.json" || batches.length === 2),
          uncertain: false,
          staleHistory: false,
          staleAdopted: false,
          unsupported: false,
        })),
      ),
    };
  });
  assert.equal(batches.length, 2);
  assert.equal(new Set(batches[0]).size, 600);
  assert.deepEqual(batches[1].sort(), [
    "D-q0-1.json",
    "D-q0-2.json",
    "luna-q0-1.json",
    "luna-q0-2.json",
  ]);
  assert.equal(summary.rows.length, 600);
  assert.equal(summary.disagreements.count, 1);
  assert.equal(summary.disagreements.items[0].attempt, 1);
  const luna = summary.summaries.find(
    (r) => r.arm === "luna" && r.by === "all",
  );
  assert.equal(luna.n, 100);
  assert.equal(luna.correct, 99);
  const pair = summary.pairs.find(
    (r) => r.arm === "luna" && r.by === "all" && r.metric === "correct",
  );
  assert.equal(pair.n, 100);
  assert.deepEqual(pair.better, ["q0-2"]);
  assert.deepEqual(pair.worse, ["q0-1"]);
  assert.deepEqual(await judgeTrials(trials, output), summary);
  // Shuffling must not rely on input order to break ties between attempts.
  const reversed = await judgeTrials(trials.toReversed(), output);
  assert.deepEqual(reversed.rows.toReversed(), summary.rows);
});

test("both blinded passes exclude history and report differing judgments separately", async (t) => {
  const task = tasks[0],
    output = temporary(t);
  const trials = trialArms.map((arm, i) => ({
    arm,
    id: task.id,
    task,
    answer: "回答" + i + " c_" + "f".repeat(32) + "_123",
    calls: [{ text: "探索履歴", ref: "secret" }],
    metrics: trialMetrics(task, [], {}),
  }));
  const judged = [];
  const summary = await judgeTrials(trials, output, (folder) => {
    assert.deepEqual(readdirSync(folder), ["answers.json"]);
    const path = join(folder, "answers.json");
    const content = readFileSync(path, "utf8");
    assert.doesNotMatch(content, /c_ffff|secret|探索履歴|calls|ref/u);
    const items = JSON.parse(content);
    for (const item of items) {
      assert.deepEqual(Object.keys(item), [
        "id",
        "基準日",
        "質問",
        "時点の種類",
        "期待する結論",
        "誤採用禁止",
        "回答",
      ]);
      assert.equal(item.期待する結論, task.expected);
      assert.equal(item.誤採用禁止, task.forbidden);
    }
    judged.push(items.map((item) => item.回答.slice(0, 3)));
    return {
      ...parseAgentTurn(codexOutput),
      answer: JSON.stringify(
        items
          .map(({ id, 回答 }) => ({
            id,
            correct:
              !/回答[45]/u.test(回答) ||
              (judged.length === 2 && 回答.startsWith("回答4")),
            // The second pass resolves this uncertainty without a dispute.
            uncertain: judged.length === 1 && 回答.startsWith("回答0"),
            staleHistory: false,
            staleAdopted: false,
            unsupported: false,
          }))
          .reverse(),
      ),
    };
  });
  assert.deepEqual([...judged[0]].sort(), [
    "回答0",
    "回答1",
    "回答2",
    "回答3",
    "回答4",
    "回答5",
  ]);
  assert.deepEqual([...judged[1]].sort(), ["回答0", "回答3", "回答4", "回答5"]);
  assert.equal(summary.disagreements.count, 1);
  const [dispute] = summary.disagreements.items;
  assert.equal(dispute.answer, trials[4].answer);
  assert.deepEqual(dispute.changed, ["correct"]);
  assert(!dispute.first.correct && dispute.second.correct);
  const luna = summary.summaries.find(
    (r) => r.by === "all" && r.arm === "luna",
  );
  assert.equal(luna.correct, 0);
  assert.equal(luna.disagreed, 1);
  assert.equal(luna.reviewed, 1);
  for (const pass of ["first", "second"]) {
    const saved = JSON.parse(
      readFileSync(join(output, pass, "output.json"), "utf8"),
    );
    assert.equal(saved.execCount, 2);
    assert.equal(saved.otherMcpCount, 2);
    assert.equal(saved.usage.output_tokens, 123);
  }
  assert.deepEqual(
    await judgeTrials(trials, output, () => assert.fail("rejudged")),
    summary,
  );
});

test("a batch must return exactly one complete verdict for every anonymous id", async (t) => {
  const task = tasks[0];
  const trials = ["A", "B"].map((arm) => ({
    arm,
    id: task.id,
    task,
    answer: "回答",
    metrics: trialMetrics(task, [], {}),
  }));
  const value = {
    id: 1,
    correct: true,
    staleHistory: false,
    staleAdopted: false,
    unsupported: false,
    uncertain: false,
  };
  const output = temporary(t);
  const first = join(output, "first");
  const invalid = [
    "[{",
    JSON.stringify([value]),
    JSON.stringify([value, value]),
    JSON.stringify([value, { ...value, id: 2, correct: 1 }]),
  ];
  for (const answer of invalid) {
    await assert.rejects(
      judgeTrials(trials, output, () => ({ answer })),
      answer === "[{" ? SyntaxError : assert.AssertionError,
    );
    assert(!existsSync(join(first, "output.json")));
  }
  const raw = readdirSync(first)
    .filter((name) => name.startsWith("invalid-"))
    .map((name) => readFileSync(join(first, name), "utf8"));
  assert.deepEqual(raw.sort(), invalid.sort());
  await assert.rejects(
    judgeTrials(trials, output),
    /Missing saved judgment output/u,
  );
});
test("coverage requires all parts, separates refs, stale hits and refused calls", () => {
  const t = tasks.find((t) => t.id === "bridge");
  const [a, b] = t.required.map((id) => links[id]);
  const index = {};
  function hit(kind, id, body = "") {
    const ref = kind + "_" + sha(id).slice(0, 32);
    index[ref] = [id];
    return (
      "## 1. " +
      (kind === "c" ? "Claim" : "Memory") +
      "\nRef: `" +
      ref +
      "`\n" +
      (body ? "> " + body + "\n" : "")
    );
  }
  const call = (text) => ({
    args: { action: "search" },
    text,
    tokens: 2,
    ms: 1,
  });
  const first = call(hit("c", a.remember, "腕章を提示") + hit("m", b.remember));
  const second = call(hit("m", b.log[1], get(b.log[1]).body));
  const denied = {
    ...call("Unknown Scope name"),
    args: { scopes: ["hall"] },
    isError: true,
  };
  const result = score(t, [first, second, denied], index);
  assert(
    !result.first &&
      result.final &&
      !result.direct &&
      result.claim &&
      result.reference &&
      result.log,
  );
  assert.equal(result.denied, 1);
  assert.equal(score(t, [first], index, true).rank, null);
  const old = tasks[0].old.at(-1);
  assert(
    score(tasks[0], [call(hit("m", old, get(old).body))], index).staleCandidate,
  );
  const row = {
    ...result,
    id: t.id,
    arm: "D",
    route: "main",
    split: t.split,
    scenario: t.scenario,
    overlap: t.overlap,
    past: t.past,
    embedding: "replay",
  };
  const compared = report([
    row,
    { ...row, arm: "fixed", first: true, final: false },
  ]);
  assert.deepEqual(compared.pairs[0].better, [t.id]);
  assert.deepEqual(compared.pairs[1].worse, [t.id]);
  assert.equal(compared.summaries[0].searchP95, 1);
});
function temporary(t) {
  const temp = mkdtempSync(join(root, ".t"));
  t.after(() => rmSync(temp, { recursive: true, force: true }));
  return temp;
}
test("replay rejects missing input and mismatched metadata, even after HTTP fallback", async (t) => {
  const file = join(temporary(t), "vectors.json");
  const vector = Array(1024).fill(0.5);
  const entries = { [sha("港")]: pack(vector) };
  const cache = { header, entries, hash: sha(JSON.stringify(entries)) };
  assert.deepEqual(unpack(entries, "港"), vector);
  assert.throws(() => pack([1]));
  writeFileSync(file, JSON.stringify(cache));
  await assert.rejects(
    withVectors(
      "replay",
      async ({ endpoint }) => {
        const post = (input) =>
          fetch(endpoint, {
            method: "POST",
            body: JSON.stringify({ model: provider.model, input: [input] }),
          });
        assert.deepEqual(
          (await (await post("港")).json()).data[0].embedding,
          vector,
        );
        assert.equal((await post("未記録")).status, 400);
      },
      file,
    ),
    /Missing replay vector/u,
  );
  for (const bad of [
    { hash: "bad" },
    { header: { ...header, provider: { ...provider, model: "other" } } },
  ]) {
    writeFileSync(file, JSON.stringify({ ...cache, ...bad }));
    await assert.rejects(
      withVectors("replay", () => {}, file),
      assert.AssertionError,
    );
  }
});
test(
  "restore the fixed database and verify evidence, dates, positions and profiles",
  { skip: !existsSync(seed) },
  (t) => {
    const home = temporary(t),
      restored = temporary(t),
      file = join(home, "copy.db");
    const run = (cwd, args, data) =>
      execFileSync(seed, args, {
        input: data,
        cwd,
        env: localEnv(cwd),
        timeout: 60000,
      });
    run(home, [], JSON.stringify(input("fixed")));
    const config = JSON.parse(
      readFileSync(join(home, ".memnive", "config.json")),
    );
    assert(
      Object.values(config.scopePermissions).every(
        (p) => p.logOf && !p.allowGeneration,
      ),
    );
    run(home, ["backup", file]);
    run(restored, ["restore", file]);
    const before = inspect(
      join(home, ".memnive", "data", "memory.sqlite3"),
      "fixed",
    );
    const after = inspect(
      join(restored, ".memnive", "data", "memory.sqlite3"),
      "fixed",
    );
    assert.deepEqual(after, before);
    assert.deepEqual(after.usage, []);
    assert.equal(after.claims, 56);
  },
);

test(
  "offline Worker reuses a saved graph and replays all observed inputs without generation",
  { skip: !existsSync(seed) },
  async (t) => {
    const storage = temporary(t),
      arm = "luna",
      home = temporary(t);
    const path = join(storage, arm, "graph.db");
    const meta = join(storage, arm, "meta.json");
    const options = { cwd: home, env: localEnv(home), timeout: 60000 };
    // A fixed graph stands in for the paid extraction step only.
    execFileSync(seed, [], {
      ...options,
      input: JSON.stringify(input("fixed")),
    });
    const config = JSON.parse(
      readFileSync(join(home, ".memnive", "config.json")),
    );
    const vectorFile = join(storage, "test-vectors.json");
    const ask = (home) =>
      withMcp(home, "port", async ({ read }) => {
        const { text } = await read(routes(tasks[0]).main);
        assert.match(text, /Semantic search: available/u);
        assert.match(text, /## \d+\. Claim/u);
        return text;
      });
    const result = await withVectors("probe", async (vectors) => {
      const snapshot = await runHome("fixed", vectors, ask);
      const entries = vectors.entries;
      save(vectorFile, { header, entries, hash: sha(JSON.stringify(entries)) });
      return snapshot;
    });
    assert.equal(result.generationCalls, 0);

    mkdirSync(join(storage, arm));
    execFileSync(seed, ["backup", path], options);
    save(meta, {
      ...version,
      config,
      model: models[arm],
      dbHash: sha(readFileSync(path)),
    });
    const replay = await withVectors(
      "replay",
      (v) => runHome(arm, v, ask, { storage }),
      vectorFile,
    );
    assert.equal(replay.generationCalls, 0);
    assert.equal(
      Object.keys(replay.refs).length,
      Object.keys(result.refs).length,
    );

    let failedHome;
    await assert.rejects(
      withVectors(
        "replay",
        (v) =>
          runHome(
            arm,
            v,
            async (home) => {
              failedHome = home;
              await withMcp(home, "port", ({ read }) =>
                read({ action: "search", query: "未記録の問い合わせ" }),
              );
            },
            { storage },
          ),
        vectorFile,
      ),
      /Missing replay vector/u,
    );
    assert(failedHome);
    assert(!existsSync(failedHome));
  },
);

test("record saves the configured bge-m3 model and float32 response for replay", async (t) => {
  const file = join(temporary(t), "recorded.json");
  const send = globalThis.fetch;
  const upstream = t.mock.method(globalThis, "fetch", async (url, options) => {
    assert.equal(url, "http://127.0.0.1:5455/v1/embeddings");
    const request = JSON.parse(options.body);
    assert.equal(request.model, "text-embedding-bge-m3");
    assert.deepEqual(request.input, ["桟橋"]);
    return Response.json({
      model: request.model,
      data: [{ index: 0, embedding: Array(1024).fill(0.25) }],
    });
  });
  const embed = async ({ endpoint }) => {
    const response = await send(endpoint, {
      method: "POST",
      body: JSON.stringify({ model: provider.model, input: ["桟橋"] }),
    });
    assert.equal(response.status, 200);
    return response.json();
  };
  const live = await withVectors("record", embed, file);
  const stored = JSON.parse(readFileSync(file));
  assert.equal(stored.header.provider.dimensions, 1024);
  assert.equal(stored.header.provider.model, "text-embedding-bge-m3");
  assert.deepEqual(await withVectors("replay", embed, file), live);
  assert.equal(upstream.mock.callCount(), 1);
  const agentFile = join(temporary(t), "agent.json");
  assert.deepEqual(await withVectors("live", embed, agentFile), live);
  assert(!existsSync(agentFile));
});

test("generated arms read shared vectors but record only their own inputs and validate both files", async (t) => {
  const storage = temporary(t);
  const file = join(storage, "vectors.json");
  const sample = (value) => Array(provider.dimensions).fill(value);
  const shared = { [sha("共通")]: pack(sample(0.25)) };
  save(file, { header, entries: shared, hash: sha(JSON.stringify(shared)) });
  const before = readFileSync(file);
  const send = globalThis.fetch;
  const upstream = t.mock.method(globalThis, "fetch", async (url, options) => {
    assert.equal(url, header.endpoint);
    const { model, input } = JSON.parse(options.body);
    return Response.json({
      model,
      data: input.map((s, index) => ({
        index,
        embedding: sample(s === "共通" ? 0.25 : 0.5),
      })),
    });
  });
  for (const arm of ["luna", "haiku"]) {
    const dir = join(storage, arm);
    mkdirSync(dir);
    const graph = { arm, dir };
    const local = join(dir, "vectors.json");
    const embed = async ({ endpoint }) => {
      const response = await send(endpoint, {
        method: "POST",
        body: JSON.stringify({ model: provider.model, input: ["共通", arm] }),
      });
      assert.equal(response.status, 200);
      return response.json();
    };
    await assert.rejects(withVectors("replay", embed, file, graph), {
      code: "ENOENT",
    });
    const recorded = await withVectors("record", embed, file, graph);
    assert.deepEqual(readFileSync(file), before);
    const saved = JSON.parse(readFileSync(local));
    assert.deepEqual(Object.keys(saved.entries), [sha(arm)]);
    assert.deepEqual(await withVectors("replay", embed, file, graph), recorded);
    for (const bad of [
      { hash: "wrong" },
      { header: { ...saved.header, digest: "wrong" } },
      {
        header: { ...saved.header, provider: { ...provider, dimensions: 12 } },
      },
      { header: { ...saved.header, generationModel: "wrong" } },
    ]) {
      writeFileSync(local, JSON.stringify({ ...saved, ...bad }));
      await assert.rejects(
        withVectors("replay", embed, file, graph),
        assert.AssertionError,
      );
    }
  }
  assert.equal(upstream.mock.callCount(), 2);
});

test("notes cover surrounding utterances and preserve event order", () => {
  const lengths = events
    .filter((e) => e.memory)
    .map((e) => [...e.memory].length)
    .sort((a, b) => a - b);
  assert(Math.abs(lengths.reduce((a, b) => a + b) / lengths.length - 330) < 10);
  assert(Math.abs((lengths[24] + lengths[25]) / 2 - 270) < 10);
  assert.equal(events.filter((e) => e.claims.length > 1).length, 7);
  assert.equal(events.filter((e) => e.memory && !e.claims.length).length, 1);
  assert.equal(events.filter((e) => !e.memory).length, 2);
  for (const seed of [corpus.seed, "alternate"]) {
    const data = fixture(seed);
    const rows = new Map(data.records.map((r) => [r.id, r]));
    const last = new Map();
    for (const e of data.events) {
      const { log, sources, remember } = data.links[e.id];
      const ask = rows.get(log[0]),
        reply = rows.get(log[1]);
      assert(ask.at > (last.get(e.room) ?? 0) && ask.at < reply.at);
      last.set(e.room, reply.at);
      if (!remember) {
        assert.deepEqual(sources, []);
        continue;
      }
      const context = sources.map((id) => rows.get(id));
      const note = rows.get(remember);
      assert(
        context.every(
          (r) => r.log && r.project === note.project && r.at < note.at,
        ),
      );
      assert(
        context.some(
          (r) => r.conversation === ask.conversation && r.at < ask.at,
        ),
      );
      assert(context.some((r) => r.at > reply.at));
      assert.equal(
        new Set(context.map((r) => r.conversation)).size,
        e.previous ? 2 : 1,
      );
    }
  }
});
test("only historical questions get an asOf route, with the appropriate clock", () => {
  assert.equal(tasks.flatMap((t) => Object.keys(routes(t))).length, 86);
  for (const task of tasks) {
    const { main, asOf } = routes(task);
    if (task.past === "now") assert.equal(asOf, undefined);
    else if (task.past === "valid")
      assert.deepEqual(asOf, { ...main, validAt: task.asOf });
    else assert.deepEqual(asOf, { ...main, observedPeriod: { to: task.asOf } });
  }
});
test("saved B, C, D and fixed responses reproduce every reported row", () => {
  const dir = join(
    import.meta.dirname,
    "results",
    "replay",
    "2027-01-01T15-17-32.582Z",
  );
  const { rows } = load(join(dir, "report.json"));
  for (const arm of ["B", "C", "D", "fixed"]) {
    const saved = load(join(dir, arm + ".json"));
    const { refs } = replayIndex(saved);
    assert.deepEqual(
      scoreSamples(arm, saved.embedding, saved.samples, refs),
      rows.filter((row) => row.arm === arm),
      arm,
    );
  }
});

test("Claim sources without event keys cannot establish evidence", () => {
  const task = tasks.find((t) => t.id === "night");
  const ref = "c_" + sha("question").slice(0, 32);
  const refs = { [ref]: [links.a3.log[0]] };
  const text = "西門集合を撤回し、時計塔へ移した。";
  const call = {
    args: { action: "search" },
    text: "## 1. Claim\nRef: `" + ref + "`\n> " + text,
    tokens: 1,
  };
  assert.equal(score(task, [call], refs).final, false);
  assert.deepEqual(
    graphDiagnostics(refs, { [ref]: text }, [task]).eval.missing,
    ["a3"],
  );
  refs[ref].push(links.a3.remember);
  assert(score(task, [call], refs).claim);
});

test("Memory sections accumulate keys only within the same record and channel", () => {
  const task = tasks.find((t) => t.id === "night");
  const refs = {};
  function section(id, body, continued = false) {
    const ref = "m_" + sha(id).slice(0, 32);
    refs[ref] = [id];
    return (
      (continued ? "## 2. Memory (continued)" : "## 1. Memory") +
      "\nRef: `" +
      ref +
      "`\n> " +
      body +
      "\n"
    );
  }
  const call = (text) => ({ args: { action: "get" }, text, tokens: 1 });
  const id = links.a3.log[1];
  const start = section(id, "西門集合を撤回し、");
  const end = section(id, "時計塔へ移した。", true);
  const later = score(task, [call(start), call(end)], refs);
  assert(!later.first && later.final && later.direct && later.log);
  assert.equal(later.rank, null);
  const same = score(task, [call(start + end)], refs);
  assert(same.first && same.direct);
  assert.equal(same.rank, 2);
  assert.equal(same.noise, 0);
  assert.equal(later.noise, 1);
  const note = section(links.a3.remember, "時計塔へ移した。");
  assert.equal(score(task, [call(start + note)], refs).final, false);
  const claim = "c_" + sha("change").slice(0, 32);
  refs[claim] = [links.a3.remember];
  const withdrawal = "## 2. Claim\nRef: `" + claim + "`\n> 西門集合を撤回";
  assert.equal(score(task, [call(note + withdrawal)], refs).final, false);
});

test("preview fences preserve embedded backticks and reject malformed lines", () => {
  const task = tasks.find((t) => t.id === "night");
  const id = links.a3.remember;
  const ref = "m_" + sha(id).slice(0, 32);
  const prefix = "- `" + ref + "` `2024-07-01` Speaker: `記録係` ";
  const evaluate = (text) =>
    score(
      task,
      [{ args: { action: "search" }, text: prefix + text, tokens: 1 }],
      { [ref]: [id] },
    );
  assert(evaluate("``西門から `時計塔` へ変更``").first);
  assert(evaluate("``` ``西門``から時計塔へ ```").first);
  assert.throws(
    () => evaluate("`西門`\n" + prefix + "``時計塔`"),
    assert.AssertionError,
  );
});

test("a visible excerpt of a long response must contain the event keys", (t) => {
  const task = tasks.find((t) => t.id === "gaugeNow");
  const id = links.b2.log[1];
  const record = get(id);
  const body = record.body;
  t.after(() => {
    record.body = body;
  });
  record.body = "機器の検査結果です。".repeat(35) + body;
  const ref = "m_" + sha(id).slice(0, 32);
  const evaluate = (excerpt) =>
    score(
      task,
      [
        {
          args: { action: "search" },
          text: "## 1. Memory\nRef: `" + ref + "`\n> …" + excerpt + "…",
          tokens: 1,
        },
      ],
      { [ref]: [id] },
    );
  const hit = evaluate(record.body.slice(record.body.indexOf("四月")));
  assert(hit.first && hit.log && hit.direct && !hit.reference);
  const miss = evaluate(record.body.slice(record.body.indexOf("8センチ")));
  assert(!miss.first && !miss.log && miss.reference);
});

test("newer memory previews expose evidence without adding a ranked candidate", () => {
  const task = tasks.find((t) => t.id === "night");
  const id = links.a3.remember;
  const ref = "m_" + sha(id).slice(0, 32);
  const call = {
    args: { action: "search" },
    text:
      "- `" +
      ref +
      "` `2024-07-01` Speaker: `記録係` `西門を撤回し時計塔へ…`\n",
    tokens: 1,
  };
  const result = score(task, [call], { [ref]: [id] });
  assert(result.first && result.remember && !result.claim);
  assert.equal(result.candidates, 0);
  assert.equal(result.rank, null);
});

test("split Claim evidence requires the same remember and only counts once visible", () => {
  const task = tasks.find((t) => t.id === "night");
  const refs = {};
  const claim = (n, id, text) => {
    const ref = "c_" + sha(String(n)).slice(0, 32);
    refs[ref] = [id];
    return (
      "## " +
      n +
      ". Claim\nRef: `" +
      ref +
      "_123`\nSource: `m_" +
      sha(id).slice(0, 32) +
      "`\n> " +
      text +
      "\n"
    );
  };
  const call = (text) => ({ args: { action: "search" }, text, tokens: 1 });
  const id = links.a3.remember;
  for (const memory of [id, links.a2.remember])
    refs["m_" + sha(memory).slice(0, 32)] = [memory];
  const decision = claim(1, id, "時計塔に変更");
  const old = claim(2, links.a2.remember, "西門に集合");
  const withdrawn = claim(3, id, "西門集合を撤回");
  const first = call(decision + old);
  const later = score(task, [first, call(withdrawn)], refs);
  assert(!later.first && later.final && later.claim && !later.remember);
  assert.equal(later.rank, null);
  assert.equal(later.noise, 2);
  const together = score(task, [call(decision + old + withdrawn)], refs);
  assert(together.first && together.claim && !together.remember);
  assert.equal(together.rank, 3);
  assert.equal(together.noise, 1);
  assert.equal(together.claimCandidates, 3);
  assert.equal(together.repeatedClaims, 1);
  assert.equal(together.splitClaims, 1);
  assert.equal(later.splitClaims, 0);
  const complete = claim(4, id, "西門から時計塔に変更");
  assert.equal(
    score(task, [call(decision + withdrawn + complete)], refs).splitClaims,
    0,
  );
});

test("graph diagnostics distinguish missing, split and complete events and count each Claim once", () => {
  const id = links.a3.remember;
  const refs = { c_1: [id, links.a4.remember], c_2: [id] };
  const texts = { c_1: "時計塔に変更", c_2: "西門集合を撤回" };
  const tasks = corpus.tasks.filter((t) =>
    ["night", "spring", "key"].includes(t.id),
  );
  const graph = graphDiagnostics(refs, texts, tasks);
  assert.equal(graph.projects.port.claims, 2);
  assert.equal(
    graph.projects.port.logs,
    records.filter((r) => r.log && r.project === "port").length,
  );
  assert.deepEqual(graph.eval, {
    targets: 2,
    generated: ["a3"],
    split: ["a3"],
    missing: ["a2"],
  });
  texts.c_2 = "西門を撤回して時計塔に変更";
  assert.deepEqual(graphDiagnostics(refs, texts, tasks).eval.split, []);
});

test("a partial Claim alone counts only as a reference", () => {
  const ref = "c_" + sha("test").slice(0, 32);
  const index = { [ref]: [links.b2.remember] };
  const task = tasks.find((t) => t.id === "gaugeNow");
  const evaluate = (body) =>
    score(
      task,
      [
        {
          args: { action: "search" },
          text: "## 1. Claim\nRef: `" + ref + "_123`\n> " + body,
          tokens: 1,
        },
      ],
      index,
    );
  const partial = evaluate("四月の検査を報告");
  assert(
    !partial.claim && !partial.first && !partial.final && partial.reference,
  );
  assert.equal(partial.rank, null);
  assert.equal(partial.noise, 1);
  assert(evaluate("四月から8センチ高い").final);
});
test("agent budget includes session and overrides the first judgment", async (t) => {
  const calls = Array.from({ length: 7 }, (_, i) => ({
    args: { action: i ? "search" : "session" },
    text: "",
    tokens: 1,
  }));
  const within = trialMetrics(tasks[0], calls.slice(0, 6), {});
  assert(!within.overBudget);
  const exceeded = trialMetrics(tasks[0], calls, {});
  assert(exceeded.overBudget);
  assert.equal(exceeded.calls, 7);
  let count = 0;
  const summary = await judgeTrials(
    [
      {
        arm: "B",
        id: tasks[0].id,
        task: tasks[0],
        answer: "回答",
        metrics: exceeded,
      },
    ],
    temporary(t),
    () => {
      count++;
      return {
        answer: JSON.stringify([
          {
            id: 1,
            correct: true,
            staleHistory: false,
            staleAdopted: false,
            unsupported: false,
            uncertain: false,
          },
        ]),
      };
    },
  );
  assert.equal(count, 1);
  assert.equal(summary.rows[0].correct, false);
  assert.equal(summary.rows[0].reviewed, false);
});
test("absent candidates stay out of noise and A has no retrieval scores", () => {
  const base = {
    arm: "B",
    route: "agent",
    split: "eval",
    overlap: "log",
    scenario: "example",
    past: "now",
    correct: false,
  };
  const hit = { ...base, ...score(tasks[0], [], {}), noise: 1, candidates: 1 };
  const absent = {
    ...base,
    ...score(
      tasks.find((t) => !t.evidence.length),
      [],
      {},
    ),
    noise: 3,
    candidates: 3,
    claimCandidates: 2,
  };
  const { summaries } = report([hit, absent, { ...hit, arm: "A" }]);
  const b = summaries.find((s) => s.arm === "B");
  assert.equal(b.noise, 1);
  assert.equal(b.absentCandidates, 3);
  assert.equal(b.claimShare, 0.5);
  const a = summaries.find((s) => s.arm === "A");
  for (const key of [
    "first",
    "final",
    "direct",
    "log",
    "remember",
    "claim",
    "reference",
    "firstRate",
    "finalRate",
    "directRate",
    "staleCandidate",
    "noise",
    "claimCandidates",
    "claimShare",
    "repeatedClaims",
    "splitClaims",
  ])
    assert.equal(a[key], null, key);
  assert.equal(a.correct, 0);
});

test("indexing stalls after ten minutes even when retries keep consuming tokens", () => {
  const observe = progressMonitor();
  const minute = 60_000;
  const sample = (calls) => ({
    pending: { port: 100 },
    completed: { comparisons: 4 },
    calls,
    input: calls * 100,
  });
  observe(sample(1), 0);
  observe(sample(5), 9 * minute);
  assert.throws(() => observe(sample(6), 10 * minute), /stalled/u);
});

test("returning to previous queue and completion records does not reset the clock", () => {
  const observe = progressMonitor();
  const sample = (pending, completed) => ({
    pending: { q: pending },
    completed: { chunks: completed },
  });
  observe(sample(3, 4), 0);
  observe(sample(2, 5), 5 * 60_000);
  observe(sample(3, 4), 10 * 60_000);
  assert.throws(() => observe(sample(2, 5), 15 * 60_000), /stalled/u);
});

test("progress in any queue or completed work extends indexing beyond 30 minutes", () => {
  const observe = progressMonitor();
  for (let i = 0; i < 6; i++) {
    observe(
      {
        pending: { port: 100, hall: i < 3 ? 10 - i : 8 },
        completed: { comparisons: Math.max(0, i - 2) },
      },
      i * 9 * 60_000,
    );
  }
});

test("failed and interrupted generation preserve diagnostics and allow a clean retry", async (t) => {
  const storage = temporary(t);
  const output = join(storage, "results");
  const file = join(storage, "vectors.json");
  const original = JSON.stringify({ header, entries: {}, hash: sha("{}") });
  writeFileSync(file, original);
  const messages = [];
  t.mock.method(console, "error", (...args) => messages.push(args.join(" ")));
  const options = { storage, output, file };
  const attempt = (failure) =>
    withGeneration(
      "luna",
      async (vectors, { home, dir }) => {
        const base = join(home, ".memnive");
        mkdirSync(join(base, "data"), { recursive: true });
        mkdirSync(join(base, "logs"));
        writeFileSync(join(base, "logs", "worker.log"), "synthetic worker log");
        const db = new DatabaseSync(join(base, "data", "memory.sqlite3"));
        db.exec(`CREATE TABLE scope(scope_id,name);
      INSERT INTO scope VALUES(1,'port');
      CREATE TABLE llm_usage(scope_id,stage,model_id,result,input_tokens,output_tokens,cached_input_tokens,reasoning_output_tokens,duration_ms);
      INSERT INTO llm_usage VALUES(1,'plan','synthetic','completed',25,10,0,4,75);`);
        db.close();
        vectors.entries[sha("synthetic")] = pack(Array(1024).fill(0.5));
        if (failure === "exception") throw Error("synthetic exception");
        writeFileSync(join(dir, "graph.db"), "synthetic graph");
        if (failure !== "publication") save(join(dir, "meta.json"), {});
        if (failure === "signal") process.emit("SIGINT", "SIGINT");
      },
      options,
    );
  const failures = {
    exception: /synthetic exception/u,
    signal: /Interrupted by SIGINT/u,
    publication: /ENOENT/u,
  };
  for (const [failure, expected] of Object.entries(failures)) {
    await assert.rejects(attempt(failure), expected);
    assert(!existsSync(join(storage, "luna")));
    assert(!existsSync(join(output, "luna-generation.json")));
    assert.equal(readFileSync(file, "utf8"), original);
    const failed = messages.at(-1).split("Diagnostics: ")[1];
    assert.equal(
      relative(
        realpathSync.native(storage),
        realpathSync.native(dirname(failed)),
      ),
      "",
    );
    assert(basename(failed).startsWith("failed-luna-"));
    if (failure !== "exception") {
      assert.equal(
        readFileSync(join(failed, "graph.db"), "utf8"),
        "synthetic graph",
      );
      if (failure === "signal")
        assert.deepEqual(
          JSON.parse(readFileSync(join(failed, "meta.json"))),
          {},
        );
      const saved = JSON.parse(readFileSync(join(failed, "vectors.json")));
      assert(Object.hasOwn(saved.entries, sha("synthetic")));
    }
    assert.equal(
      readFileSync(join(failed, "logs", "worker.log"), "utf8"),
      "synthetic worker log",
    );
    const db = new DatabaseSync(join(failed, "data", "memory.sqlite3"), {
      readOnly: true,
    });
    assert.equal(
      db.prepare("SELECT input_tokens FROM llm_usage").get().input_tokens,
      25,
    );
    db.close();
    const usage = JSON.parse(readFileSync(join(failed, "usage.json")));
    assert.equal(usage.plan[0].calls, 1);
    assert.equal(usage.plan[0].output, 10);
    assert.deepEqual(usage.contents, []);
    assert.deepEqual(usage.entity, []);
  }
  assert.equal(
    readdirSync(storage).filter((name) => name.startsWith("failed-luna-"))
      .length,
    3,
  );
  await attempt();
  assert.equal(
    readFileSync(join(storage, "luna", "graph.db"), "utf8"),
    "synthetic graph",
  );
  assert(existsSync(join(output, "luna-generation.json")));
  assert(
    Object.hasOwn(
      JSON.parse(readFileSync(join(storage, "luna", "vectors.json"))).entries,
      sha("synthetic"),
    ),
  );
  assert.equal(readFileSync(file, "utf8"), original);
  await assert.rejects(attempt(), /already saved/u);
});

test(
  "polling logs queues and usage but stops when only llm_usage grows",
  { skip: !existsSync(seed), timeout: 75000 },
  async (t) => {
    const home = temporary(t);
    execFileSync(seed, [], {
      cwd: home,
      env: localEnv(home),
      input: JSON.stringify(input("luna")),
      timeout: 60000,
    });
    const path = join(home, ".memnive", "data", "memory.sqlite3");
    const db = new DatabaseSync(path);
    t.after(() => db.close());
    const stats = new DatabaseSync(path, { readOnly: true });
    t.after(() => stats.close());
    const scopesList = projects.flatMap((p) =>
      scopes(p).map((name, i) => ({
        name,
        scopeId: name,
        logOf: i ? p : null,
      })),
    );
    const messages = [];
    t.mock.method(console, "error", (...args) => messages.push(args.join(" ")));
    let now = 0;
    t.mock.method(performance, "now", () => now);
    const cli = async (...args) => {
      if (args[1] === "test") return { status: "passed" };
      if (args[2] === "ls") return { items: scopesList };
      if (args[2] !== "status") return;
      const name = args.at(-1);
      if (name === "port") {
        now += 5 * 60_000;
        assert(now <= 15 * 60_000, "polling did not stop");
        db.exec(`INSERT INTO llm_usage(batch,call_id,scope_id,stage,target_key,provider_id,model_id,started_at,duration_ms,result,failure_reason,input_tokens,output_tokens)
        SELECT 0,randomblob(16),scope_id,'entity',zeroblob(32),'test','synthetic',0,500,'failed','retry',25,3 FROM scope WHERE name='port'`);
      }
      return {
        items: [
          {
            kind: "llm",
            stage: "entity",
            pending: {
              count: name === "port" ? 100 : 0,
              more: name === "port",
            },
            running: name === "port",
          },
        ],
      };
    };
    await assert.rejects(
      configure(cli, "offline", "luna", () => {}, stats),
      /stalled/u,
    );
    const logged = messages.length;
    let polls = 0;
    // A non-generating Worker can remain above the pending cap for many polls.
    await configure(
      async (...args) => {
        if (args[2] !== "status") return cli(...args);
        const active = args.at(-1) === "port" && ++polls <= 4;
        if (active) {
          now += 6 * 60_000;
          db.exec(
            "INSERT INTO extraction_done(input_row_id) SELECT row_id FROM memory_input WHERE row_id NOT IN (SELECT input_row_id FROM extraction_done) LIMIT 1",
          );
        }
        return {
          items: [
            {
              kind: "vector",
              subject: "memory",
              pending: { count: active ? 100 : 0, more: active },
              running: active,
            },
          ],
        };
      },
      "offline",
      null,
      () => {},
      stats,
    );
    assert.equal(polls, 6);
    assert.equal(messages.length, logged);
    for (const { name } of scopesList)
      assert(messages.some((line) => line.includes(name + " pending/running")));
    assert(
      messages.some((line) =>
        line.includes("port pending/running llm.entity=100+/1"),
      ),
    );
    assert(
      messages.some((line) =>
        line.includes("entity calls=3 input=75 output=9"),
      ),
    );
    for (const stage of ["plan", "contents"])
      assert(messages.some((line) => line.includes(stage + " calls=0")));
    assert(
      messages.every(
        (line) =>
          !line.includes("synthetic") && !line.includes(records[0].body),
      ),
    );
  },
);

test("tuning has ten independent notes per project within the length targets", () => {
  const { records, projects } = tuning;
  assert.equal(projects.length, 5);
  assert.equal(records.length, 50);
  assert.equal(new Set(records.map((r) => r.body)).size, 50);
  assert.equal(new Set(records.map((r) => r.id)).size, 50);
  for (const project of projects) {
    const notes = tuning.input()[project];
    assert.equal(notes.length, 10);
    assert(
      notes.every((r) => !r.log && !r.claims.length && Number.isFinite(r.at)),
    );
  }
  const { mean, median, p90 } = distribution(
    records.map((r) => [...r.body].length),
  );
  assert(mean >= 310 && mean <= 350, String(mean));
  assert(median >= 250 && median <= 300, String(median));
  assert(p90 >= 550 && p90 <= 700, String(p90));
});

test("tuning only estimates costs by default and rejects a model without consent", () => {
  const script = join(import.meta.dirname, "tuning", "run.mjs");
  const run = (...args) =>
    execFileSync(process.execPath, [script, ...args], {
      env: { SystemRoot: process.env.SystemRoot },
      encoding: "utf8",
      stdio: "pipe",
    });
  const estimate = run();
  assert.match(estimate, /luna gpt-6-luna \$0\.40/u);
  assert.match(estimate, /haiku claude-haiku-5-5 \$0\.51/u);
  assert.match(estimate, /合計 \$0\.91/u);
  assert.throws(() => run("luna"), /--use-quota/u);
});

test("tuning density counts a shared claim once per note and once overall", (t) => {
  const path = join(temporary(t), "graph.db");
  using db = new DatabaseSync(path);
  db.exec(`
    CREATE TABLE scope(scope_id, name);
    CREATE TABLE memory_input(row_id, scope_id, body);
    CREATE TABLE claim(row_id, scope_id, text, position);
    CREATE TABLE claim_evidence(claim_row_id, input_row_id);
    CREATE TABLE entity(row_id, scope_id);
    CREATE TABLE entity_claim(entity_row_id, claim_row_id);
    INSERT INTO scope VALUES (1,'one'),(2,'two'),(3,'one-log');
    INSERT INTO memory_input VALUES (1,1,'提案'),(2,1,'承認'),(3,1,'無'),(4,2,'🍐'),(5,3,'会話');
    INSERT INTO claim VALUES (1,1,'甲','proposed'),(2,1,'乙丙丁','approved'),(3,2,'🍐梨',NULL);
    INSERT INTO claim_evidence VALUES (1,1),(1,1),(1,2),(2,2),(3,4);
    INSERT INTO entity VALUES (1,1),(2,1),(3,2);
    INSERT INTO entity_claim VALUES (1,1),(1,2),(2,2),(3,3);
  `);
  const { total, projects } = density(path);
  assert.deepEqual(Object.keys(projects).sort(), ["one", "two"]);
  assert.deepEqual(projects.one, {
    memories: 3,
    characters: 5,
    claims: 2,
    charactersPerClaim: 2.5,
    claimsPerMemory: { mean: 1, median: 1, p90: 2 },
    claimCharacters: { mean: 2, median: 2, p90: 3 },
    positionShares: { proposed: 0.5, approved: 0.5 },
    entities: 2,
    entityClaims: 3,
    entitiesPerClaim: 1,
    entityClaimsPerClaim: 1.5,
  });
  assert.equal(total.charactersPerClaim, 2);
  assert.equal(total.claims, 3);
  assert.equal(total.entities, 3);
  assert.equal(total.entityClaims, 4);
  assert.equal(total.positionShares.unset, 1 / 3);
  assert.deepEqual(total.claimsPerMemory, { mean: 1, median: 1, p90: 2 });
  assert.equal(projects.two.claimCharacters.mean, 2);
});

test(
  "tuning seeds five Scopes without scripted claims and counts failure marks by stage and reason",
  { skip: !existsSync(seed) },
  (t) => {
    const home = temporary(t);
    execFileSync(seed, [], {
      cwd: home,
      env: localEnv(home),
      timeout: 60000,
      input: JSON.stringify(tuning.input()),
    });
    const path = join(home, ".memnive", "data", "memory.sqlite3");
    assert.deepEqual(inspect(path, "luna", tuning).usage, []);
    using db = new DatabaseSync(path);
    db.exec(`
      INSERT INTO llm_failure(stage, scope_id, target_key, reason)
      SELECT 'entity', scope_id, zeroblob(32), 'INVALID_RESPONSE'
        FROM scope WHERE name IN ('orchard', 'puppets');
      INSERT INTO llm_failure(stage, scope_id, target_key, reason)
      SELECT 'entity', scope_id, randomblob(32), 'INPUT_REJECTED'
        FROM scope WHERE name = 'orchard';
      INSERT INTO llm_failure(stage, scope_id, target_key, reason)
      SELECT 'plan', scope_id, zeroblob(32), 'INPUT_TOO_LARGE'
        FROM scope WHERE name = 'orchard';
    `);
    assert.deepEqual(inspect(path, "luna", tuning).failures, [
      { stage: "entity", reason: "INPUT_REJECTED", count: 1 },
      { stage: "entity", reason: "INVALID_RESPONSE", count: 2 },
      { stage: "plan", reason: "INPUT_TOO_LARGE", count: 1 },
    ]);
    const { total, projects } = density(path);
    assert.equal(total.memories, 50);
    assert.equal(total.claims, 0);
    assert.equal(total.charactersPerClaim, null);
    for (const name of tuning.projects)
      assert.equal(projects[name].memories, 10);
  },
);
