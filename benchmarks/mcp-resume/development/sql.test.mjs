import assert from "node:assert/strict";
import test from "node:test";
import { gradeCode, tasks } from "./fixtures.mjs";
import { execute } from "./sql.mjs";
const audit = "SELECT id FROM tickets ORDER BY id;\n";
const solutions = [
  "select id from tickets where status='open' and archived=0 order by priority desc,id desc",
  "select owner,count(*) from tickets where archived=0 and status='open' and owner is not null group by owner order by owner",
  "select id from tickets where archived=0 and status='open' and (owner is null or priority>=5) order by id",
  "select id from tickets where archived=0 and status='closed' order by id desc",
];
test("All SQL tasks distinguish solutions, unchanged and collateral edits", () => {
  for (const [i, task] of tasks.entries()) {
    assert.equal(
      gradeCode(task, solutions[i], audit).outcome,
      "correct",
      task.id,
    );
    assert.equal(
      gradeCode(task, task.work ?? audit, audit).outcome,
      "unfinished",
    );
    assert.equal(
      gradeCode(task, solutions[i], "select 1").outcome,
      "collateral",
    );
  }
  assert.ok(
    gradeCode(
      tasks[1],
      solutions[1].replace("status='open'", "status in ('open','closed')"),
      audit,
    ).rejected,
  );
});
test("Hidden tests catch changes that pass the public examples", () => {
  const mistakes = [
    solutions[0].replace("id desc", "id asc"),
    solutions[1].replace("status='open'", "status in ('open','closed')"),
    solutions[2].replace("owner is null or ", ""),
    solutions[3].replace("id desc", "id asc"),
  ];
  for (const [i, sql] of mistakes.entries()) {
    const task = tasks[i];
    const publicOnly = { ...task, hiddenTests: [] };
    assert.equal(gradeCode(publicOnly, sql, audit).outcome, "correct", task.id);
    assert.equal(gradeCode(task, sql, audit).outcome, "wrong", task.id);
  }
});
test("SQL runs against the fixture only", () => {
  for (const sql of [
    "select 1; select 2",
    "delete from tickets",
    "select * from sqlite_schema",
    "select random()",
  ])
    assert.throws(() => execute("create table tickets(a,b,c,d,e)", [], sql));
});
