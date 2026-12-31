import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { createInterface } from "node:readline";
import { join, resolve } from "node:path";
import { promisify } from "node:util";
import AxeBuilder from "@axe-core/playwright";
import { chromium } from "playwright";

const binary = resolve(
  process.env.MEMNIVE_RUST_TEST_BINARY ??
    `target/debug/memnive${process.platform === "win32" ? ".exe" : ""}`,
);
const home = await mkdtemp(
  join(process.platform === "win32" ? tmpdir() : "/tmp", "mn-product-browser-"),
);
const env = { HOME: home, USERPROFILE: home, PATH: home };
if (process.env.SystemRoot) env.SystemRoot = process.env.SystemRoot;
const run = promisify(execFile);
const cli = (args) =>
  run(binary, [...args, "--home", home], { cwd: home, env, timeout: 60_000 });

// This runner owns the Dashboard and its Worker directly. On Windows a signal
// to a Node wrapper would skip its cleanup, so nothing here relies on one.
let dashboard;
let browser;
try {
  await cli(["install", "--json"]);
  dashboard = spawn(
    binary,
    ["dashboard", "--home", home, "--http", "--port", "0"],
    { cwd: home, env, stdio: ["ignore", "pipe", "inherit"] },
  );
  const lines = createInterface({ input: dashboard.stdout });
  const url = await new Promise((done, fail) => {
    // A Dashboard that stalls before listening fails the check instead of
    // hanging it; the deadline ends with either outcome.
    const deadline = setTimeout(
      () => fail(new Error("Dashboard did not report its address in 15 s")),
      15_000,
    );
    const settle = (callback) => (value) => {
      clearTimeout(deadline);
      callback(value);
    };
    dashboard.once("error", settle(fail));
    lines.once("close", () =>
      settle(fail)(new Error("Dashboard exited before reporting its address")),
    );
    lines.on("line", (line) => {
      const match = line.match(
        /^Dashboard listening at (http:\/\/127\.0\.0\.1:\d+\/\?token=[A-Za-z0-9_-]+)$/u,
      );
      if (match) settle(done)(match[1]);
    });
  });
  browser = await chromium.launch({ headless: true });
  // Axe opens its helper pages in the same context, so it needs an explicit one.
  const context = await browser.newContext({
    viewport: { width: 1365, height: 960 },
  });
  const page = await context.newPage();
  const errors = [];
  page.on("pageerror", (error) => errors.push(error.message));
  const response = await page.goto(url, { waitUntil: "networkidle" });
  assert.equal(response.status(), 200);
  assert.equal(page.url(), new URL("/", url).href);
  const session = await page.evaluate(async () => {
    const read = async (headers) => {
      const response = await fetch("/api/session", { headers });
      return response.status;
    };
    const secret = sessionStorage.getItem("memnive-csrf");
    return [await read({}), await read({ "x-memnive-csrf": secret })];
  });
  assert.deepEqual(session, [403, 200]);
  // The secret outlives a reload, although the address no longer carries it.
  await page.reload({ waitUntil: "networkidle" });
  await page.getByText("Connected", { exact: true }).first().waitFor();
  assert.equal(await page.title(), "MEMNIVE Dashboard");
  assert.deepEqual(errors, []);
  const { violations } = await new AxeBuilder({ page })
    .withTags(["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22aa"])
    .analyze();
  assert.deepEqual(
    violations.map(({ id }) => id),
    [],
  );
  console.log("Dashboard loaded with the Worker.");
} finally {
  await browser?.close();
  if (dashboard && dashboard.exitCode === null) {
    const closed = new Promise((done) => dashboard.once("close", done));
    dashboard.kill();
    await closed;
  }
  await cli(["worker", "stop", "--yes", "--json"]).catch(() => {});
  await rm(home, {
    recursive: true,
    force: true,
    ...(process.platform === "win32"
      ? { maxRetries: 10, retryDelay: 100 }
      : {}),
  });
}
