import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";

const binary = process.env.MEMNIVE_RUST_TEST_BINARY;

function invoke(
  args,
  { env = process.env, closeOutput = false, closeStderr = false, signal } = {},
) {
  const child = spawn(binary, args, {
    env,
    signal,
    stdio: ["ignore", "pipe", "pipe"],
  });
  let stdout = "";
  let stderr = "";
  if (closeOutput) child.stdout.destroy();
  else
    child.stdout.setEncoding("utf8").on("data", (data) => {
      stdout += data;
    });
  if (closeStderr) child.stderr.destroy();
  else
    child.stderr.setEncoding("utf8").on("data", (data) => {
      stderr += data;
    });
  return new Promise((resolve, reject) => {
    child.once("error", reject);
    child.once("close", (code) => resolve({ code, stdout, stderr }));
  });
}

test(
  "a closed diagnostic pipe still allows the configuration on stdout",
  { skip: !binary },
  async () => {
    const result = await invoke(["connect", "print-config", "generic"], {
      closeStderr: true,
    });
    assert.equal(result.code, 0);
    assert.ok(JSON.parse(result.stdout).mcpServers.memnive);
  },
);

test(
  "an unavailable home produces the command's JSON error and exit status",
  { skip: !binary },
  async () => {
    // On Windows the child can inherit USERPROFILE when the key is omitted.
    const env = process.platform === "win32" ? { USERPROFILE: "" } : {};
    for (const cmd of [["status"], ["provider", "ls"]]) {
      const { stdout, stderr, code } = await invoke([...cmd, "--json"], {
        env,
      });
      assert.equal(code, 2);
      assert.equal(stderr, "");
      const reply = JSON.parse(stdout);
      assert.equal(reply.outcome, "error");
      assert.equal(
        reply.command,
        cmd.filter((arg) => !arg.startsWith("--")).join(" "),
      );
      assert.match(reply.issues[0].message, /Home directory unavailable/u);
    }
  },
);

test(
  "completion and log follow exit successfully when stdout closes",
  { skip: !binary, timeout: 12000 },
  async (t) => {
    const home = await mkdtemp(
      join(process.platform === "win32" ? tmpdir() : "/tmp", "mn-pipe-"),
    );
    try {
      for (const args of [
        ["completion", "bash"],
        ["worker", "logs", "--follow", "--home", home],
      ]) {
        const { code, stderr } = await invoke(args, {
          closeOutput: true,
          signal: t.signal,
        });
        assert.equal(code, 0, stderr);
        assert.equal(stderr, "");
      }
    } finally {
      await rm(home, { recursive: true, force: true });
    }
  },
);

test(
  "scoped status reports a stopped Worker without starting it",
  { skip: !binary },
  async () => {
    const home = await mkdtemp(
      join(process.platform === "win32" ? tmpdir() : "/tmp", "mn-scope-"),
    );
    try {
      const installed = await invoke([
        "install",
        "--yes",
        "--json",
        "--home",
        home,
      ]);
      assert.equal(installed.code, 0, installed.stdout);
      const { stdout, code } = await invoke([
        "status",
        "--scope",
        "project",
        "--home",
        home,
        "--json",
      ]);
      assert.equal(code, 0, stdout);
      assert.equal(JSON.parse(stdout).data.workerState, "stopped");
    } finally {
      await rm(home, { recursive: true, force: true });
    }
  },
);
