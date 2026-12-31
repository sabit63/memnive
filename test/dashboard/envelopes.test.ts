import assert from "node:assert/strict";
import test from "node:test";

import { DashboardAdminRequestV1Schema } from "../../contracts/src/dashboard.js";

import {
  DashboardApi,
  DashboardApiError,
} from "../../packages/dashboard/src/api.js";

const stage = {
  schemaVersion: 1,
  stageId: "01234567-89ab-4def-8abc-0123456789ab",
  sizeBytes: 0,
  sha256: "0".repeat(64),
};

function client(body: unknown): DashboardApi {
  return new DashboardApi(async (path, init) => {
    if (path === "/api/session")
      return Response.json({
        schemaVersion: 1,
        destination: "a".repeat(64),
        csrfToken: "csrf",
        applicationVersion: "0.1.0",
      });
    if (path === "/api/heartbeat") return new Response(null, { status: 204 });
    if (
      typeof init?.body === "string" &&
      init.body.includes("admin.config.get")
    )
      return Response.json({
        schemaVersion: 1,
        result: {
          schemaVersion: 1,
          operation: "admin.config.get",
          result: { ok: true, value: { key: "revision", value: 0 } },
        },
      });
    return Response.json(body);
  });
}

void test("admin has one canonical request schema", () => {
  const body = { schemaVersion: 1, operation: "admin.scope.list", input: null };
  assert.equal(DashboardAdminRequestV1Schema.safeParse(body).success, true);
  for (const extra of [{ expectedConfigRevision: -1 }, { extra: true }]) {
    assert.equal(
      DashboardAdminRequestV1Schema.safeParse({ ...body, ...extra }).success,
      false,
    );
  }
});

void test("transfer responses reject malformed descriptors instead of dropping them", async () => {
  for (const transfer of [
    { ...stage, kind: "download", stageId: "stage" },
    { ...stage, kind: "download", sha256: "wrong" },
    { ...stage, kind: "import" },
  ]) {
    const api = client({
      schemaVersion: 1,
      result: {
        schemaVersion: 1,
        operation: "admin.data.export",
        result: { ok: true, value: {} },
        transfer,
      },
    });
    await assert.rejects(
      () =>
        api.invokeTransferAction(
          "admin.data.export",
          {},
          "01900000-0000-7000-8000-000000000001",
          { kind: "export" },
        ),
      (error) =>
        error instanceof DashboardApiError && error.kind === "transfer",
    );
  }
});

void test("successful HTTP responses require the shared envelope", async () => {
  for (const body of [{ result: {} }, { schemaVersion: 2, result: {} }]) {
    await assert.rejects(() => client(body).invoke("system.status", {}));
  }
  assert.equal(
    await client({
      schemaVersion: 1,
      result: { ok: true, value: null },
    }).invoke("system.status", {}),
    null,
  );
});
