import assert from "node:assert/strict";
import { once } from "node:events";
import { createServer } from "node:http";
import { readFileSync, existsSync, writeFileSync, renameSync } from "node:fs";
import { join } from "node:path";
import { models, sha } from "../report.mjs";
import { digest } from "./corpus.mjs";

const defaultFile = join(import.meta.dirname, "vectors.json");
export const provider = {
  model: "text-embedding-bge-m3",
  dimensions: 1024,
  maxChars: 1500,
  minSimilarity: 0.73,
  entityMinSimilarity: 0.85,
};
export const header = {
  digest,
  provider,
  endpoint: "http://127.0.0.1:5455/v1/embeddings",
};

export function unpack(entries, text) {
  const key = sha(text);
  assert(Object.hasOwn(entries, key), "Missing replay vector: " + key);
  const buffer = Buffer.from(entries[key], "base64");
  assert.equal(buffer.length, provider.dimensions * 4);
  return Array.from({ length: provider.dimensions }, (_, i) =>
    buffer.readFloatLE(4 * i),
  );
}
export function pack(vector) {
  assert.equal(vector.length, provider.dimensions);
  assert(vector.every(Number.isFinite) && vector.some((x) => x !== 0));
  const buffer = Buffer.alloc(vector.length * 4);
  vector.forEach((n, i) => buffer.writeFloatLE(n, 4 * i));
  return buffer.toString("base64");
}
async function live(input) {
  const response = await fetch(header.endpoint, {
    method: "POST",
    redirect: "error",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({
      model: provider.model,
      input,
      encoding_format: "float",
    }),
    signal: AbortSignal.timeout(90000),
  });
  assert(response.ok, "bge-m3 returned " + response.status);
  const { data, model } = await response.json();
  if (model !== undefined) assert.equal(model, provider.model);
  data.sort((a, b) => a.index - b.index);
  assert.equal(data.length, input.length);
  return data.map(({ index, embedding }, i) => {
    assert.equal(i, index);
    return embedding;
  });
}

function readVectors(path, expected) {
  const cache = JSON.parse(readFileSync(path));
  assert.deepEqual(cache.header, expected);
  assert.equal(
    cache.hash,
    sha(JSON.stringify(cache.entries)),
    "Vector hash mismatch",
  );
  return cache.entries;
}

// A generated graph can read the shared file but only writes to its own directory.
export async function withVectors(mode, fn, file = defaultFile, graph) {
  assert(["record", "replay", "probe", "live"].includes(mode));
  const probe = mode === "probe";
  const path = graph ? join(graph.dir, "vectors.json") : file;
  const expected = graph
    ? {
        ...header,
        digest: graph.digest ?? digest,
        generationModel: models[graph.arm],
      }
    : header;
  const shared =
    graph && expected.digest === digest ? readVectors(file, header) : {};
  const entries =
    mode === "replay" || (mode === "record" && existsSync(path))
      ? readVectors(path, expected)
      : {};
  const replay =
    graph && mode === "replay" ? { ...entries, ...shared } : entries;
  let failure;
  const server = createServer(async (req, res) => {
    try {
      assert.equal(req.url, "/v1/embeddings");
      let body = "";
      req.setEncoding("utf8");
      for await (const chunk of req) body += chunk;
      const { model, input } = JSON.parse(body);
      assert.equal(model, provider.model);
      let actual;
      if (mode === "record" || mode === "live") {
        actual = await live(input);
        input.forEach((s, i) => {
          const encoded = pack(actual[i]);
          const key = sha(s);
          if (mode === "record" && !Object.hasOwn(shared, key))
            entries[key] ??= encoded;
        });
      }
      const data = input.map((s, index) => {
        if (probe) {
          const key = sha(s);
          const offset = parseInt(key.slice(0, 5), 16) % 1024;
          entries[key] = pack(
            Array.from({ length: 1024 }, (_, i) => Number(i === offset)),
          );
        }
        return { index, embedding: actual?.[index] ?? unpack(replay, s) };
      });
      res.writeHead(200, { "content-type": "application/json" });
      res.end(JSON.stringify({ data }));
    } catch (e) {
      failure ??= e;
      res.writeHead(400);
      res.end("Invalid embedding request");
    }
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const check = () => {
    if (failure) throw failure;
  };
  let result;
  try {
    result = await fn({
      endpoint: "http://127.0.0.1:" + server.address().port + "/v1/embeddings",
      check,
      entries,
    });
  } finally {
    await new Promise((resolve) => server.close(resolve));
    // A missing vector remains fatal even if the Worker used lexical fallback.
    check();
  }
  if (mode === "record") {
    const ordered = Object.fromEntries(
      Object.entries(entries).sort(([a], [b]) => a.localeCompare(b)),
    );
    const json =
      JSON.stringify(
        {
          header: expected,
          entries: ordered,
          hash: sha(JSON.stringify(ordered)),
        },
        null,
        2,
      ) + "\n";
    writeFileSync(path + ".tmp", json);
    renameSync(path + ".tmp", path);
  }
  return result;
}
