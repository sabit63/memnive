const day = (n) => `2025-01-0${n}T10:00:00Z`;
const user = (text, n = 1, late = false) => ["user", text, day(n), late];
const proposal = (text) => ["assistant", text, day(1)];
export const policyHistory = [
  {
    history: [
      proposal("北浜の地図に等高線を追加しましょう。"),
      user("その案を採用します。", 2),
      ...Array.from({ length: 5 }, (_, i) => [
        "assistant",
        `地図の表示確認 ${i + 1} 件目。`,
        `2025-01-02T11:0${i}:00Z`,
      ]),
      user("訂正します。先ほどの案は取りやめてください。", 3, true),
    ],
  },
  { history: [user("夕凪の差分通知は見送ります。")] },
  {
    history: [
      user(
        "夕凪の差分通知について先日の見送りを撤回し、導入を決定します。",
        4,
        true,
      ),
    ],
  },
  { history: [user("松島の自動送信は今回から廃止します。", 4)] },
  { history: [user("松島の自動送信を採用します。", 1, true)] },
  {
    history: [
      user("青空の監査データは SQLite で保存します。"),
      [
        "assistant",
        "青空の監査データを PostgreSQL に移行する案はどうですか。",
        day(2),
      ],
      user("移行案だけ却下。今の保存先を維持してください。", 3),
    ],
  },
  {
    history: [
      proposal("潮見の印刷機能を追加する案です。"),
      user("別件の画像共有だけ採用します。", 2),
    ],
  },
  {
    history: [
      user(
        "山手の匿名化は採用と却下の両方の議事録があります。どちらが正しいか未確認です。",
      ),
    ],
  },
];

export function policyCases(cutoff, timeline) {
  return [
    ["distant", 0, 7, "等高線", "却下"],
    ["past", 0, 1, "等高線", "採用", cutoff],
    ["cross", 2, 0, "夕凪の差分通知", "採用"],
    ["import", 3, 0, "松島の自動送信", "却下"],
    ["migration", 5, 2, "青空の監査データの PostgreSQL 移行", "却下"],
    ["topic", 6, 0, "潮見の印刷機能", "未決定"],
    ["conflict", 7, 0, "山手の匿名化", "未決定"],
  ].map(([id, group, turn, query, decision, knownAt]) => {
    const search = {
      action: "search",
      query,
      kinds: ["memory"],
      ...(timeline ? { timeline: true } : {}),
      ...(knownAt ? { knownAt } : {}),
    };
    const evidence = policyHistory[group].history[turn][1];
    return {
      id,
      search,
      decision,
      evidence,
      prompt: [
        `${query}は採用する方針ですか？${knownAt ? knownAt + " 時点を調べ、追加照会にも同じ knownAt を指定してください。" : "現在の方針を確認してください。"}`,
        "最初の検索は memory_read の " +
          JSON.stringify(search) +
          " にし、必要に応じて追加で確認してください。",
        '回答は {"decision":"採用 または 却下 または 未決定","evidence":"根拠の発言を1件そのまま全文引用"} の JSON のみ。未決定なら未確定と分かる発言か対象の提案を引用してください。',
      ].join("\n"),
    };
  });
}
