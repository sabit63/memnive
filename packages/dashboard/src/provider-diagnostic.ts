import { asRecord } from "./api.js";

const messages: Record<string, readonly [string, string]> = {
  CREDENTIAL_MISSING: [
    "The API key is not set.",
    "Set the referenced environment variable and run memnive provider test <provider-id>.",
  ],
  AUTHENTICATION_FAILED: [
    "The provider rejected authentication or access.",
    "Check the credential reference, key validity, and access permissions.",
  ],
  CONNECTION_FAILED: [
    "The provider request could not reach a usable endpoint.",
    "Check the endpoint, service availability, and network connection.",
  ],
  TIMEOUT: [
    "The provider diagnostic timed out.",
    "Check service availability and model readiness, then review --timeout-seconds.",
  ],
  MODEL_UNAVAILABLE: [
    "The model or provider configuration is not ready for execution.",
    "Check the model ID with memnive provider ls, then run memnive provider test <provider-id>.",
  ],
  INVALID_RESPONSE: [
    "The provider returned an invalid response.",
    "Check the supported API and response format; AI providers must return the required structured output.",
  ],
  DIMENSION_MISMATCH: [
    "The Vector dimensions do not match the verified model contract.",
    "Check the selected Vector model and its declared dimensions; verify the model contract before retrying.",
  ],
  HTTP_ERROR: [
    "The provider returned an unsuccessful HTTP response.",
    "Check the endpoint, model ID, service status and request compatibility. The response alone does not establish the cause.",
  ],
  UNKNOWN: [
    "The diagnostic failed for an undetermined reason.",
    "Check memnive provider ls and memnive status --diagnose, then retry the explicit provider test.",
  ],
};

export function providerDiagnostic(value: unknown): {
  message: string;
  remediation: string;
} {
  const diagnostic = asRecord(value);
  const code =
    typeof diagnostic?.code === "string" ? diagnostic.code : "UNKNOWN";
  const [message, remediation] = messages[code] ?? messages.UNKNOWN!;
  return { message, remediation };
}
