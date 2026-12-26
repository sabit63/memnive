import { spawn } from "node:child_process";
import { createInterface } from "node:readline";
import { view, help } from "./variants.mjs";
const [variant, access, binary, ...args] = process.argv.slice(2);
const backend = spawn(binary, args, { stdio: ["pipe", "pipe", "inherit"] });
const send = (stream, message) => stream.write(JSON.stringify(message) + "\n");
const result = (id, value) =>
  send(process.stdout, { jsonrpc: "2.0", id, result: value });
let description;
createInterface({ input: backend.stdout }).on("line", (line) => {
  const message = JSON.parse(line);
  if (message.result?.tools) {
    description = help(
      message.result.tools.find((t) => t.name === "memory_read"),
    );
    message.result.tools = view(message.result.tools, variant, access);
  }
  send(process.stdout, message);
});
const input = createInterface({ input: process.stdin });
input.on("line", (line) => {
  const message = JSON.parse(line);
  if (message.method === "tools/call") {
    const name = message.params.name;
    if (name === "memory_help" && variant === "help" && description)
      return result(message.id, {
        content: [{ type: "text", text: description }],
      });
    if (access === "read" && name !== "memory_read")
      return result(message.id, {
        isError: true,
        content: [{ type: "text", text: "Read-only experiment" }],
      });
  }
  send(backend.stdin, message);
});
input.on("close", () => backend.stdin.end());
backend.on("exit", (code) => process.exit(code ?? 1));
