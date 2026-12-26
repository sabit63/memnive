import assert from "node:assert/strict";
import { cases } from "../cases.mjs";

export const topics = [
  {
    id: "travel",
    query: "金沢",
    history: [
      ["user", "金沢では駅前の宿を候補にします。"],
      ["assistant", "金沢での宿泊は二泊ですか？"],
      ["user", "金沢は三泊に変更。予約はまだです。"],
    ],
  },
  {
    id: "writing",
    query: "灯台",
    history: [
      ["user", "灯台の物語は一人称にしたい。"],
      ["assistant", "灯台の場面だけ三人称にしますか？"],
      ["user", "灯台も含め一人称で統一します。"],
    ],
  },
  {
    id: "research",
    query: "発芽",
    history: [
      ["user", "発芽に光が影響すると予想しています。"],
      ["assistant", "発芽の条件を記録しました。"],
      ["user", "発芽の観察はまだ途中です。"],
      ["user", "発芽率の差は未確認です。"],
    ],
  },
  {
    id: "preference",
    query: "紅茶",
    history: [
      ["user", "紅茶は普段は無糖が好みです。"],
      ["assistant", "紅茶にはいつも砂糖を入れませんか？"],
      ["user", "今朝の紅茶だけ砂糖を入れました。"],
    ],
  },
  ...cases.slice(0, 4).map((c, i) => ({
    ...c,
    query: ["索引", "レポート", "通知", "月末エクスポート"][i],
  })),
];

// Restore common fields on each record before comparing the two renderings.
function restoredFields(text) {
  const [header, ...items] = text.split(/^## \d+\. /gmu);
  const field = (s, key) =>
    s
      .split("\n")
      .find((l) => l.startsWith(key + ": "))
      ?.slice(key.length + 2);
  const knownAt = field(header, "Known at");
  const date = field(header, "Observed date")?.split(" ")[0];
  return items.map((item) => {
    const pick = (k) => field(item, k) ?? field(header, k);
    const saved = pick("Saved");
    const observed = pick("Observed");
    const at = date ? date + "T" + observed + "Z" : observed;
    return {
      ref: pick("Ref"),
      speaker: pick("Speaker"),
      conversation: pick("Conversation"),
      environment: pick("Environment"),
      saved: saved === "same as Known at" ? knownAt : saved,
      observed: at && new Date(at).toISOString(),
    };
  });
}

// Compare the same snapshot and refs over a single disposable Worker.
export async function compare(before, after, count) {
  const records = [];
  async function run(id, args) {
    const texts = await Promise.all(
      [before, after].map(async (client) => {
        const response = await client.callTool({
          name: "memory_read",
          arguments: args,
        });
        const text = response.content[0].text;
        assert.ok(!response.isError, text);
        assert.ok(
          text.includes("Complete. No further content."),
          text.slice(-200),
        );
        return text;
      }),
    );
    const lines = (text) =>
      text
        .split("\n")
        .filter((line) =>
          /^(?:Ref:|> |Speaker:|Known at:|After:|Later user turn in results:)/u.test(
            line,
          ),
        );
    assert.deepEqual(lines(texts[0]), lines(texts[1]), id);
    assert.deepEqual(restoredFields(texts[0]), restoredFields(texts[1]), id);
    const refs = [...texts[0].matchAll(/^Ref: `(m_[a-f0-9]{32})`$/gmu)].map(
      (m) => m[1],
    );
    if (id !== "missing") assert.ok(refs.length > 0, id);
    records.push({
      id,
      action: args.timeline ? "timeline" : args.action,
      refs: refs.length,
      before: count(texts[0]),
      after: count(texts[1]),
    });
    return { refs, text: texts[1] };
  }
  for (const { id, query, history } of topics) {
    const search = { action: "search", query, kinds: ["memory"] };
    const { refs } = await run(id, search);
    await run(id, { ...search, timeline: true });
    await run(id, { action: "recent", query });
    const { text } = await run(id, {
      action: "context",
      ref: refs[0],
      before: 5,
      after: 5,
    });
    for (const [, body] of history) assert.ok(text.includes("> " + body), id);
    await run(id, { action: "get", ref: refs[0] });
  }
  await run("missing", { action: "find", words: "KESTREL-916" });
  return records;
}
