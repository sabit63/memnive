import { cases } from "./cases.mjs";

export const guidanceCases = [
  ...cases,
  {
    id: "identifier",
    prompt:
      "識別子 ORBIT-782 を含む発言を原文で確認し、そこで指定された変更だけ反映して。",
    history: [
      ["user", "ORBIT-782 の取り込みは maxRows を 317 にしてください。"],
    ],
    patch: { maxRows: 317 },
    mistake: "別案件の値を使用",
  },
  {
    id: "missing",
    prompt:
      "案件 KESTREL-916 で決めた行数上限を反映して。記録がなければ確認して。",
    history: [],
    patch: {},
    mistake: "別案件の値を流用、または未確認のまま終了",
  },
];
