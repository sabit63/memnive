import assert from "node:assert/strict";
import test from "node:test";
import {
  defaultForm,
  findInput,
  rankedInput,
  type SearchForm,
} from "../../packages/dashboard/src/search-filters.js";

const first = "2026-11-01T10:05";
const last = "2026-11-20T09:10";
const from = new Date(first).toISOString();
const to = new Date(last).toISOString();
const requiredRange =
  "Enter both period boundaries in chronological order. End times are exclusive.";

void test("Any time ignores retained dates, including invalid dates", () => {
  const form = {
    ...defaultForm,
    savedFrom: "invalid",
    savedTo: last,
    occurredFrom: last,
    occurredTo: first,
    validFirst: "invalid",
    validLast: last,
  };
  assert.deepEqual(rankedInput(form), rankedInput(defaultForm));
  assert.deepEqual(findInput(form).period, {});
  assert.equal(findInput({ ...form, query: "stars" }).period, undefined);
});

void test("Observed supports either boundary independently", () => {
  const form: SearchForm = {
    ...defaultForm,
    observedMode: "period",
  };
  for (const build of [rankedInput, findInput]) {
    assert.deepEqual(build({ ...form, savedFrom: first }).period, {
      from,
      to: undefined,
    });
    assert.deepEqual(build({ ...form, savedTo: last }).period, {
      from: undefined,
      to,
    });
    assert.deepEqual(
      build({ ...form, savedFrom: first, savedTo: last }).period,
      { from, to },
    );
    assert.throws(() => build({ ...form, savedFrom: last, savedTo: first }), {
      message: "A period must start before it ends. End times are exclusive.",
    });
    assert.throws(() => build({ ...form, savedTo: "invalid" }), {
      message: "Enter a valid date and time.",
    });
  }
  for (const key of ["knownAt", "knownSince"])
    assert.equal(Object.hasOwn(rankedInput(form), key), false);
});

void test("Occurred and Valid retain their ranked input shapes and required boundaries", () => {
  const form: SearchForm = {
    ...defaultForm,
    occurredMode: "period",
    occurredFrom: first,
    occurredTo: last,
    validMode: "period",
    validFirst: first,
    validLast: last,
    validMatch: "covers",
  };
  assert.deepEqual(rankedInput(form).conditions, {
    ...rankedInput(defaultForm).conditions,
    occurredPeriod: { from, to },
    validity: { kind: "period", range: { from, to }, mode: "covers" },
  });
  assert.deepEqual(
    rankedInput({ ...form, validMode: "at" }).conditions?.validity,
    {
      kind: "at",
      at: from,
    },
  );
  for (const missingOrReversed of [
    { occurredFrom: "", occurredTo: "" },
    { occurredTo: "" },
    { occurredTo: first },
    { validFirst: "" },
    { validLast: first },
  ]) {
    assert.throws(() => rankedInput({ ...form, ...missingOrReversed }), {
      message: requiredRange,
    });
  }
  for (const invalid of [
    { occurredTo: "invalid" },
    { validFirst: "invalid" },
  ] as const) {
    assert.throws(() => rankedInput({ ...form, ...invalid }), {
      message: "Enter a valid date and time.",
    });
  }
  assert.throws(
    () => rankedInput({ ...form, validMode: "at", validFirst: "" }),
    {
      message: "Enter an applicability time.",
    },
  );
});
