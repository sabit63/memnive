import assert from "node:assert/strict";
import {
  mkdtemp,
  readFile,
  readdir,
  rm,
  stat,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { buildDashboardAssets } from "../../packages/dashboard/build.mjs";

// Cargo rebuilds every crate above these files when one is written again.
test("a repeated build writes only the assets whose content changed", async (t) => {
  const directory = await mkdtemp(join(tmpdir(), "memnive-ui-build-"));
  t.after(() => rm(directory, { recursive: true, force: true }));
  const outputDirectory = join(directory, "dist");
  const stylesPath = join(directory, "styles.css");
  const build = async (css) => {
    await writeFile(stylesPath, css);
    const { cssFile } = await buildDashboardAssets({
      outputDirectory,
      stylesPath,
    });
    const names = (await readdir(outputDirectory, { recursive: true })).sort();
    const modified = {};
    for (const name of names) {
      const entry = await stat(join(outputDirectory, name), { bigint: true });
      if (entry.isFile()) modified[name] = entry.mtimeNs;
    }
    return { cssFile: join("assets", cssFile), modified };
  };

  const first = await build("a { color: red; }");
  await writeFile(join(outputDirectory, "assets/stale.js"), "");
  const repeated = await build("a { color: red; }");
  assert.deepEqual(repeated, first);

  const changed = await build("a { color: blue; }");
  assert.equal(changed.modified[first.cssFile], undefined);
  assert.match(
    await readFile(join(outputDirectory, changed.cssFile), "utf8"),
    /color: blue/u,
  );
  const icon = join("assets", "icon.png");
  assert.equal(changed.modified[icon], first.modified[icon]);
  const index = await readFile(join(outputDirectory, "index.html"), "utf8");
  assert.ok(index.includes(changed.cssFile.replaceAll("\\", "/")));
});
