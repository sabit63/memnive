import { z } from "zod";

export const PAGE_LIMIT_DEFAULT = 50;
export const PAGE_LIMIT_MAX = 200;

export const PersonaIdSchema = z.string().regex(/^[a-z0-9][a-z0-9_-]{0,39}$/);

export const PublicIdSchema = z
  .string()
  .regex(
    /^[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/u,
  );

export const RevisionedMutationOutputSchema = z.strictObject({
  id: PublicIdSchema,
  status: z.enum(["created", "updated", "removed", "unchanged", "accepted"]),
  revision: z.number().int().nonnegative().optional(),
});

// Core issues random UUIDs. IPC request and connection IDs use PublicIdSchema.
export const CoreIdSchema = z
  .string()
  .regex(
    /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/u,
  );

// These UUIDs can use different versions, including restore-derived generations.
const uuid = z
  .string()
  .regex(/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/u);

export const PersonaGenerationSchema = uuid;
export const ConversationIdSchema = uuid;
export const EnvironmentIdSchema = uuid;

export const Rfc3339Schema = z
  .string()
  .regex(
    /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d{1,9})?(?:Z|[+-]\d{2}:\d{2})$/u,
  )
  .check((context) => {
    // JSON Schema cannot normalize offsets. Rust repeats this check at ingress.
    const millis = Date.parse(context.value);
    if (!(millis >= 0 && millis <= 253_402_300_799_999)) {
      context.issues.push({
        code: "custom",
        input: context.value,
        message: "UTC timestamp outside 1970–9999",
      });
    }
  });

// Extra fractional digits are exact milliseconds only when they are zero.
export const MillisecondBoundSchema = z.iso
  .datetime({ offset: true })
  .and(
    z
      .string()
      .regex(/T\d{2}:\d{2}:\d{2}(?:\.\d{1,3}0*)?(?:Z|[+-]\d{2}:\d{2})$/u),
  );

export const HexSha256Schema = z.string().regex(/^[0-9a-f]{64}$/u);

/** A string without unpaired UTF-16 surrogate code units. */
export const WellFormedUnicodeStringSchema = z
  .string()
  .regex(/^[^\uD800-\uDFFF]*$/u);

export const SpeakerSchema = WellFormedUnicodeStringSchema.min(1)
  .max(128)
  .describe(
    "Original speaker role or name. Use a person's name or label for third-party text; user, assistant, tool and external_content retain their existing roles.",
  );

export const CoreErrorCodeSchema = z.enum([
  "INVALID_ARGUMENT",
  "FAILED_PRECONDITION",
  "PAYLOAD_TOO_LARGE",
  "SCOPE_DENIED",
  "UNSUPPORTED",
  "NOT_FOUND",
  "CONFLICT",
  "DB_BUSY",
  "WORKER_UNAVAILABLE",
  "STORAGE_UNAVAILABLE",
  "SEARCH_CHANGED",
  "SCHEMA_INCOMPATIBLE",
  "INTEGRITY_ERROR",
  "PROVIDER_DENIED",
  "PROVIDER_UNAVAILABLE",
  "PROVIDER_RATE_LIMITED",
  "PROVIDER_INVALID_RESPONSE",
  "DEADLINE_EXCEEDED",
  "CANCELLED",
  "INTERNAL",
]);

export const CoreReasonCodeSchema = z.enum([
  "INVALID_CURSOR",
  "CURSOR_EXPIRED",
  "KNOWN_AT_MISMATCH",
  "AGENT_HOST_VERSION_UNSUPPORTED",
  "CAPABILITY_UNAVAILABLE",
  "CAPTURE_DELIVERY_FAILED",
  "CAPTURE_UNAVAILABLE",
  "CONFIRMATION_REQUIRED",
  "CREDENTIAL_MISSING",
  "DATABASE_NOT_INITIALIZED",
  "DATABASE_USAGE_UNAVAILABLE",
  "GENERATION_NOT_SELECTED",
  "SCOPE_ROLE_MISMATCH",
  "FORGET_MULTIPLE_SCOPES",
  "JSONL_HEADER_INVALID",
  "JSONL_FOOTER_MISMATCH",
  "JSONL_MEMORY_ROW_INVALID",
  "JSONL_SCOPE_MAPPING_MISSING",
  "JSONL_LINE_INVALID",
  "JSONL_MALFORMED",
  "JSONL_FILE_UNREADABLE",
  "MANAGED_CONTENT_MODIFIED",
  "PERSONA_ARCHIVAL_PENDING",
  "PERSONA_BUSY",
  "PROCESS_ENVIRONMENT_INVALID",
  "PROJECT_AMBIGUOUS",
  "PROVIDER_CHECK_FAILED",
  "PROVIDER_EXISTS",
  "PROVIDER_IN_USE",
  "PROVIDER_REMOVED",
  "PROVIDER_UNAVAILABLE",
  "REDACTION_KEY_UNAVAILABLE",
  "RESTORE_NOT_PENDING",
  "RESTORE_PENDING",
  "SCOPE_PERMISSION_REQUIRED",
  "SYSTEM_READ_ONLY",
  "WORKING_DIRECTORY_UNVERIFIED",
  "WORKER_STOPPED",
  "WORKER_STOPPING",
  "WORKER_TRANSITION_IN_PROGRESS",
]);

export const SafeDetailValueSchema = z.union([
  z.string(),
  z.number(),
  z.boolean(),
  z.null(),
  z.array(z.string()),
  z.array(z.number()),
]);

export const CoreErrorSchema = z.strictObject({
  code: CoreErrorCodeSchema,
  reason: CoreReasonCodeSchema.optional(),
  message: z.string().min(1),
  retryable: z.boolean(),
  details: z.record(z.string(), SafeDetailValueSchema).optional(),
});

export const CoreResultSchema = z.discriminatedUnion("ok", [
  z.strictObject({
    ok: z.literal(true),
    value: z.unknown(),
    requestId: PublicIdSchema,
  }),
  z.strictObject({
    ok: z.literal(false),
    error: CoreErrorSchema,
    requestId: PublicIdSchema,
  }),
]);

export const PageInputV1Schema = z.strictObject({
  limit: z
    .number()
    .int()
    .min(1)
    .max(PAGE_LIMIT_MAX)
    .meta({ default: PAGE_LIMIT_DEFAULT })
    .optional(),
  cursor: z
    .string()
    .regex(/^[A-Za-z0-9_-]+$/u)
    .optional(),
});

export function pageOutputSchema<T extends z.ZodType>(itemSchema: T) {
  return z.strictObject({
    items: z.array(itemSchema),
    nextCursor: z
      .string()
      .regex(/^[A-Za-z0-9_-]+$/u)
      .optional(),
  });
}

export const EmptyInputSchema = z.strictObject({});
export const AckOutputSchema = z.strictObject({
  status: z.enum(["completed", "unchanged", "accepted"]),
});

export const CategorySchema = z.enum(["episodic", "semantic", "procedural"]);
export const ClaimPositionSchema = z.enum([
  "asserted",
  "proposed",
  "planned",
  "approved",
  "performed",
  "withdrawn",
  "unconfirmed",
]);

export const CredentialReferenceSchema = z.strictObject({
  kind: z.literal("environment"),
  variableName: z.string().regex(/^[A-Za-z_][A-Za-z0-9_]*$/u),
});

export const ProviderFailureCodeSchema = z.enum([
  "CREDENTIAL_MISSING",
  "AUTHENTICATION_FAILED",
  "CONNECTION_FAILED",
  "TIMEOUT",
  "MODEL_UNAVAILABLE",
  "INVALID_RESPONSE",
  "DIMENSION_MISMATCH",
  "HTTP_ERROR",
  "UNKNOWN",
]);

/** Observations are process-local evidence, not a live connectivity guarantee. */
export const ProviderObservationSchema = z.strictObject({
  state: z.enum(["unknown", "ok", "error", "disabled"]),
  lastCallAt: Rfc3339Schema.optional(),
  lastSuccessAt: Rfc3339Schema.optional(),
  lastFailureAt: Rfc3339Schema.optional(),
  failureCode: ProviderFailureCodeSchema.optional(),
});

// The Unicode regexp counts code points, including supplementary characters.
const scopeName = z.string().regex(/^[\s\S]{1,64}$/u);
/** Wire shape shared with the Rust IPC handshake. */
const memoryAccessShape = z.strictObject({
  readScopes: z.array(scopeName).max(32),
  writeScopes: z.array(scopeName).max(32),
  writeScope: scopeName.optional(),
  captureScope: scopeName.optional(),
});

function validScopeGrants({
  readScopes,
  writeScopes,
  writeScope,
  captureScope,
}: z.infer<typeof memoryAccessShape>): boolean {
  const reads = new Set(readScopes);
  const writes = new Set(writeScopes);
  return (
    reads.size === readScopes.length &&
    writes.size === writeScopes.length &&
    readScopes.every((name) => name.trim() === name && !name.includes(",")) &&
    writeScopes.every((name) => reads.has(name)) &&
    (writeScope === undefined ? writes.size === 0 : writes.has(writeScope)) &&
    (captureScope === undefined ||
      (reads.has(captureScope) && !writes.has(captureScope)))
  );
}

// JSON Schema cannot compare sibling fields. Rust checks these grants again at handshake.
export const MemoryAccessSchema = memoryAccessShape.check((context) => {
  if (!validScopeGrants(context.value)) {
    context.issues.push({
      code: "custom",
      input: context.value,
      message: "Inconsistent Scope permissions",
    });
  }
});
