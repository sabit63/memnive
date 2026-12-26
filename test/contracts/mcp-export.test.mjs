import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import Ajv2020 from "ajv/dist/2020.js";

const contract = JSON.parse(
  readFileSync(
    new URL(
      "../../contracts/generated/mcp/memory-admin.contract.v1.json",
      import.meta.url,
    ),
    "utf8",
  ),
);
const validate = new Ajv2020({ strict: true, validateFormats: false }).compile(
  contract.inputSchema,
);
const id = "01900000-0000-4000-8000-000000000001";

test("administrative export uses Worker names and an entry-only character budget", () => {
  for (const [fields, expected] of [
    [{ ids: [id] }, true],
    [{ ids: [id], knownAt: "2020-01-01T00:00:00Z", charBudget: 256000 }, true],
    [{ ids: [id], charBudget: 999 }, false],
    [{ ids: [id], charBudget: 256001 }, false],
    [{ ids: [id], charBudget: 1000.5 }, false],
    [{ ids: [] }, false],
  ]) {
    const input = { action: "export", ...fields };
    assert.equal(validate(input), expected, JSON.stringify(input));
  }
});
