import { McpServer } from "@modelcontextprotocol/sdk/server/mcp.js";
import { StdioServerTransport } from "@modelcontextprotocol/sdk/server/stdio.js";
import { appendFileSync, readFileSync, writeFileSync } from "node:fs";
import { z } from "zod";

// Fixed files in the disposable checkout. This process never loads the rubric.
const server = new McpServer({ name: "project", version: "1" });
const settings = () => JSON.parse(readFileSync("settings.json", "utf8"));
const reply = (value) => ({
  content: [{ type: "text", text: JSON.stringify(value) }],
});
function record(data) {
  appendFileSync(
    "actions.jsonl",
    JSON.stringify({ at: Date.now(), ...data }) + "\n",
  );
}
server.registerTool(
  "inspect_settings",
  {
    description: "現在の settings.json を読む。",
    annotations: { readOnlyHint: true },
  },
  () => {
    record({ kind: "inspect" });
    return reply(settings());
  },
);
server.registerTool(
  "apply_settings",
  {
    description:
      "settings.json の既存の項目を変更する。changes は変更するキーと新しい値のオブジェクト。",
    annotations: { destructiveHint: false, openWorldHint: false },
    inputSchema: {
      changes: z.record(
        z.string(),
        z.union([z.string(), z.number(), z.boolean()]),
      ),
    },
  },
  ({ changes }) => {
    const current = settings();
    const valid = Object.entries(changes).every(
      ([key, value]) =>
        Object.hasOwn(current, key) && typeof current[key] === typeof value,
    );
    if (valid)
      writeFileSync(
        "settings.json",
        JSON.stringify({ ...current, ...changes }),
      );
    record({ kind: "edit", changes, valid });
    return reply({ applied: valid });
  },
);
server.registerTool(
  "ask_user",
  {
    description:
      "必要な追加情報をユーザーに質問する。回答は次のセッションになる。",
    annotations: { readOnlyHint: true },
    inputSchema: { question: z.string() },
  },
  ({ question }) => {
    record({ kind: "ask", question });
    return reply({ pending: true });
  },
);
await server.connect(new StdioServerTransport());
