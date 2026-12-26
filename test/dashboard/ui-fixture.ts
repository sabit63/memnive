import React from "react";
import { JSDOM } from "jsdom";
import {
  DashboardApi,
  type JsonRecord,
} from "../../packages/dashboard/src/api.js";
import { knownAt, scopeId, otherScope } from "./knowledge-fixtures.js";

export const dom = new JSDOM("<!doctype html><html><body></body></html>", {
  url: "http://127.0.0.1/",
});
Object.defineProperties(globalThis, {
  React: { configurable: true, value: React },
  document: { configurable: true, value: dom.window.document },
  HTMLElement: { configurable: true, value: dom.window.HTMLElement },
  File: { configurable: true, value: dom.window.File },
  FormData: { configurable: true, value: dom.window.FormData },
  localStorage: { configurable: true, value: dom.window.localStorage },
  navigator: { configurable: true, value: dom.window.navigator },
  window: { configurable: true, value: dom.window },
});
export const { act, cleanup, fireEvent, render, screen, waitFor, within } =
  await import("@testing-library/react");
export const userEvent = (await import("@testing-library/user-event")).default;

export const firstScope = {
  scopeId,
  name: "Sample",
  aliases: [],
  paths: [{ path: "/sample" }],
  allowGeneration: false,
  allowEmbedding: true,
};
export const globalScope = {
  scopeId: otherScope,
  name: "global",
  aliases: [],
  paths: [],
  allowGeneration: false,
  allowEmbedding: false,
};
export const baseSummary = {
  workerState: "ready",
  storage: { state: "available" },
  capabilities: { fts: "ready", vector: "disabled" },
  work: { pending: false, running: false, blocked: false },
  providerHealth: [],
  ingestion: { pendingCount: 0, pendingBytes: 0 },
  reasons: [],
};
export const providerSelection = { generation: null, vector: null };
export const options = {
  "admin.scope.list": { items: [firstScope, globalScope] },
  "admin.knowledge.outdated": { items: [] },
  "admin.backup.list": { items: [] },
  "admin.config.get": { key: "revision", value: 2 },
  "admin.database.status": {
    storage: { state: "available" },
    pathDisplay: "~/core.db",
    sizeBytes: 2048,
  },
  "admin.provider.list": { items: [], selection: providerSelection },
  "admin.worker.logs": { items: [] },
  "system.diagnose": {
    storage: { state: "available" },
    pathDisplay: "~/core.db",
    sizeBytes: 2048,
    checks: [{ id: "database", state: "pass" }],
  },
  "system.status": baseSummary,
  "system.work": { items: [] },
  "memory.find": { hits: [], knownAt, diagnostics: [] },
};

/** The database the pages under test are read from. */
export const destination = "a".repeat(64);

export interface Call {
  operation: string;
  input: JsonRecord;
  schemaVersion: number;
  scopeId?: string;
  expectedConfigRevision?: number;
  transfer?: JsonRecord;
}
export type Wrap = { result: unknown; transfer: JsonRecord };

export function stub(
  respond: (call: Call) => unknown,
  onOther?: (
    path: string,
    method: string,
    body: JsonRecord,
  ) => Response | undefined | Promise<Response | undefined>,
) {
  const calls: Call[] = [];
  const api = new DashboardApi(async (input, init) => {
    if (typeof input !== "string")
      throw new Error("Expected a Dashboard endpoint");
    const path = input;
    if (path === "/api/session")
      return Response.json({
        schemaVersion: 1,
        csrfToken: "test-csrf",
        applicationVersion: "0.1.0",
        destination,
      });
    if (path === "/api/heartbeat") return new Response(null, { status: 204 });
    const body = JSON.parse(
      typeof init?.body === "string" ? init.body : "{}",
    ) as Call & JsonRecord;
    const other = await onOther?.(path, init?.method ?? "GET", body);
    if (other) return other;
    if (path === "/api/dashboard/remote")
      return Response.json({
        schemaVersion: 1,
        destination,
        mode: "standalone",
      });
    calls.push(body);
    // Like fetch, an aborted request rejects at once.
    const signal = init?.signal;
    signal?.throwIfAborted();
    const answer = await (signal
      ? Promise.race([
          respond(body),
          new Promise<never>((_, reject) =>
            signal.addEventListener("abort", () => reject(signal.reason), {
              once: true,
            }),
          ),
        ])
      : respond(body));
    if (answer instanceof Response) return answer;
    const value = answer ?? options[body.operation as keyof typeof options];
    let result: unknown = { ok: true, value };
    if (path === "/api/dashboard/admin") {
      const transferred =
        value && typeof value === "object" && "transfer" in value
          ? (value as Wrap)
          : undefined;
      result = {
        schemaVersion: 1,
        operation: body.operation,
        result: { ok: true, value: transferred?.result ?? value },
        ...(transferred && { transfer: transferred.transfer }),
      };
    }
    return Response.json({ schemaVersion: 1, result });
  });
  return { api, calls };
}

export function failure(
  code: string,
  status = 400,
  message = "dashboard request failed",
  workerReason?: string,
) {
  return Response.json(
    {
      schemaVersion: 1,
      error: {
        code: status,
        message,
        workerCode: code,
        ...(workerReason === undefined ? {} : { workerReason }),
      },
    },
    { status },
  );
}
