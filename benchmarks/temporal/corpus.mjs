import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { sha } from "../report.mjs";

export const projects = ["port", "hall"];
export const askedAt = "2026-02-01";
const table = (name) =>
  readFileSync(join(import.meta.dirname, name + ".txt"), "utf8")
    .trim()
    .split("\n")
    .filter((line) => !line.startsWith("#"))
    .map((line) => line.split("|").map((x) => x.trim()));
const questions = table("questions");
const projectOf = (room) => room.slice(0, -2);
const dateOf = (room) =>
  new Date(Date.UTC(2024, Number(room.slice(-2)) - 1, 1))
    .toISOString()
    .slice(0, 10);
const events = table("events").map(
  ([
    room,
    id,
    profile,
    target,
    related,
    position,
    keys,
    question,
    response,
    memory,
    text,
    from,
    to,
    previous,
  ]) => {
    const at = dateOf(room);
    const claims =
      text === "-"
        ? []
        : text.split("／").map((text) => ({
            text,
            position,
            target,
            related,
            profile,
            from: from || at,
            to: to || null,
          }));
    return {
      room,
      previous,
      id,
      profile,
      target,
      related,
      position,
      keys: keys.split(" "),
      question,
      response,
      memory: memory === "-" ? null : memory,
      claims,
      at,
    };
  },
);

export function fixture(seed = "small-26") {
  const uuid = (key) => {
    const h = sha(seed + "/" + key);
    return [
      h.slice(0, 8),
      h.slice(8, 12),
      "4" + h.slice(13, 16),
      "a" + h.slice(17, 20),
      h.slice(20, 32),
    ].join("-");
  };
  const records = [],
    links = {};
  const background = new Map();
  for (const [room, ...lines] of table("dialogue")) {
    const project = projectOf(room),
      date = dateOf(room);
    const turns = lines.map((body, i) => ({ body, key: room + "-" + i }));
    background.set(
      room,
      turns.map((t) => uuid(t.key)),
    );
    const local = events.filter((e) => e.room === room);
    const slots = local
      .map(
        (e) =>
          2 *
          (1 +
            (parseInt(sha(seed + e.id).slice(0, 8), 16) %
              (lines.length / 2 - 1))),
      )
      .sort((a, b) => a - b);
    for (const [i, e] of local.entries()) {
      const slot = slots[i] + 2 * i;
      turns.splice(
        slot,
        0,
        { body: e.question, key: e.id + "-ask" },
        { body: e.response, key: e.id + "-reply" },
      );
      const log = [uuid(e.id + "-ask"), uuid(e.id + "-reply")];
      links[e.id] = {
        log,
        sources: e.memory
          ? [
              ...log,
              ...background.get(room),
              ...(e.previous ? background.get(e.previous) : []),
            ]
          : [],
        remember: e.memory ? uuid(e.id) : null,
      };
    }
    const add = (key, body, speaker, log, index, claims = []) =>
      records.push({
        project,
        id: uuid(key),
        body,
        speaker,
        log,
        conversation: uuid(room + (log ? "-chat" : "-notes")),
        at: Date.parse(date) + 60000 * index,
        claims,
      });
    turns.forEach(({ key, body }, i) =>
      add(key, body, i % 2 ? "担当者" : "相談者", true, i),
    );
    local
      .filter((e) => e.memory)
      .forEach((e, i) =>
        add(e.id, e.memory, "記録係", false, turns.length + i, e.claims),
      );
  }
  const tasks = questions.map(
    ([
      ,
      project,
      split,
      scenario,
      id,
      past,
      asOf,
      overlap,
      query,
      paraphrase,
      question,
      expected,
      needs,
      forbidden = "",
      obsolete = "",
    ]) => {
      const required = needs === "-" ? [] : needs.split(" ");
      const alternatives = required.map((key) => {
        const { log, remember } = links[key];
        return [log[1], ...(remember ? [remember] : [])];
      });
      const evidence = alternatives.length
        ? alternatives.reduce(
            (sets, choices) =>
              sets.flatMap((set) => choices.map((id) => [...set, id])),
            [[]],
          )
        : [];
      const old = obsolete
        ? obsolete
            .split(" ")
            .flatMap((id) =>
              [links[id].log[1], links[id].remember].filter(Boolean),
            )
        : [];
      return {
        project,
        split,
        scenario,
        id,
        past,
        asOf: asOf || null,
        askedAt,
        overlap,
        query,
        paraphrase,
        question,
        expected,
        required,
        evidence,
        forbidden,
        old,
      };
    },
  );
  return { seed, events, records, links, tasks };
}

export const corpus = fixture();
export const digest = sha(JSON.stringify(corpus));
// Trial selection does not change the corpus used by the saved graphs and vectors.
export const agentTasks = corpus.tasks.filter((_, index) => {
  const [mark] = questions[index];
  assert(mark === "-" || mark === "agent", "Invalid agent selection");
  return mark === "agent";
});
export const arms = ["B", "C", "D", "fixed", "luna", "haiku"];
export const usesVectors = (arm) =>
  ["D", "fixed", "luna", "haiku"].includes(arm);
export const scopes = (project) => [project, project + "-log"];
export function input(arm) {
  assert(arms.includes(arm));
  return Object.fromEntries(
    projects.map((project) => [
      project,
      corpus.records
        .filter((r) => r.project === project && (arm !== "B" || r.log))
        .map(({ body, speaker, log, conversation, at, claims }) => ({
          body,
          speaker,
          log,
          conversation,
          at,
          claims: arm === "fixed" ? claims : [],
        })),
    ]),
  );
}
