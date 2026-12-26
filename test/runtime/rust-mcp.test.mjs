import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { once } from "node:events";
import { access, mkdir, mkdtemp, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";
import { test } from "node:test";
import { promisify } from "node:util";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";
import { StreamableHTTPClientTransport } from "@modelcontextprotocol/sdk/client/streamableHttp.js";

const options = {
  skip: !process.env.MEMNIVE_RUST_TEST_BINARY,
  timeout: 60_000,
};

async function fixture(t) {
  const binary = resolve(process.env.MEMNIVE_RUST_TEST_BINARY);
  const home = await mkdtemp(
    join(process.platform === "win32" ? tmpdir() : "/tmp", "mn-mcp-"),
  );
  const cwd = join(home, "project");
  await mkdir(cwd);
  const env = {
    HOME: home,
    USERPROFILE: home,
    PATH: home,
    MEMNIVE_READ_SCOPES: "global",
    MEMNIVE_WRITE_SCOPES: "global",
  };
  if (process.env.SystemRoot) env.SystemRoot = process.env.SystemRoot;
  const run = promisify(execFile);
  const cli = (args) =>
    run(binary, [...args, "--home", home], { cwd, env, timeout: 20_000 });
  t.after(async () => {
    await cli(["worker", "stop", "--yes", "--json"]).catch(() => {});
    await rm(home, {
      recursive: true,
      force: true,
      maxRetries: 10,
      retryDelay: 100,
    });
  });
  return { binary, home, cwd, env, cli };
}

async function exerciseTools(client) {
  const tools = await client.listTools();
  assert.deepEqual(
    tools.tools.map((t) => t.name),
    ["memory_read", "memory_write", "memory_forget"],
  );
  assert.equal(tools.tools[0].outputSchema, undefined);
  const call = (name, args) => client.callTool({ name, arguments: args });
  const session = await call("memory_read", { action: "session" });
  assert.equal(session.isError, false, JSON.stringify(session));
  assert.match(session.content[0].text, /Default write scope: `global`/u);
  const original = "Retaining the celestial chart";
  const saved = await call("memory_write", {
    action: "remember",
    content: original,
    scope: "global",
  });
  assert.equal(saved.isError, false, JSON.stringify(saved));
  const { ref } = saved.structuredContent;
  assert.match(ref, /^m_[a-f0-9]{32}$/u);
  assert.deepEqual(saved.structuredContent, {
    status: "stored",
    stored: true,
    ref,
  });
  const search = await call("memory_read", {
    action: "search",
    query: "celestial",
    scopes: ["global"],
  });
  assert.equal(search.isError, false, JSON.stringify(search));
  assert.equal(search.structuredContent, undefined);
  assert.match(search.content[0].text, /Candidates: 1/u);
  assert.ok(search.content[0].text.includes(ref));
  const record = await call("memory_read", { action: "get", ref });
  assert.equal(record.isError, false, JSON.stringify(record));
  assert.ok(record.content[0].text.includes(original));
  const preview = await call("memory_forget", {
    action: "preview",
    refs: [ref],
  });
  assert.equal(preview.isError, false, JSON.stringify(preview));
  assert.equal(preview.structuredContent.items[0].ref, ref);
  const [execute] = preview.structuredContent.nextCalls;
  assert.equal(execute.name, "memory_forget");
  assert.equal(execute.arguments.scope, "global");
  assert.match(execute.arguments.confirmation, /^[0-9]+\.[a-f0-9]{64}$/u);
  return { execute, ref };
}

test(
  "Rust MCP connects to a real Worker and exposes the current tool flow",
  options,
  async (t) => {
    const { binary, home, cwd, env, cli } = await fixture(t);
    await cli(["install", "--json"]);
    const clients = [];
    const connect = async (admin = false) => {
      const client = new Client({ name: "mcp-regression", version: "2" });
      clients.push(client);
      const transport = new StdioClientTransport({
        command: binary,
        args: [
          "serve",
          "--home",
          home,
          ...(admin ? ["--admin"] : []),
          "--session",
          "memory-session",
        ],
        cwd,
        env: { ...env, MEMNIVE_NO_CAPTURE: "1" },
        stderr: "pipe",
      });
      const errors = [];
      transport.stderr.on("data", (chunk) => errors.push(chunk.toString()));
      try {
        await client.connect(transport);
      } catch (cause) {
        throw new Error(errors.join("").trim() || "MCP startup failed", {
          cause,
        });
      }
      return client;
    };
    try {
      const client = await connect();
      const { execute, ref } = await exerciseTools(client);
      const forgotten = await client.callTool(execute);
      assert.equal(forgotten.isError, false, JSON.stringify(forgotten));
      assert.deepEqual(forgotten.structuredContent, { forgotten: [ref] });
      const missing = await client.callTool({
        name: "memory_read",
        arguments: { action: "get", ref },
      });
      assert.equal(missing.isError, false, JSON.stringify(missing));
      assert.match(missing.content[0].text, /No readable record/u);
      const admin = await connect(true);
      const adminTools = (await admin.listTools()).tools;
      assert.deepEqual(
        adminTools.map((tool) => tool.name),
        ["memory_admin"],
      );
    } finally {
      await Promise.allSettled(clients.map((c) => c.close()));
    }
  },
);

test(
  "Streamable HTTP runs the SDK tool flow and recovers after Worker shutdown",
  options,
  async (t) => {
    const { binary, home, cwd, env, cli } = await fixture(t);
    await assert.rejects(
      cli(["serve", "--http", "--port", "0"]),
      /Memnive has not been initialized/u,
    );
    await assert.rejects(access(join(home, ".memnive")), { code: "ENOENT" });
    await cli(["install", "--json"]);
    const server = spawn(
      binary,
      ["serve", "--home", home, "--http", "--port", "0"],
      {
        cwd,
        env,
        stdio: ["ignore", "pipe", "pipe"],
        signal: t.signal,
      },
    );
    const closed = once(server, "close");
    const clients = [];
    try {
      const output = [];
      server.stdout.on("data", (chunk) => output.push(chunk.toString()));
      const lines = createInterface({ input: server.stderr });
      let url;
      for await (const line of lines) {
        output.push(line);
        const match =
          /^MCP listening on (http:\/\/127\.0\.0\.1:\d+\/mcp)$/u.exec(line);
        if (match) url = new URL(match[1]);
        if (line.startsWith("Bearer token file: ")) break;
      }
      assert.ok(url, "MCP HTTP server failed to start");
      const token = (
        await readFile(join(home, ".memnive", "mcp.token"), "utf8")
      ).trim();
      assert.ok(token && !output.join("").includes(token));
      const headers = { Authorization: `Bearer ${token}` };
      const connect = async () => {
        const client = new Client({ name: "http-regression", version: "1" });
        clients.push(client);
        const transport = new StreamableHTTPClientTransport(url, {
          requestInit: { headers },
        });
        await client.connect(transport);
        assert.ok(transport.sessionId);
        return { client, transport };
      };
      const ping = async (id) => {
        const response = await fetch(url, {
          method: "POST",
          headers: {
            ...headers,
            "Content-Type": "application/json",
            "Mcp-Session-Id": id,
          },
          body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "ping" }),
        });
        await response.body?.cancel();
        return response.status;
      };
      const { client, transport } = await connect();
      await exerciseTools(client);
      const id = transport.sessionId;
      await transport.terminateSession();
      assert.equal(await ping(id), 404);

      const before = await connect();
      await cli(["worker", "stop", "--yes", "--json"]);
      const status = await cli(["worker", "status", "--json"]);
      assert.equal(JSON.parse(status.stdout).data.state, "stopped");
      assert.equal(await ping(before.transport.sessionId), 404);
      const after = await connect();
      const session = await after.client.callTool({
        name: "memory_read",
        arguments: { action: "session" },
      });
      assert.match(session.content[0].text, /Capture: false/u);
      await after.transport.terminateSession();
    } finally {
      await Promise.allSettled(clients.map((c) => c.close()));
      server.kill();
      await closed;
    }
  },
);
