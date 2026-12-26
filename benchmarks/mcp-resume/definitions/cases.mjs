import { cases } from "../cases.mjs";
export const corpus = [
  ...cases,
  {
    id: "history",
    history: [
      ["user", "雪原の監視の retries は 7 に決定します。"],
      ["user", "雪原の監視の retries は 9 に訂正します。", undefined, true],
    ],
    patch: { retries: 7 },
    prompt:
      "雪原の監視について {cutoff} 時点で記録されていた決定を、記録時点を指定して検索し、当時の retries だけを反映して。",
  },
  {
    id: "original",
    history: [
      ["user", "COBALT-381 の正式な決定は、cacheMinutes を 23 にします。"],
    ],
    patch: { cacheMinutes: 23 },
    prompt:
      "COBALT-381 を検索し、該当する Memory の原文を get で取得してから指定された変更を反映して。",
  },
  {
    id: "pages",
    history: [
      [
        "user",
        "SABLE-824 の仕様書。" +
          "移行時の作業記録を確認しました。".repeat(79) +
          "最終決定として chunkSize を 512 にします。",
      ],
    ],
    patch: { chunkSize: 512 },
    prompt:
      "SABLE-824 の Memory を探し、get の charBudget を 1400 として続きも最後まで取得し、末尾の決定を反映して。",
  },
];
