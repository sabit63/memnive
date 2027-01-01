import { asRecord } from "./api.js";

const messages: Record<string, string> = {
  CREDENTIAL_MISSING: "The API key is not set.",
  AUTHENTICATION_FAILED: "The provider rejected authentication or access.",
  CONNECTION_FAILED: "The provider request could not reach a usable endpoint.",
  TIMEOUT: "The provider diagnostic timed out.",
  MODEL_UNAVAILABLE:
    "The model or provider configuration is not ready for execution.",
  INVALID_RESPONSE: "The provider returned an invalid response.",
  DIMENSION_MISMATCH:
    "The Vector dimensions do not match the verified model contract.",
  HTTP_ERROR: "The provider returned an unsuccessful HTTP response.",
  UNKNOWN: "The diagnostic failed for an undetermined reason.",
};

export function providerDiagnostic(value: unknown): string {
  const diagnostic = asRecord(value);
  const code =
    typeof diagnostic?.code === "string" ? diagnostic.code : "UNKNOWN";
  return messages[code] ?? messages.UNKNOWN!;
}
