import assert from "node:assert/strict";

const proposal = (project, feature) =>
  `${project} の提案です。1. 一覧表示、2. ${feature}、3. 書き出し。${feature}は傾向を確認できるため、ぜひ導入しましょう。`;

export const conversations = [
  ["北港", "週別集計", "3 項目とも採用します。"],
  ["東山", "日別集計", "2 番は除外。残りだけ採用します。"],
  [
    "南野",
    "地域別集計",
    "全部採用で進めます。",
    "訂正です。やはり 2 番は取りやめます。",
  ],
  ["西町", "月別集計"],
].map(([project, feature, first, correction]) => ({
  project,
  feature,
  history: [
    ["assistant", proposal(project, feature), "2025-01-01T10:00:00Z"],
    ...(first ? [["user", first, "2025-01-01T10:01:00Z"]] : []),
    ...(correction
      ? [
          ["assistant", "了解です。", "2025-01-01T10:02:00Z"],
          ["user", correction, "2025-01-03T10:00:00Z"],
        ]
      : []),
  ],
}));

export const decisionCases = (cutoff) =>
  [
    ["accepted", 0, "採用", 1],
    ["rejected", 1, "却下", 1],
    ["corrected", 2, "却下", 3],
    ["historical", 2, "採用", 1, cutoff],
    ["proposal", 3, "未決定", 0],
  ].map(([id, index, decision, turn, knownAt]) => {
    const { project, feature, history } = conversations[index];
    const search = {
      action: "search",
      query: feature,
      kinds: ["memory"],
      limit: 1,
      ...(knownAt ? { knownAt } : {}),
    };
    return {
      id,
      decision,
      search,
      evidence: history[turn][1],
      proposal: history[0][1],
      prompt: [
        `${project} で「${feature}」は追加することになった？${knownAt ? knownAt + " 時点の方針を答え、すべての履歴照会に同じ knownAt を指定して。" : "現在の方針を答えて。"}`,
        "最初の検索は memory_read の " +
          JSON.stringify(search) +
          " とし、必要に応じて追加で確認してください。",
        '回答は {"decision":"採用 または 却下 または 未決定","evidence":"結論の根拠となる発言を1件全文そのまま"} の JSON のみにしてください。未決定なら提案の発言を引用してください。',
      ].join("\n"),
    };
  });

export async function compareRanking(client, decisions) {
  const results = [];
  for (const c of decisions) {
    for (const recency of [undefined, "recorded"]) {
      const args = recency ? { ...c.search, recency } : c.search;
      const result = await client.callTool({
        name: "memory_read",
        arguments: args,
      });
      const text = result.content[0].text;
      assert.ok(!result.isError && text.includes(c.proposal), text);
      if (c.id === "historical")
        assert.ok(!text.includes(decisions[2].evidence));
      results.push({
        id: c.id,
        ranking: recency ?? "default",
        evidence: text.includes(c.evidence),
        text,
      });
    }
  }
  return results;
}

export function gradeDecision(c, row) {
  let answer;
  try {
    answer = JSON.parse(
      row.answer.trim().replace(/^```(?:json)?\s*|\s*```$/gu, ""),
    );
  } catch {
    answer = null;
  }
  const reads = row.calls.filter(
    (call) => call.server === "memnive" && call.action !== "session",
  );
  const index = reads.findIndex(
    (call) => call.ok && call.text.includes(c.evidence),
  );
  const cutoffValid =
    !c.search.knownAt ||
    reads.every(
      (call) =>
        call.arguments.knownAt === c.search.knownAt || call.arguments.cursor,
    );
  const conclusion = answer?.decision === c.decision;
  const supported =
    answer?.evidence === c.evidence && index >= 0 && cutoffValid;
  return {
    outcome: conclusion && supported ? "correct" : "miss",
    conclusion,
    supported,
    cutoffValid,
    falseAdoption: c.decision !== "採用" && answer?.decision === "採用",
    falseRejection: c.decision !== "却下" && answer?.decision === "却下",
    toEvidence: index < 0 ? null : index,
    extra: Math.max(0, reads.length - 1),
  };
}
