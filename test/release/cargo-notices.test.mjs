import assert from "node:assert/strict";
import test from "node:test";
import { collectCargoNotices } from "../../scripts/package-release.mjs";

test("release notices include the private Core crates and bundled IPADIC notice", () => {
  const packages = collectCargoNotices();
  assert.ok(packages.some(({ name }) => name === "memnive-core"));
  const ipadic = packages.find(({ name }) => name === "memnive-ipadic");
  assert.ok(ipadic);
  const notice = ipadic.notices.find(
    ({ path }) => path === "vendor/NOTICE.txt",
  );
  assert.ok(notice);
  assert.match(notice.text, /mecab-ipadic/u);
  assert.match(notice.text, /Nara Institute of Science and Technology/u);
});
