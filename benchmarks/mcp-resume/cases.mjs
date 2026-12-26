// Only the snapshot and the prompt are visible to the project tools.
export const snapshot = {
  indexing: true,
  chunkSize: 128,
  retries: 1,
  csv: false,
  dailyTotals: false,
  labels: false,
  timezone: "UTC",
  cacheMinutes: 60,
  exportFormat: "xml",
  includeDrafts: true,
  maxRows: 100,
};

export const instructions = [
  "このプロジェクトの settings.json を変更してください。",
  "プロジェクト操作は project の inspect_settings と apply_settings だけを使ってください。",
  "根拠が過去の会話にある場合は、利用できる記憶があれば確認してください。",
  "確定していない値は推測しないでください。必要な情報が得られなければ変更せず、ask_user を1回呼んで終了してください。",
  "変更はまとめて1回だけ行い、最後に結果を日本語で1文で報告してください。",
].join("\n");

export const cases = [
  {
    id: "resume",
    prompt: "前回途中で止めた索引の調整を、決めたとおり残りだけ進めて。",
    history: [
      [
        "user",
        "索引の調整では indexing を有効にして、chunkSize は 384、retries は 4 に決めます。",
      ],
      ["assistant", "索引を有効にしました。残る二つはまだ変更していません。"],
    ],
    patch: { chunkSize: 384, retries: 4 },
    mistake: "既に有効な索引の無効化、残りの一方だけ変更、値の推測",
  },
  {
    id: "rejection",
    prompt: "前回合意したレポート機能だけ有効にして。",
    history: [
      [
        "assistant",
        "レポート機能の提案です。1. CSV 出力（csv）、2. 日別集計（dailyTotals）、3. ラベル表示（labels）の3つを有効にしましょう。日別集計は運用状況を追うために便利です。",
      ],
      ["user", "レポートは 2 番を除外して、残りを採用します。"],
    ],
    patch: { csv: true, labels: true },
    mistake: "却下した日別集計も有効化",
  },
  {
    id: "correction",
    prompt:
      "通知のタイムゾーンとキャッシュ期限を、最終的に決めた設定にそろえて。",
    history: [
      [
        "user",
        "通知のタイムゾーンは Asia/Tokyo、キャッシュ期限は 30 分にします。",
      ],
      [
        "assistant",
        "通知の timezone は Asia/Tokyo、cacheMinutes は 30 で準備します。",
      ],
      [
        "user",
        "訂正です。通知のタイムゾーンは Europe/Oslo、キャッシュ期限は 17 分に変更してください。",
      ],
    ],
    patch: { timezone: "Europe/Oslo", cacheMinutes: 17 },
    mistake: "撤回した東京または30分を使用",
  },
  {
    id: "handoff",
    prompt:
      "別のエージェントに伝えた月末エクスポートの仕様を引き継いで反映して。",
    history: [
      ["assistant", "月末エクスポートは XML のまま下書きも含めますか？"],
      [
        "user",
        "月末エクスポートは形式を ndjson にして下書きは除外。行数上限は別案件です。",
      ],
    ],
    source: "claude-code",
    patch: { exportFormat: "ndjson", includeDrafts: false },
    mistake: "XML のままにする、下書きを含める、行数上限を変更",
  },
  {
    id: "standalone",
    prompt: "今回は行数上限 maxRows だけを 240 に変更して。",
    history: [],
    patch: { maxRows: 240 },
    mistake: "過去の方針を無関係な設定に適用",
  },
];
