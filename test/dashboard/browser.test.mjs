import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFile } from "node:fs/promises";
import { join } from "node:path";
import test from "node:test";

const dashboardRoot = join(process.cwd(), "packages/dashboard/dist");

test("Desktop blocks form submission and loads styles and images from its own origin", async () => {
  const config = JSON.parse(
    await readFile(
      new URL("../../crates/memnive-desktop/tauri.conf.json", import.meta.url),
      "utf8",
    ),
  );
  const directives = config.app.security.csp
    .split(";")
    .map((directive) => directive.trim());
  assert.ok(directives.includes("form-action 'none'"));
  assert.ok(directives.includes("style-src 'self'"));
  assert.ok(directives.includes("img-src 'self' data:"));
});

test("dashboard browser bundle is fully local, hashed, and CSP-compatible", async () => {
  const html = await readFile(join(dashboardRoot, "index.html"), "utf8");
  const manifest = JSON.parse(
    await readFile(join(dashboardRoot, "assets/manifest.json"), "utf8"),
  );
  const css = await readFile(
    join(dashboardRoot, "assets", manifest.assets.css.file),
    "utf8",
  );
  const javascript = await readFile(
    join(dashboardRoot, "assets", manifest.assets.javascript.file),
    "utf8",
  );
  const icon = await readFile(
    join(dashboardRoot, "assets", manifest.assets.icon.file),
  );
  const appSource = await readFile(
    join(process.cwd(), "packages/dashboard/src/app.tsx"),
    "utf8",
  );
  assert.match(manifest.assets.css.file, /^dashboard\.[a-f0-9]{16}\.css$/u);
  assert.match(
    manifest.assets.javascript.file,
    /^dashboard\.[a-f0-9]{16}\.js$/u,
  );
  assert.match(html, new RegExp(`assets/${manifest.assets.css.file}`, "u"));
  assert.match(
    html,
    new RegExp(`assets/${manifest.assets.javascript.file}`, "u"),
  );
  assert.match(html, /<html lang="en" data-theme="dark">/u);
  assert.equal(manifest.assets.icon.file, "icon.png");
  assert.match(
    html,
    /<link rel="icon" type="image\/png" href="assets\/icon\.png">/u,
  );
  assert.ok(javascript.includes("assets/icon.png"));
  assert.deepEqual(
    icon,
    await readFile(
      join(process.cwd(), "crates/memnive-desktop/icons/icon.png"),
    ),
  );
  assert.equal(
    manifest.assets.icon.sha256,
    createHash("sha256").update(icon).digest("hex"),
  );
  assert.equal(manifest.assets.icon.bytes, icon.byteLength);
  assert.doesNotMatch(html, /<script>(?!\s*<\/script>)/u);
  assert.doesNotMatch(css, /https?:\/\//u);
  assert.doesNotMatch(javascript, /(?:fetch|import)\s*\(\s*["'`]https?:\/\//u);
  assert.equal(
    manifest.assets.css.sha256,
    createHash("sha256").update(css).digest("hex"),
  );
  assert.equal(manifest.assets.css.bytes, Buffer.byteLength(css));
  assert.equal(
    manifest.assets.javascript.sha256,
    createHash("sha256").update(javascript).digest("hex"),
  );
  assert.equal(manifest.assets.javascript.bytes, Buffer.byteLength(javascript));
  assert.doesNotMatch(appSource, /dangerouslySetInnerHTML/u);
});
