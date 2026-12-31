import { z } from "zod";

import {
  CoreIdSchema,
  HexSha256Schema,
  MemoryAccessSchema,
  CoreErrorCodeSchema,
  CoreReasonCodeSchema,
  PersonaIdSchema,
  PublicIdSchema,
  ProviderObservationSchema,
  Rfc3339Schema,
  SafeDetailValueSchema,
} from "./common.js";
import {
  CountSchema,
  StageSchema,
  VectorSubjectSchema,
} from "./core-records.js";
import { MemoryCodeValueSchema } from "./memory-types.js";

export const PersonaSelectionSchema = z.discriminatedUnion("mode", [
  z.strictObject({ mode: z.literal("inherit") }),
  z.strictObject({ mode: z.literal("disabled") }),
  z.strictObject({
    mode: z.literal("explicit"),
    personaId: PersonaIdSchema,
  }),
]);

export const SystemHelloInputSchema = z.discriminatedUnion("connectionKind", [
  z.strictObject({
    protocolVersion: z.literal(1),
    connectionKind: z.literal("scoped"),
    client: z.strictObject({
      kind: z.enum(["mcp", "cli", "hook", "dashboard"]),
      adapterId: z.string().min(1).optional(),
    }),
    scopeId: CoreIdSchema.optional(),
    projectPath: z.string().min(1).optional(),
    externalSessionId: z.string().min(1).optional(),
    memoryAccess: MemoryAccessSchema.optional(),
    personaSelection: PersonaSelectionSchema.optional(),
  }),
  z.strictObject({
    protocolVersion: z.literal(1),
    connectionKind: z.literal("system-read"),
    client: z.strictObject({ kind: z.enum(["cli", "dashboard"]) }),
  }),
  z.strictObject({
    protocolVersion: z.literal(1),
    connectionKind: z.literal("global-admin"),
    client: z.strictObject({ kind: z.enum(["cli", "dashboard"]) }),
  }),
]);

export const CapabilityStateSchema = z.strictObject({
  fts: z.enum(["ready", "degraded", "unavailable"]),
  vector: z.enum([
    "disabled",
    "initializing",
    "ready",
    "degraded",
    "unavailable",
  ]),
});

const SystemHelloOutputBaseSchema = z.strictObject({
  protocolVersion: z.literal(1),
  connectionId: PublicIdSchema,
  generation: z.string().regex(/^[0-9a-f]{32}$/u),
  capabilities: CapabilityStateSchema,
});

export const SystemHelloOutputSchema = z.discriminatedUnion("connectionKind", [
  SystemHelloOutputBaseSchema.extend({
    connectionKind: z.literal("scoped"),
    scopeId: CoreIdSchema.optional(),
  }),
  SystemHelloOutputBaseSchema.extend({
    connectionKind: z.literal("system-read"),
  }),
  SystemHelloOutputBaseSchema.extend({
    connectionKind: z.literal("global-admin"),
  }),
]);

export const IpcErrorResponseSchema = z.strictObject({
  jsonrpc: z.literal("2.0"),
  id: z.union([z.string(), z.number().int(), z.null()]),
  error: z.strictObject({
    code: z.number().int(),
    message: z.string().min(1),
    data: z
      .strictObject({
        requestId: PublicIdSchema.optional(),
        code: CoreErrorCodeSchema,
        reason: CoreReasonCodeSchema.optional(),
        retryable: z.boolean(),
        values: z.record(z.string(), SafeDetailValueSchema).optional(),
      })
      .optional(),
  }),
});

export const DatabaseStateSchema = z.discriminatedUnion("state", [
  z.strictObject({ state: z.literal("available") }),
  z.strictObject({
    state: z.literal("unavailable"),
    reason: z.enum([
      "IN_USE",
      "SCHEMA_MISMATCH",
      "NEWER_DATABASE",
      "NOT_CORE_DATABASE",
      "STALE_WAL",
      "CORRUPT",
      "RESTORE_PENDING",
      "CAPABILITY_UNAVAILABLE",
      "INTERNAL",
    ]),
  }),
]);

export const CappedCountSchema = z.discriminatedUnion("more", [
  z.strictObject({ more: z.literal(false), count: CountSchema.max(100) }),
  z.strictObject({ more: z.literal(true), count: z.literal(100) }),
]);

const workState = {
  scopeId: CoreIdSchema,
  stateSince: Rfc3339Schema,
  pending: CappedCountSchema,
  running: z.boolean(),
  blocked: MemoryCodeValueSchema.optional(),
  nextAttemptAt: Rfc3339Schema.optional(),
};
const workItem = z.discriminatedUnion("kind", [
  z.strictObject({ kind: z.literal("llm"), stage: StageSchema, ...workState }),
  z.strictObject({
    kind: z.literal("vector"),
    subject: VectorSubjectSchema,
    targetId: HexSha256Schema.optional(),
    ...workState,
  }),
]);
export const SystemWorkInputSchema = z.strictObject({
  scopeId: CoreIdSchema.optional(),
});
export const SystemWorkOutputSchema = z.strictObject({
  items: z.array(workItem),
});

const IngestionSchema = z.strictObject({
  pendingCount: CountSchema,
  pendingBytes: CountSchema,
  pendingForgetCount: CountSchema.optional(),
  discarded: z.record(z.string(), CountSchema).optional(),
});
const LocalWorkerSchema = z.strictObject({
  workerState: z.enum(["ready", "stopped"]),
  ingestion: IngestionSchema,
});
const UpstreamSchema = z.strictObject({
  state: z.enum([
    "unchecked",
    "unreachable",
    "rejected",
    "incompatible",
    "connected",
  ]),
  clientVersion: z.string().min(1),
  serverVersion: z.string().min(1).optional(),
});
export const SystemStatusInputSchema = SystemWorkInputSchema;
export const SystemStatusOutputSchema = z.strictObject({
  upstream: UpstreamSchema.optional(),
  local: LocalWorkerSchema.optional(),
  workerState: z.enum(["stopped", "starting", "ready", "stopping"]),
  storage: DatabaseStateSchema,
  capabilities: CapabilityStateSchema,
  providerHealth: z.array(
    z.strictObject({
      providerId: z.string().min(1),
      capability: z.enum(["vector", "generation"]),
      observation: ProviderObservationSchema,
    }),
  ),
  work: z.strictObject({
    pending: z.boolean(),
    running: z.boolean(),
    blocked: z.boolean(),
  }),
  ingestion: IngestionSchema,
  pendingScopeDeletions: CountSchema.optional(),
  reasons: z.array(CoreReasonCodeSchema),
});
export const SystemDiagnoseInputSchema = z.strictObject({
  full: z.boolean().meta({ default: false }).optional(),
  network: z.boolean().meta({ default: false }).optional(),
});
export const DatabaseFileFields = {
  pathDisplay: z.string().min(1),
  sizeBytes: CountSchema.optional(),
};
export const SystemDiagnoseOutputSchema = z.strictObject({
  upstream: UpstreamSchema.optional(),
  local: LocalWorkerSchema.optional(),
  ...DatabaseFileFields,
  storage: DatabaseStateSchema,
  checks: z.array(
    z.strictObject({
      id: z.enum(["database", "capture", "generation", "vector"]),
      state: z.enum(["pass", "info", "warning", "error", "skipped"]),
      reason: CoreReasonCodeSchema.optional(),
      remediationCommand: z.string().min(1).optional(),
    }),
  ),
});
