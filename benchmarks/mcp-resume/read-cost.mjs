import assert from "node:assert/strict";

export const readCases = ["ja", "en"].flatMap((lang) => {
  const ja = lang === "ja";
  const proposal = ja ? "提案は 30 分です。" : "I propose 30 minutes.";
  const notes = ja
    ? "変更前の動作を確認した。🌱"
    : "Checked the previous behavior. 🌱";
  const decision = ja
    ? "訂正して 17 分にします。"
    : "Correction, use 17 minutes.";
  return ["short", "long"].map((length) => {
    const id = lang + length;
    const body =
      (length === "long" ? notes.repeat(210) : "") + id + " " + decision;
    return {
      id,
      decision,
      history: [
        ["assistant", proposal],
        ["user", body],
      ],
    };
  });
});

// Use the exact continuation supplied by the server, including inherited budgets.
export async function measureReads(client, count) {
  const records = [];
  for (const c of readCases) {
    const pages = [];
    async function read(args) {
      const response = await client.callTool({
        name: "memory_read",
        arguments: args,
      });
      const text = response.content[0].text;
      assert.ok(!response.isError, text);
      const chars = Array.from(text).length;
      assert.ok(chars <= 1400);
      pages.push({
        action: args.action,
        chars,
        argumentTokens: count(args),
        responseTokens: count(text),
      });
      return text;
    }
    const find = await read({
      action: "find",
      words: c.id,
      kinds: ["memory"],
      charBudget: 1400,
    });
    assert.ok(find.includes(c.decision), find);
    const ref = find.match(/^Ref: .(m_[a-f0-9]{32}).$/mu)?.[1];
    assert.ok(ref);
    let args = { action: "get", ref, charBudget: 1400 };
    let original = "";
    while (args) {
      assert.ok(pages.length < 50, "Continuation loop");
      const text = await read(args);
      original += [...text.matchAll(/^> (.*)$/gmu)]
        .map((match) => match[1])
        .join("");
      const call = text.match(/^\x60{3}json\n(.+)\n\x60{3}$/mu)?.[1];
      if (!call) assert.ok(text.includes("Complete. No further content."));
      args = call ? JSON.parse(call).arguments : undefined;
    }
    assert.equal(original, c.history[1][1]);
    if (c.id.endsWith("long")) assert.ok(pages.length > 2);
    records.push({ id: c.id, pages });
  }
  return records;
}
