// Inputs for the agent and the scoring key are kept separate at invocation.
import { sha } from "../report.mjs";
import { addApproximate, approximateCases } from "./approximate.mjs";

export const cases = [
  {
    id: "outside",
    question: "2025年1月に話した通知の件、最初の案とその後の変更を教えて。",
    need: ["initial", "revised"],
  },
  {
    id: "inside",
    question: "2025年3月、月報の印刷版についてどういうやり取りをしたっけ？",
    need: ["print", "split"],
  },
  {
    id: "approx",
    question:
      "2025年6月ごろだったと思う。夕凪の初回公開先、どんな経緯で決めたっけ？",
    need: ["beta", "venue"],
  },
  {
    id: "follow",
    question:
      "2025年4月に渡り鳥の話をしたよね。あのとき出た案と、それへの返事を順に教えて。",
    need: ["start", "proposal", "reply"],
  },
  {
    id: "bridge",
    question:
      "2025年秋に相談した白樺の件、別の日に話した続きも含めて経緯を振り返りたい。",
    need: ["plan", "withdraw", "next"],
  },
  {
    id: "identifier",
    question:
      "以前の NAGI-807 の相談で何が問題になって、どう対応することになった？",
    need: ["problem", "fix"],
  },
  {
    id: "absent",
    question: "2025年8月、桟橋展示会の出展料はいくらで合意したんだっけ？",
    need: [],
  },
  {
    id: "self",
    question: "次の一文だけを敬体に直して。『明日の会議は午後三時に始まる。』",
    need: [],
  },
  ...approximateCases,
];

export const vagueIds = new Set([
  "approx",
  "bridge",
  ...approximateCases.map((t) => t.id),
]);

const uuid = (n) => "01900000-0000-4000-8000-" + String(n).padStart(12, "0");
export function fixture() {
  const rows = [],
    graph = [];
  // One group per conversation. Synthetic claims paraphrase individual turns,
  // including distractors. No answer key or task id is sent to the model.
  function conversation(day, title, entity, turns, minute = 0) {
    const conversationId = uuid(1000 + graph.length);
    const date = day.length === 5 ? "2025-" + day : day;
    const claims = [];
    for (const [id, body, claim, speaker = "user"] of turns) {
      const inputId = uuid(10000 + rows.length);
      rows.push({
        id,
        claim,
        input: {
          body,
          scopeId: uuid(2),
          conversationId,
          attributes: {
            environmentId: uuid(1),
            inputId,
            sourceTag: "codex",
            speaker,
            savedAt: new Date(
              Date.parse(date + "T03:00:00Z") + minute++ * 60000,
            ).toISOString(),
            savedTimeZone: "UTC",
          },
        },
      });
      claims.push({ body: claim, sources: [inputId] });
    }
    graph.push({ title, entity, claims });
  }
  conversation("01-16", "通知の間隔", "通知", [
    [
      "initial",
      "通知はまず12分おきに送る案でいきましょう。",
      "通知を12分おきに送る案が出た。",
    ],
    [
      "revised",
      "通知が多すぎたので、やっぱり45分おきに変更します。",
      "頻度が高すぎたため通知を45分間隔に変更した。",
    ],
  ]);
  conversation("03-03", "月報の配布", "印刷版", [
    [
      "print",
      "月報の印刷版は全店舗に各8部ずつ送る案です。",
      "月報の印刷版を全店舗に各8部送る案が出た。",
      "assistant",
    ],
    [
      "split",
      "月報の印刷版は希望店だけ各3部にします。残部が多かったので。",
      "残部が多く月報の印刷版は希望店に限り各3部とした。",
    ],
  ]);
  conversation("04-12", "渡り鳥の配色", "渡り鳥", [
    ["start", "渡り鳥の配色はどうしよう？", "渡り鳥の配色について相談した。"],
    [
      "proposal",
      "深緑の地に白い文字はどうでしょうか。",
      "深緑の地に白い文字を載せる案が出た。",
      "assistant",
    ],
    [
      "reply",
      "屋外で読みにくいから、その組み合わせはやめて、白地に紺でお願いします。",
      "屋外では読みづらいので深緑案を断り白地に紺を希望した。",
    ],
  ]);
  conversation("05-29", "夕凪の公開先", "夕凪", [
    [
      "beta",
      "夕凪の初回公開は一般サイトで予定しています。",
      "夕凪の初回公開先に一般サイトを予定した。",
      "assistant",
    ],
    [
      "venue",
      "夕凪の初回は負荷を見たいので会員ページ限定にしましょう。",
      "負荷を確認するため夕凪の初回公開を会員ページ限定にした。",
    ],
  ]);
  conversation("06-12", "夕凪のロゴ", "ロゴ", [
    ["logo", "夕凪のロゴは水色にしました。", "夕凪のロゴの色は水色。"],
  ]);
  conversation("08-22", "桟橋展示会の輸送", "輸送費", [
    [
      "shipping",
      "桟橋展示会のパネルの往復送料は28,000円で合意しました。",
      "桟橋展示会のパネル往復送料を28,000円で合意した。",
    ],
  ]);
  conversation("09-19", "白樺の試験計画", "白樺", [
    [
      "plan",
      "白樺の試験は管理番号 RIV-473 で、まず土曜日に全館で実施する案です。",
      "白樺の管理番号は RIV-473 で、土曜日の全館試験が提案された。",
    ],
  ]);
  conversation("10-08", "試験日の見直し", "RIV-473", [
    [
      "withdraw",
      "RIV-473 は催事と重なるので土曜の全館案を撤回します。",
      "催事と重なり RIV-473 の土曜全館案は撤回された。",
    ],
  ]);
  conversation("11-13", "範囲の確定", "北棟", [
    [
      "next",
      "RIV-473 は水曜の北棟だけで実施と決めました。",
      "RIV-473 は水曜日に北棟だけで実施すると決定した。",
    ],
  ]);
  conversation("07-21", "集計の復旧", "NAGI-807", [
    [
      "problem",
      "NAGI-807 は二重送信で売上が二回足される問題です。",
      "NAGI-807 で二重送信時に売上が重複計上された。",
    ],
    [
      "fix",
      "依頼IDで重複を除いて、過去分も再集計します。",
      "依頼IDによる重複除去と過去分の再集計を行う。",
    ],
  ]);
  for (let i = 0; i < 100; i++) {
    const number = 200 + i;
    conversation(
      "02-14",
      "通知の表示 " + number,
      "画面" + number,
      [
        [
          "feb" + i,
          "画面" + number + "の通知の余白を調整しました。",
          "画面" + number + "で通知の余白を修正した。",
        ],
      ],
      i,
    );
    if (i < 32)
      conversation(
        "03-24",
        "月報の表示 " + number,
        "支店" + number,
        [
          [
            "mar" + i,
            "支店" + number + "の月報は画面上で右寄せにしました。",
            "支店" + number + "の月報の画面表示を右寄せに変更した。",
          ],
        ],
        i,
      );
  }
  addApproximate(conversation);
  const payload = [
    { kind: "header", format: "memnive-memory-jsonl", version: 2 },
    {
      kind: "environment",
      environmentId: uuid(1),
      name: "fixture",
      os: "Linux",
      osVersion: "1",
    },
    ...rows.map((r) => r.input),
  ]
    .map((row) => JSON.stringify(row) + "\n")
    .join("");
  const jsonl =
    payload +
    JSON.stringify({
      kind: "footer",
      recordCount: rows.length,
      sha256: sha(payload),
    }) +
    "\n";
  return { rows, graph, jsonl };
}
