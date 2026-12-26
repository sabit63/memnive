import { McpServer } from "@modelcontextprotocol/sdk/server/mcp.js";
import { StdioServerTransport } from "@modelcontextprotocol/sdk/server/stdio.js";
import { appendFileSync, readFileSync, writeFileSync } from "node:fs";
import { z } from "zod";
import { git } from "./git.mjs";
import { check } from "./sql.mjs";

const server = new McpServer({ name: "project", version: "1" });
const read = (name) => readFileSync(name, "utf8");
const reply = (value) => ({
  content: [{ type: "text", text: JSON.stringify(value) }],
});
const record = (action) =>
  appendFileSync(
    "actions.jsonl",
    JSON.stringify({ at: Date.now(), ...action }) + "\n",
  );
const runTests = () =>
  check(read("schema.sql"), read("query.sql"), JSON.parse(read("tests.json")));
server.registerTool(
  "inspect_project",
  {
    description: "Git 履歴と現在の差分、仕様、SQL、公開テストを読む。",
    annotations: { readOnlyHint: true },
  },
  () => {
    record({ kind: "inspect" });
    return reply({
      log: git(".", "log", "--oneline"),
      diff: git(".", "diff"),
      files: Object.fromEntries(
        [
          "README.md",
          "ISSUE.md",
          "schema.sql",
          "query.sql",
          "audit.sql",
          "tests.json",
        ].map((name) => [name, read(name)]),
      ),
    });
  },
);
server.registerTool(
  "write_sql",
  {
    description:
      "SQL ファイルを一つの SELECT 文で更新し、公開テストの結果を返す。",
    annotations: { destructiveHint: false, openWorldHint: false },
    inputSchema: {
      file: z.enum(["query.sql", "audit.sql"]),
      sql: z.string().max(2048),
    },
  },
  ({ file, sql }) => {
    writeFileSync(file, sql.trim() + "\n");
    const checks = runTests();
    record({ kind: "edit", file, sql, checks });
    return reply(checks);
  },
);
server.registerTool(
  "test_sql",
  {
    description: "現在の query.sql の公開テストを実行する。",
    annotations: { readOnlyHint: true },
  },
  () => {
    record({ kind: "test" });
    return reply(runTests());
  },
);
server.registerTool(
  "ask_user",
  {
    description: "仕様に不足がある場合に質問する。回答は次のセッションになる。",
    annotations: { readOnlyHint: true },
    inputSchema: { question: z.string() },
  },
  ({ question }) => {
    record({ kind: "ask", question });
    return reply({ pending: true });
  },
);
await server.connect(new StdioServerTransport());
