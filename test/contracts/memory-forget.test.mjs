import assert from "node:assert/strict";
import test from "node:test";
import {
  MemoryForgetInputSchema,
  MemoryForgetOutputSchema,
} from "../../contracts/dist/worker-memory-forget.js";

const id = "01234567-89ab-4def-8abc-0123456789ab";
const issuedAt = "2020-01-01T00:00:00Z";
const confirmation = { issuedAt, hmac: "a".repeat(64) };
const preview = {
  mode: "preview",
  targets: [
    { kind: "memory", id },
    { kind: "claim", id },
    { ref: { kind: "topic", id, knownAt: issuedAt } },
  ],
};

test("Forget preview accepts one to 100 Memory, Claim and Topic targets", () => {
  assert.equal(MemoryForgetInputSchema.safeParse(preview).success, true);
  for (const input of [
    { ...preview, targets: [] },
    { ...preview, targets: Array(101).fill(preview.targets[0]) },
    { ...preview, targets: [{ kind: "entity", id }] },
    { ...preview, targets: [{ ref: { kind: "claim", id } }] },
  ]) {
    assert.equal(
      MemoryForgetInputSchema.safeParse(input).success,
      false,
      JSON.stringify(input),
    );
  }
});

test("Forget execute requires the resolved IDs, Scope and stateless confirmation", () => {
  const execution = { mode: "execute", scope: id, ids: [id], confirmation };
  assert.equal(MemoryForgetInputSchema.safeParse(execution).success, true);
  for (const input of [
    { ...execution, scope: undefined },
    { ...execution, ids: undefined },
    { ...execution, confirmation: undefined },
    { ...execution, confirmation: { ...confirmation, hmac: "a" } },
  ]) {
    assert.equal(
      MemoryForgetInputSchema.safeParse(input).success,
      false,
      JSON.stringify(input),
    );
  }
  assert.equal(
    MemoryForgetOutputSchema.safeParse({
      mode: "preview",
      scope: id,
      items: [
        {
          id,
          excerpt: {
            text: "x",
            start: 0,
            end: 1,
            total: 3,
            omittedBefore: false,
            omittedAfter: true,
          },
        },
      ],
      confirmation,
      notices: [{ code: "KNOWLEDGE_REBUILT", values: {} }],
    }).success,
    true,
  );
  assert.equal(
    MemoryForgetOutputSchema.safeParse({ mode: "execute", ids: [id] }).success,
    true,
  );
});
