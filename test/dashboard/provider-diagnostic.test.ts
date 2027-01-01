import assert from "node:assert/strict";
import { test } from "node:test";
import { providerDiagnostic } from "../../packages/dashboard/src/provider-diagnostic.js";

void test("provider diagnostics give messages for generation and HTTP embedding", () => {
  assert.equal(
    providerDiagnostic({
      code: "CREDENTIAL_MISSING",
      providerKind: "generation",
    }),
    "The API key is not set.",
  );
  assert.equal(
    providerDiagnostic({
      code: "TIMEOUT",
      providerKind: "http_embedding",
    }),
    "The provider diagnostic timed out.",
  );
  const fallback = providerDiagnostic({ code: "UNKNOWN" });
  assert.equal(providerDiagnostic(undefined), fallback);
  assert.equal(providerDiagnostic({ code: "UNRECOGNIZED" }), fallback);
});
