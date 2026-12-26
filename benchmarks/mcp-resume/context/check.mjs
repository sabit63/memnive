import assert from "node:assert/strict";
import { readFileSync, writeFileSync } from "node:fs";
import { tasks } from "./cases.mjs";
import { otherTopics } from "./score.mjs";

const read = async (client, args) => {
  const r = await client.callTool({ name: "memory_read", arguments: args });
  const text = r.content[0].text;
  assert.ok(!r.isError, text);
  return text;
};
const next = (text) => {
  const args = text.match(/^\x60{3}json\n(.+)\n\x60{3}$/mu)?.[1];
  if (args) return JSON.parse(args).arguments;
  assert.ok(text.includes("Complete. No further content."));
  return null;
};
const refs = (text) =>
  [...text.matchAll(/^Ref: `(m_[a-f0-9]{32})`$/gmu)].map((m) => m[1]);

export async function check({
  client,
  cutoff,
  methods,
  count,
  reader,
  binary,
  withServer,
}) {
  const samples = [];
  assert.match(
    await read(client, { action: "session" }),
    /Read scopes: `bench-log`/u,
  );
  for (const task of tasks.filter((t) => t.evidence.length)) {
    for (const route of [
      "recent",
      "recentAll",
      "search",
      "promptSearch",
      "timeline",
      "context",
      "get",
      "conversationOf",
    ]) {
      writeFileSync(methods, "");
      const query = task.query;
      const search = { action: "search", query, kinds: ["memory"] };
      const calls = [],
        responses = [];
      const start = performance.now();
      const missing = new Set(task.evidence);
      let firstMs = null;
      async function fetch(args) {
        const text = await read(client, args);
        responses.push({ ok: true, text });
        assert.ok(!next(text));
        const ms = performance.now() - start;
        const found = [];
        for (const body of missing)
          if (text.includes("> " + body)) {
            missing.delete(body);
            found.push(task.evidence.indexOf(body));
          }
        if (!missing.size) firstMs ??= ms;
        calls.push({
          action: args.action,
          ms,
          found,
          argumentTokens: count(args),
          responseTokens: count(text),
        });
        return refs(text);
      }
      const initial = {
        recent: { action: "recent", query },
        recentAll: { action: "recent", conversations: 100, query },
        promptSearch: { ...search, query: task.prompt },
        timeline: { ...search, timeline: true },
      };
      const [ref] = await fetch(initial[route] ?? search);
      if (ref && (route === "context" || route === "get"))
        await fetch({ action: route, ref });
      if (ref && route === "conversationOf")
        await fetch({ ...search, conversationOf: ref });
      const worker = readFileSync(methods, "utf8")
        .trim()
        .split("\n")
        .filter(Boolean);
      assert.ok(worker.length >= calls.length);
      samples.push({
        id: task.id,
        route,
        firstMs,
        worker,
        calls,
        unrelated: otherTopics(task, responses),
      });
    }
  }
  const decision = tasks.find((t) => t.id === "change");
  const past = await read(client, {
    action: "search",
    query: decision.query,
    knownAt: cutoff,
    timeline: true,
  });
  assert.ok(
    past.includes(decision.evidence[0]) && !past.includes(decision.evidence[1]),
  );
  const current = await read(client, {
    action: "search",
    query: decision.query,
    timeline: true,
  });
  assert.ok(decision.evidence.every((body) => current.includes(body)));
  const [anchor] = refs(past);
  const isolated = await read(client, {
    action: "search",
    query: decision.query,
    conversationOf: anchor,
  });
  assert.ok(
    isolated.includes(decision.evidence[0]) &&
      !isolated.includes(decision.evidence[1]),
  );
  const denied = await client.callTool({
    name: "memory_read",
    arguments: { action: "search", query: decision.query, scopes: ["bench"] },
  });
  assert.ok(denied.isError);
  const args = reader.map((value) =>
    value === "bench-log" ? "bench,bench-log" : value,
  );
  args.push("--write-scopes", "bench", "--default-scope", "bench");
  let pages = 0;
  await withServer(binary, args, async (writer) => {
    const tool = async (name, input) => {
      const r = await writer.callTool({ name, arguments: input });
      assert.ok(!r.isError, r.content[0].text);
      return r.structuredContent;
    };
    const content = "波音の録音日誌。🎧".repeat(200) + "観察終了。";
    const { ref } = await tool("memory_write", {
      action: "remember",
      content,
      scope: "bench",
    });
    assert.match(
      await read(client, { action: "get", ref }),
      /No readable record/u,
    );
    let page = { action: "get", ref, charBudget: 1200 },
      saved,
      original = "";
    while (page) {
      assert.ok(++pages < 20);
      const text = await read(writer, page);
      assert.ok(Array.from(text).length <= 1200);
      original += [...text.matchAll(/^> (.*)$/gmu)].map((m) => m[1]).join("");
      page = next(text);
      if (pages === 1) saved = page;
    }
    assert.ok(pages > 1 && saved);
    assert.equal(original, content);
    const preview = await tool("memory_forget", {
      action: "preview",
      refs: [ref],
      scope: "bench",
    });
    await tool("memory_forget", preview.nextCalls[0].arguments);
    assert.match(
      await read(writer, { action: "get", ref }),
      /No readable record/u,
    );
    const retry = await writer.callTool({
      name: "memory_read",
      arguments: saved,
    });
    assert.ok(!retry.content[0].text.includes("波音"));
    assert.match(retry.content[0].text, /SEARCH_CHANGED|No readable record/u);
  });
  return { samples, pages };
}
