import { execFile, spawn } from "node:child_process";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { parseArgs, promisify } from "node:util";
const { values } = parseArgs({
  args: process.argv.slice(2).filter((arg) => arg !== "--"),
  options: { port: { type: "string", default: "0" } },
});
const port = Number(values.port);
if (!Number.isInteger(port) || port < 0 || port > 65535)
  throw new Error("Invalid port.");
const binary = resolve(
  process.env.MEMNIVE_RUST_TEST_BINARY ??
    `target/debug/memnive${process.platform === "win32" ? ".exe" : ""}`,
);
// Ctrl-C or SIGTERM stops the preparation or the Dashboard; either way the
// cleanup below stops the detached Worker and removes the temporary home.
const cancellation = new AbortController();
const { signal } = cancellation;
let server;
const cancel = () => {
  cancellation.abort();
  if (server?.exitCode === null) server.kill("SIGTERM");
};
process.once("SIGINT", cancel);
process.once("SIGTERM", cancel);
const home = await mkdtemp(
  join(process.platform === "win32" ? tmpdir() : "/tmp", "mn-dashboard-debug-"),
);
const env = {
  HOME: home,
  USERPROFILE: home,
  PATH: home,
};
if (process.env.SystemRoot) env.SystemRoot = process.env.SystemRoot;
const run = promisify(execFile);
const cli = (args, options = { signal }) =>
  run(binary, [...args, "--home", home], {
    cwd: home,
    env,
    timeout: 60_000,
    ...options,
  });
try {
  await cli(["install", "--json"]);
  signal.throwIfAborted();
  server = spawn(
    binary,
    ["dashboard", "--home", home, "--http", "--port", String(port)],
    { cwd: home, env, stdio: ["ignore", "inherit", "inherit"] },
  );
  await new Promise((done, fail) => {
    server.once("error", fail);
    server.once("close", (code) => {
      process.exitCode = code ?? 0;
      done();
    });
  });
} catch (error) {
  // A cancelled preparation ends quietly, like an interrupted Dashboard.
  if (!signal.aborted) throw error;
  process.exitCode = 130;
} finally {
  process.removeListener("SIGINT", cancel);
  process.removeListener("SIGTERM", cancel);
  if (server && server.exitCode === null) server.kill("SIGTERM");
  await cli(["worker", "stop", "--yes", "--json"], {}).catch(() => {});
  await rm(home, { recursive: true, force: true });
}
