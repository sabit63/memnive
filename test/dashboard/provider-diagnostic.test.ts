import assert from "node:assert/strict";
import { test } from "node:test";
import { providerDiagnostic } from "../../packages/dashboard/src/provider-diagnostic.js";

void test("provider diagnostics give guidance for generation and HTTP embedding", () => {
  assert.deepEqual(
    providerDiagnostic({
      code: "CREDENTIAL_MISSING",
      providerKind: "generation",
    }),
    {
      message: "The API key is not set.",
      remediation:
        "Set the referenced environment variable and run memnive provider test <provider-id>.",
    },
  );
  assert.deepEqual(
    providerDiagnostic({
      code: "TIMEOUT",
      providerKind: "http_embedding",
    }),
    {
      message: "The provider diagnostic timed out.",
      remediation:
        "Check service availability and model readiness, then review --timeout-seconds.",
    },
  );
  const fallback = providerDiagnostic({ code: "UNKNOWN" });
  assert.deepEqual(providerDiagnostic(undefined), fallback);
  assert.deepEqual(providerDiagnostic({ code: "UNRECOGNIZED" }), fallback);
});
