import type {
  DashboardRemoteStateV1,
  MemoryCodeValue,
} from "@memnive/contracts";
import { DashboardApiError } from "./api.js";

const messages: Readonly<Record<string, string>> = {
  KNOWLEDGE_EMPTY:
    "The readable Scopes have no knowledge of the selected kinds yet. Memnive builds it from saved Memories.",
  SEMANTIC_UNAVAILABLE:
    "Semantic retrieval is unavailable. Lexical results are shown.",
  pending: "Review pending",
  ready: "Ready",
  unresolved: "Correspondence needs review",
  complete: "Topic review complete",
  part: "Selected Memory part",
  input: "All parts of this saved input",
  target: "Selected content",
  sources: "Supporting originals",
  disabled: "Disabled",
  available: "Available",
  partial: "Partial",
  unavailable: "Unavailable",
};

const errors: Readonly<Record<string, string>> = {
  CURSOR_EXPIRED: "This snapshot expired. Refresh to read the current records.",
  DB_BUSY: "The read queue is full. Try again shortly.",
  CANCELLED: "The operation was cancelled. Try again.",
  CONFLICT: "This changed since it was loaded. Refresh and try again.",
  FAILED_PRECONDITION:
    "The Worker could not proceed. Check Worker diagnostics and try again.",
  INTERNAL: "The Worker encountered an error. Check Worker logs and try again.",
  INVALID_ARGUMENT: "Check the values and try again.",
  NOT_FOUND: "This item no longer exists. Refresh to see the current state.",
  PROVIDER_UNAVAILABLE:
    "The Provider is unavailable. Check Provider settings and try again.",
  SCOPE_DENIED:
    "This operation is not allowed. Check the selected Scope and its permissions.",
  STORAGE_UNAVAILABLE:
    "The database is unavailable. Check Worker diagnostics and try again.",
  WORKER_UNAVAILABLE: "The Worker is restarting or stopped. Try again shortly.",
  CONFIRMATION_REQUIRED:
    "The details changed before confirmation. Review them and confirm again.",
  DATABASE_USAGE_UNAVAILABLE:
    "The database is unavailable. Check Worker diagnostics and try again.",
  INVALID_CURSOR:
    "The list could not continue. Refresh to load it from the beginning.",
  PERSONA_ARCHIVAL_PENDING:
    "A persona archive is pending. Finish it with memnive persona recover or restart the Worker.",
  PERSONA_BUSY:
    "Persona learning or forgetting is in progress. Wait for it to finish and try again.",
  PROVIDER_EXISTS:
    "A Provider with this ID already exists. Use a different ID.",
  PROVIDER_IN_USE:
    "This Provider is selected. Select a different Provider or clear the selection first.",
  PROVIDER_REMOVED:
    "This ID belonged to a removed Provider and cannot be reused. Use a different ID.",
  REDACTION_KEY_UNAVAILABLE:
    "The memory protection key is unavailable. Check Worker diagnostics before retrying the import.",
  RESTORE_NOT_PENDING: "There is no pending restore.",
  RESTORE_PENDING: "A database restore is pending. Finish or abandon it first.",
  WORKER_TRANSITION_IN_PROGRESS:
    "The Worker is switching databases. Try again shortly.",
};

type RemoteFailure = NonNullable<
  NonNullable<DashboardRemoteStateV1["job"]>["failure"]
>;
const remoteFailures: Readonly<Record<RemoteFailure, string>> = {
  PLAN_CHANGED: errors.CONFIRMATION_REQUIRED!,
  BUSY: "Another Memnive command is using the connection settings. Try again shortly.",
  PENDING:
    "This device has not finished saving its captures. Try again shortly.",
  PERSONAS_PRESENT:
    "This device has personas. Its database cannot be replaced.",
  LOCAL_PENDING:
    "This device still has captures for its own database. Go offline without a download first.",
  FORGET_PENDING:
    "Something was forgotten on this device during the upload and may already be on the server. Forget it again after going online.",
  CODE_REJECTED: "The server did not accept this code. Make a new one.",
  DESTINATION_UNUSABLE:
    "A server Scope in this plan cannot take the conversation log that goes with it.",
  NO_SPACE: "This device does not have enough free space.",
  UPSTREAM_NO_SPACE: "The server does not have enough free space.",
  UPSTREAM_UNREACHABLE: "The server could not be reached.",
  UPSTREAM_REJECTED:
    "The server no longer accepts this device. Leave the server and register again.",
  UPSTREAM_INCOMPATIBLE: "The server runs an incompatible version of Memnive.",
  PORT_UNAVAILABLE: "This port cannot be used. Choose another port.",
  WORKER_NOT_STARTED:
    "The connection changed, but the Worker did not start. Check Worker logs.",
  FAILED: "The change did not finish. Check Worker logs and try again.",
};

export function remoteFailureMessage(failure: RemoteFailure): string {
  return remoteFailures[failure];
}

export function readMessage(value: MemoryCodeValue | string): string {
  const code = typeof value === "string" ? value : value.code;
  const message = messages[code] ?? errors[code] ?? code;
  if (typeof value === "string" || !Object.keys(value.values).length)
    return message;
  return `${message} (${Object.entries(value.values)
    .map(
      ([key, item]) =>
        `${key}: ${Array.isArray(item) ? item.join(", ") : String(item)}`,
    )
    .join(" · ")})`;
}

export function dashboardErrorMessage(error: unknown): string {
  if (!(error instanceof DashboardApiError))
    return error instanceof Error ? error.message : String(error);
  const code =
    error.code ?? (error.kind === "conflict" ? "CONFLICT" : undefined);
  if (code === "STORAGE_UNAVAILABLE" && error.reason === "RESTORE_PENDING")
    return "The bundle restore may already have completed. Restart the Worker and check whether the restore completed. Do not repeat the restore unless it was rolled back.";
  for (const key of [error.reason, code]) {
    if (key && Object.hasOwn(errors, key)) return errors[key]!;
  }
  const message = error.message.trim();
  if (
    message &&
    message !== code &&
    message.toLowerCase() !== "dashboard request failed"
  ) {
    return message;
  }
  return code ? `The request failed (${code}).` : "The request failed.";
}

const stateDescriptions: Readonly<Record<string, string>> = {
  AUTHENTICATION_FAILED: "The Provider rejected authentication",
  CAPABILITY_UNAVAILABLE: "A required database capability is unavailable",
  CAPTURE_DELIVERY_FAILED:
    "Captured conversations could not be saved and are being retried",
  CAPTURE_UNAVAILABLE: "Automatic capture could not start",
  CORRUPT: "The database is corrupt",
  CREDENTIAL_MISSING: "The Provider credential is missing",
  DATABASE_USAGE_UNAVAILABLE: "Database usage is unavailable",
  EMBEDDING_REQUIRED: "Entity work needs a Vector Provider for the Scope",
  INPUT_TOO_LARGE: "The input exceeds the configured limit",
  INPUT_REJECTED: "The Provider rejected this input",
  INTERNAL: "The Worker could not open the database",
  IN_USE: "The database is in use",
  INVALID_RESPONSE: "The Provider response could not be saved",
  NEWER_DATABASE: "The database was made by a newer version of Memnive",
  NOT_CORE_DATABASE: "The file is not a Memnive database",
  PROVIDER_UNAVAILABLE: "The Provider is unavailable",
  RESTORE_PENDING: "A database restore is pending",
  SCHEMA_MISMATCH: "The database schema is incompatible",
  SCOPE_PERMISSION_REQUIRED: "This work needs permission for the Scope",
  STALE_WAL: "The database write-ahead log is stale",
  UNSPLITTABLE: "The text cannot be split for the Vector Provider",
  VECTOR_REJECTED: "The database rejected the Vector",
  VECTOR_INPUT_REJECTED: "The Vector Provider rejected this input",
  VECTORS_PENDING: "Entity work waits for the Scope's Vectors to be processed",
};

export function stateReasonMessage(code: string): string {
  const description = Object.hasOwn(stateDescriptions, code)
    ? stateDescriptions[code]
    : undefined;
  return description ? `${description} (${code})` : code;
}
