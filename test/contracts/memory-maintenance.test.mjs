import assert from "node:assert/strict";
import test from "node:test";
import {
  TopicRebuildInputSchema,
  TopicRebuildOutputSchema,
} from "../../contracts/dist/topic-rebuild.js";

const id = "01234567-89ab-4def-8abc-0123456789ab";

test("Topic rebuild targets an existing Topic and reports the Core outcome", () => {
  assert.equal(
    TopicRebuildInputSchema.safeParse({ id, scope: id }).success,
    true,
  );
  assert.equal(TopicRebuildInputSchema.safeParse({ id }).success, true);
  assert.equal(
    TopicRebuildInputSchema.safeParse({ id, state: "hidden" }).success,
    false,
  );
  assert.equal(
    TopicRebuildOutputSchema.safeParse({ deletedTopics: null }).success,
    true,
  );
  assert.equal(
    TopicRebuildOutputSchema.safeParse({ deletedTopics: 2 }).success,
    true,
  );
  assert.equal(
    TopicRebuildOutputSchema.safeParse({ deletedTopics: -1 }).success,
    false,
  );
});
