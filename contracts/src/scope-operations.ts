import { z } from "zod";
import {
  AckOutputSchema,
  ConversationIdSchema,
  CoreIdSchema,
  HexSha256Schema,
  MillisecondBoundSchema,
  PAGE_LIMIT_DEFAULT,
  PageInputV1Schema,
  Rfc3339Schema,
  pageOutputSchema,
} from "./common.js";
import { CappedCountSchema, SystemWorkInputSchema } from "./core-operations.js";
import {
  CountSchema,
  EnvironmentSchema,
  MemoryTextSchema,
  ScopeNameSchema,
  StageSchema,
} from "./core-records.js";
import { MemoryDateSchema } from "./memory-types.js";

export const ScopeIdInputSchema = z.strictObject({ scopeId: CoreIdSchema });
const rebuildSessions = z.union([
  z.strictObject({ all: z.literal(true) }),
  z.strictObject({ ids: z.array(ConversationIdSchema).min(1).max(100) }),
]);
const confirmation = z.strictObject({
  issuedAt: MemoryDateSchema,
  hmac: HexSha256Schema,
});
const embeddingNotices = z
  .array(
    z.strictObject({
      code: z.literal("EMBEDDING_REQUIRED"),
      values: z.strictObject({}),
    }),
  )
  .max(1);
const aliases = z.array(
  z.strictObject({
    kind: z.enum(["gitRemote", "displayName", "importLabel"]),
    value: MemoryTextSchema.max(4096),
  }),
);
const paths = z.array(MemoryTextSchema.max(4096));
const scopeFields = {
  scopeId: CoreIdSchema,
  name: ScopeNameSchema,
  aliases,
  paths: z.array(
    z.strictObject({
      path: MemoryTextSchema.max(4096),
      environment: EnvironmentSchema.optional(),
    }),
  ),
  allowEmbedding: z.boolean(),
};
const scopeMetadata = z.union([
  z.strictObject({
    ...scopeFields,
    allowGeneration: z.boolean(),
    logScopeId: CoreIdSchema.optional(),
  }),
  z.strictObject({
    ...scopeFields,
    allowGeneration: z.boolean(),
    allowCapture: z.boolean(),
    logOf: CoreIdSchema,
  }),
]);
const createFields = {
  aliases: aliases.optional(),
  paths: paths.optional(),
  allowGeneration: z.boolean().optional(),
  allowEmbedding: z.boolean().optional(),
};

export const UsageRowSchema = z.strictObject({
  stage: StageSchema,
  modelId: z.string().min(1),
  completed: z.boolean(),
  calls: CountSchema,
  durationMs: CountSchema,
  inputTokens: CountSchema,
  outputTokens: CountSchema,
  cachedInputTokens: CountSchema,
  reasoningOutputTokens: CountSchema,
});

const exactBound = Rfc3339Schema.and(MillisecondBoundSchema);
export const UsagePeriodSchema = z.strictObject({
  from: exactBound.optional(),
  to: exactBound.optional(),
});

export const UsageBoundsSchema = z
  .array(exactBound)
  .min(2)
  .max(367)
  .describe("Strictly increasing interval edges in whole milliseconds.");

export const scopeOperations = {
  "admin.scope.create": {
    input: z.union([
      z.strictObject({ ...createFields, name: ScopeNameSchema }),
      z.strictObject({
        ...createFields,
        logOf: CoreIdSchema,
        allowCapture: z.boolean().optional(),
      }),
    ]),
    output: ScopeIdInputSchema,
  },
  "admin.scope.list": {
    input: PageInputV1Schema,
    output: pageOutputSchema(scopeMetadata),
  },
  "admin.scope.show": {
    input: ScopeIdInputSchema,
    output: scopeMetadata,
  },
  "admin.scope.update": {
    input: ScopeIdInputSchema.extend({
      expectedAliases: aliases.optional(),
      expectedPaths: paths.optional(),
      name: ScopeNameSchema.optional(),
      aliases: aliases.optional(),
      paths: paths.optional(),
      allowCapture: z.boolean().optional(),
      allowGeneration: z.boolean().optional(),
      allowEmbedding: z.boolean().optional(),
    }),
    output: scopeMetadata,
  },
  "admin.scope.delete.preview": {
    input: ScopeIdInputSchema,
    output: ScopeIdInputSchema.extend({
      name: ScopeNameSchema,
      configRevision: CountSchema,
      logScope: ScopeIdInputSchema.extend({ name: ScopeNameSchema }).optional(),
      references: z.strictObject({
        directoryPaths: z.array(z.string().min(1)),
        pendingSessionIds: z.array(z.string().min(1)),
      }),
    }),
  },
  "admin.scope.delete": {
    input: ScopeIdInputSchema.extend({
      confirmedName: ScopeNameSchema,
      expectedConfigRevision: CountSchema,
      expectedLogScopeId: CoreIdSchema.nullable(),
    }),
    output: AckOutputSchema,
  },
  "admin.knowledge.delete": {
    input: ScopeIdInputSchema.extend({
      confirmedName: ScopeNameSchema.optional(),
    }),
    output: ScopeIdInputSchema.extend({
      topics: CountSchema.describe("Published Topics deleted."),
    }),
  },
  "admin.knowledge.outdated": {
    input: SystemWorkInputSchema,
    output: z.strictObject({
      items: z.array(
        ScopeIdInputSchema.extend({
          conversations: CappedCountSchema.describe(
            "Conversations extracted with an older prompt or model.",
          ),
          entities: CountSchema.describe(
            "Entities that comparing again would judge.",
          ),
        }),
      ),
    }),
  },
  "admin.knowledge.rebuild": {
    input: z.discriminatedUnion("mode", [
      ScopeIdInputSchema.extend({
        mode: z.literal("preview"),
        sessions: rebuildSessions,
      }),
      ScopeIdInputSchema.extend({
        mode: z.literal("execute"),
        sessions: rebuildSessions,
        confirmation,
      }),
    ]),
    output: z.discriminatedUnion("mode", [
      ScopeIdInputSchema.extend({
        mode: z.literal("preview"),
        sessions: CountSchema,
        confirmation,
        notices: embeddingNotices,
      }),
      ScopeIdInputSchema.extend({
        mode: z.literal("execute"),
        sessions: CountSchema,
        topics: CountSchema,
      }),
    ]),
  },
  "admin.knowledge.rejudge": {
    input: z.discriminatedUnion("mode", [
      ScopeIdInputSchema.extend({ mode: z.literal("preview") }),
      ScopeIdInputSchema.extend({ mode: z.literal("execute"), confirmation }),
    ]),
    output: z.discriminatedUnion("mode", [
      ScopeIdInputSchema.extend({
        mode: z.literal("preview"),
        entities: CountSchema.describe("Entities that would be judged again."),
        confirmation,
        notices: embeddingNotices,
      }),
      ScopeIdInputSchema.extend({ mode: z.literal("execute") }),
    ]),
  },
  "admin.knowledge.sessions": {
    input: ScopeIdInputSchema.extend({
      limit: z
        .number()
        .int()
        .min(1)
        .max(100)
        .meta({ default: PAGE_LIMIT_DEFAULT })
        .optional(),
      cursor: PageInputV1Schema.shape.cursor,
    }),
    output: pageOutputSchema(
      z.strictObject({
        id: ConversationIdSchema,
        environment: EnvironmentSchema.optional(),
        firstAt: Rfc3339Schema,
        lastAt: Rfc3339Schema,
        memories: CountSchema.min(1),
        extraction: z.discriminatedUnion("state", [
          z.strictObject({ state: z.literal("done") }),
          z.strictObject({ state: z.literal("pending") }),
          z.strictObject({
            state: z.literal("failed"),
            stage: z.enum(["plan", "contents"]),
          }),
        ]),
        outdated: z.boolean(),
      }),
    ).extend({
      rebuildBlocked: z
        .strictObject({
          code: z.enum([
            "GENERATION_NOT_SELECTED",
            "SCOPE_PERMISSION_REQUIRED",
            "CREDENTIAL_MISSING",
          ]),
          values: z.strictObject({}),
        })
        .optional(),
    }),
  },
  "admin.usage.show": {
    input: ScopeIdInputSchema.extend({ period: UsagePeriodSchema.optional() }),
    output: z.strictObject({
      items: z.array(UsageRowSchema),
    }),
  },
  "admin.usage.intervals": {
    input: z.strictObject({
      scopeId: CoreIdSchema.optional().describe(
        "Omit to include every Scope this connection can read, in Scope list order.",
      ),
      bounds: UsageBoundsSchema,
    }),
    output: z.strictObject({
      items: z.array(
        UsageRowSchema.extend({
          scopeId: CoreIdSchema,
          interval: CountSchema.describe(
            "Index i for calls starting at or after bounds[i] and before bounds[i + 1].",
          ),
          batch: z.boolean(),
        }),
      ),
    }),
  },
  "admin.work.retry": {
    input: z.discriminatedUnion("kind", [
      ScopeIdInputSchema.extend({ kind: z.literal("llm"), stage: StageSchema }),
      z.strictObject({
        kind: z.literal("vector"),
        targetId: HexSha256Schema.optional().describe(
          "Defaults to the selected Vector provider’s target.",
        ),
        confirmAllScopes: z
          .literal(true)
          .describe("Clears failures for this target across all Scopes."),
      }),
    ]),
    output: z.strictObject({ cleared: CountSchema }),
  },
} as const;
