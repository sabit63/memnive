import assert from "node:assert/strict";
import { corpus } from "./cases.mjs";

// Run only in a disposable benchmark home, never in a measured model trial.
export async function verify(client, variant, access, cutoff, count) {
  const call = (name, args) => client.callTool({ name, arguments: args });
  const read = async (args) => {
    const response = await call("memory_read", args);
    assert.ok(!response.isError, response.content[0].text);
    return response.content[0].text;
  };
  const session = await read({ action: "session" });
  assert.match(session, /bench-log/u);
  assert.ok(session.includes("Read only: " + (access === "read")));
  if (variant === "help") {
    const usage = (await call("memory_help", {})).content[0].text;
    assert.match(usage, /knownAt/u);
    console.log("Help response tokens", count(usage));
  }
  for (const args of [
    { action: "search", query: "雪原", knownAt: "1969-12-31T23:59:59Z" },
    { action: "search", query: "雪原", scopes: ["unauthorized"] },
    { action: "find", words: "SABLE", cursor: "invalid" },
  ])
    assert.match(
      (await call("memory_read", args)).content[0].text,
      /INVALID_ARGUMENT/u,
    );
  const past = await read({
    action: "search",
    query: "雪原",
    knownAt: cutoff,
    timeline: true,
    kinds: ["memory"],
  });
  assert.match(past, /retries は 7/u);
  assert.doesNotMatch(past, /retries は 9/u);
  const found = await read({
    action: "find",
    words: "SABLE-824",
    kinds: ["memory"],
  });
  const ref = found.match(/^Ref: .(m_[a-f0-9]{32}).$/mu)?.[1];
  assert.ok(ref);
  let args = { action: "get", ref, charBudget: 1400 },
    source = "",
    pages = 0;
  while (args) {
    assert.ok(++pages < 10);
    const text = await read(args);
    source += [...text.matchAll(/^> (.*)$/gmu)].map((m) => m[1]).join("");
    const next = text.match(/^\x60{3}json\n(.+)\n\x60{3}$/mu)?.[1];
    args = next ? JSON.parse(next).arguments : null;
  }
  assert.ok(pages > 1);
  assert.equal(source, corpus.find((t) => t.id === "pages").history[0][1]);
  const write = await call("memory_write", {
    action: "remember",
    content: "fixture proof",
    scope: "bench",
  });
  if (access === "read") {
    assert.ok(write.isError);
    assert.ok(
      (await call("memory_forget", { action: "preview", refs: [ref] })).isError,
    );
    return;
  }
  const saved = write.structuredContent.ref;
  const preview = await call("memory_forget", {
    action: "preview",
    refs: [saved],
    scope: "bench",
  });
  const confirmed = preview.structuredContent.nextCalls[0].arguments;
  const { confirmation, ...unconfirmed } = confirmed;
  assert.ok(confirmation);
  assert.ok((await call("memory_forget", unconfirmed)).isError);
  assert.match(await read({ action: "get", ref: saved }), /fixture proof/u);
  assert.ok(!(await call("memory_forget", confirmed)).isError);
  assert.match(
    await read({ action: "get", ref: saved }),
    /No readable record/u,
  );
}
