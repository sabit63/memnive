import {
  BeliefSummarySchema,
  DirectionSchema,
  DirectionResultSchema,
  DirectionUpdateSchema,
  personaReads,
  PersonaBindingSchema,
} from "./persona-reads.js";
import { historyOperationSchemas } from "./history-import.js";
import { z } from "zod";

import {
  EmptyInputSchema,
  HexSha256Schema,
  PageInputV1Schema,
  PersonaIdSchema,
  PersonaGenerationSchema,
  PublicIdSchema,
  Rfc3339Schema,
  RevisionedMutationOutputSchema,
  CoreIdSchema,
  ConversationIdSchema,
  EnvironmentIdSchema,
  pageOutputSchema,
} from "./common.js";
import {
  DatabaseFileFields,
  DatabaseStateSchema,
  PersonaSelectionSchema,
} from "./core-operations.js";
import {
  CountSchema,
  EnvironmentSchema,
  MemoryAttributesSchema,
  ScopeNameSchema,
  MemoryRecordSchema,
  StageSchema,
  VectorSubjectSchema,
} from "./core-records.js";
import {
  IntegrationChangePlanV1Schema,
  IntegrationComponentSchema,
} from "./domain-contracts.js";
import { providerOperations } from "./provider-operations.js";
import {
  scopeOperations,
  ScopeIdInputSchema,
  UsageRowSchema,
  UsageBoundsSchema,
  UsagePeriodSchema,
} from "./scope-operations.js";
import { MemniveConfigV1Schema } from "./documents.js";
import { MemoryCodeValueSchema, MemoryDateSchema } from "./memory-types.js";

export interface OperationSchemaPair {
  readonly input: z.ZodType;
  readonly output: z.ZodType;
}

const BeliefTargetSchema = PersonaBindingSchema.extend({
  beliefId: BeliefSummarySchema.shape.beliefId,
});

const ConfigListOutputSchema = z.strictObject({
  values: z.array(
    z.strictObject({
      key: z.string().min(1),
      value: z.union([z.string(), z.number(), z.boolean(), z.null()]),
    }),
  ),
});
const ConfigGetInputSchema = z.strictObject({
  key: z.enum([
    "schemaVersion",
    "revision",
    "waitHours",
    "personaFullContextInterval",
    "generationConcurrency",
    "queryVectorCache",
  ]),
});
const ConfigGetOutputSchema = z.strictObject({
  key: ConfigGetInputSchema.shape.key,
  value: z.union([z.string(), z.number(), z.boolean(), z.null()]),
});
const InitInputSchema = z.strictObject({
  configPatch: MemniveConfigV1Schema.omit({
    personaLearning: true,
    personaEmbedding: true,
    personaWorkBoundary: true,
    personaId: true,
  })
    .partial()
    .optional(),
  integrationIds: z.array(PublicIdSchema).optional(),
  dryRun: z.boolean().meta({ default: false }).optional(),
});
const ChangePlanOutputSchema = z.strictObject({
  status: z.enum(["planned", "applied", "unchanged"]),
  configRevision: z.number().int().nonnegative(),
  changes: z.array(
    z.strictObject({
      kind: z.string().min(1),
      targetId: PublicIdSchema.optional(),
      action: z.enum(["create", "update", "remove", "retain"]),
    }),
  ),
});

const DatabaseStatusOutputSchema = z.strictObject({
  storage: DatabaseStateSchema,
  ...DatabaseFileFields,
  pendingScopeDeletions: CountSchema.optional(),
});

const IntegrationSummarySchema = z.strictObject({
  integrationId: PublicIdSchema,
  adapterId: z.string().min(1),
  host: z.enum(["codex", "claude_code", "gemini", "agy"]),
  target: z.literal("user"),
  state: z.enum(["ready", "degraded", "modified", "orphaned"]),
  components: z.array(IntegrationComponentSchema),
  createdAt: Rfc3339Schema,
});
const IntegrationAddInputSchema = z.strictObject({
  personaSelection: PersonaSelectionSchema.optional(),
  adapterId: z.string().min(1),
  components: z.array(IntegrationComponentSchema),
  dryRun: z.boolean().meta({ default: false }).optional(),
});
const IntegrationUpdateInputSchema = z.discriminatedUnion("action", [
  z.strictObject({
    integrationId: PublicIdSchema,
    // install adds and refreshes instructions too; MCP changes need the whole integration.
    component: IntegrationComponentSchema.exclude(["mcp"]),
    action: z.enum(["add", "remove"]),
    dryRun: z.boolean().meta({ default: false }).optional(),
  }),
  z.strictObject({
    integrationId: PublicIdSchema,
    action: z.literal("refresh"),
    personaSelection: PersonaSelectionSchema.optional(),
    dryRun: z.boolean().meta({ default: false }).optional(),
  }),
]);
const IntegrationResultSchema = z.strictObject({
  integrationId: PublicIdSchema,
  status: z.enum(["planned", "installed", "tested", "removed"]),
  changePlan: IntegrationChangePlanV1Schema.optional(),
});

const WorkerStatusOutputSchema = z.strictObject({
  state: z.enum(["stopped", "starting", "ready", "stopping"]),
  processId: z.number().int().positive().optional(),
  startedAt: Rfc3339Schema.optional(),
  activeRequestCount: z.number().int().nonnegative(),
});
const WorkerStopInputSchema = z.strictObject({
  force: z.boolean().meta({ default: false }).optional(),
  timeoutMilliseconds: z
    .number()
    .int()
    .min(1_000)
    .max(600_000)
    .meta({ default: 30_000 })
    .optional(),
});
const WorkerLogFilters = {
  since: Rfc3339Schema.optional(),
  level: z.enum(["info", "warning", "error"]).optional(),
};
const WorkerLogInputSchema = z.union([
  PageInputV1Schema.extend(WorkerLogFilters),
  PageInputV1Schema.extend({
    ...WorkerLogFilters,
    work: z.literal("llm"),
    stage: StageSchema.optional(),
  }),
  PageInputV1Schema.extend({
    ...WorkerLogFilters,
    work: z.literal("vector"),
    subject: VectorSubjectSchema.optional(),
  }),
]);
const WorkerLogOutputSchema = pageOutputSchema(
  z.strictObject({
    createdAt: Rfc3339Schema,
    level: z.enum(["info", "warning", "error"]),
    code: z.string().min(1),
    message: z.string().min(1),
    work: z
      .discriminatedUnion("kind", [
        z.strictObject({
          kind: z.literal("llm"),
          scopeId: CoreIdSchema,
          stage: StageSchema,
        }),
        z.strictObject({
          kind: z.literal("vector"),
          scopeId: CoreIdSchema,
          subject: VectorSubjectSchema,
        }),
      ])
      .optional(),
  }),
);

const BackupFormatSchema = z.enum(["database", "local-bundle"]);
const BackupSummarySchema = z.strictObject({
  format: BackupFormatSchema,
  includesScopePermissions: z.boolean(),
  // Even a database-only backup can contain private Scope originals.
  mayContainOriginals: z.boolean(),
  personaCount: z.number().int().nonnegative(),
  backupId: PublicIdSchema,
  kind: z.enum(["manual", "pre-restore"]),
  applicationVersion: z.string().min(1),
  bytes: z.number().int().nonnegative(),
  createdAt: Rfc3339Schema,
});
const BackupCreateInputSchema = z.strictObject({
  format: BackupFormatSchema.optional(),
  kind: z.literal("manual"),
});
const BackupIdInputSchema = z.strictObject({ backupId: PublicIdSchema });
const RestorePreviewSchema = BackupIdInputSchema.extend({
  dryRun: z.literal(true),
});
const RestoreConfirmationSchema = BackupIdInputSchema.extend({
  confirmedBackupId: PublicIdSchema,
  dryRun: z.literal(false).optional(),
});
const BackupRestoreInputSchema = z.union([
  RestorePreviewSchema,
  RestoreConfirmationSchema,
  RestoreConfirmationSchema.extend({
    expectedConfigRevision: CountSchema,
    confirmedManifestDigest: HexSha256Schema,
  }),
  z.strictObject({ abandon: z.literal(true) }),
]);
const RestorePlanSchema = z.strictObject({
  status: z.literal("planned"),
  notices: z.array(MemoryCodeValueSchema).min(1),
});
const DatabasePlanSchema = RestorePlanSchema.extend({
  backup: BackupSummarySchema.extend({ format: z.literal("database") }),
  scopePermissionReplacement: z
    .strictObject({
      added: CountSchema,
      changed: CountSchema,
      removed: CountSchema,
    })
    .nullable()
    .describe(
      "Changes when overwriting all Scope permissions, or null to keep them.",
    ),
});
const RestoredSchema = z.strictObject({
  status: z.literal("restored"),
  backup: BackupSummarySchema,
  preRestoreBackupId: PublicIdSchema.optional(),
  notices: z.array(MemoryCodeValueSchema).optional(),
});
const BackupRestoreOutputSchema = z.union([
  DatabasePlanSchema,
  RestorePlanSchema.extend({
    backup: BackupSummarySchema.extend({ format: z.literal("local-bundle") }),
    configRevision: CountSchema,
    manifestDigest: HexSha256Schema,
    currentPersonas: z.array(PersonaIdSchema),
    restoredPersonas: z.array(PersonaIdSchema),
    currentPersonaId: PersonaIdSchema.nullable(),
    restoredPersonaId: PersonaIdSchema.nullable(),
    restoredLearning: z.array(PersonaIdSchema),
    restoredEmbedding: z.array(PersonaIdSchema),
    restoredWorkBoundary: z.array(PersonaIdSchema),
    restoredScopeGeneration: z.array(z.string()),
    restoredScopeEmbedding: z.array(z.string()),
    generationModel: z.string().nullable(),
    vectorProvider: z
      .strictObject({
        providerId: z.string(),
        endpoint: z.string(),
        model: z.string(),
      })
      .nullable(),
  }),
  RestoredSchema,
  z.strictObject({ status: z.literal("abandoned") }),
]);

export const DataEnvironmentRowSchema = EnvironmentSchema.extend({
  kind: z.literal("environment"),
  environmentId: EnvironmentIdSchema,
  osVersion: ScopeNameSchema,
});
export const DataMemoryRowSchema = MemoryRecordSchema.extend({
  attributes: MemoryAttributesSchema.omit({ environment: true }).extend({
    environmentId: EnvironmentIdSchema,
  }),
  conversationId: ConversationIdSchema.optional(),
});

const DataExportInputSchema = ScopeIdInputSchema.extend({
  destination: z
    .string()
    .min(1)
    .describe("Absolute path for the JSONL export."),
});
const DataImportInputSchema = z.strictObject({
  source: z.string().min(1).describe("Absolute path to the JSONL import file."),
  scopeMappings: z.record(CoreIdSchema, CoreIdSchema),
  dryRun: z.boolean().meta({ default: false }).optional(),
});
const DataPurgeInputSchema = ScopeIdInputSchema.extend({
  confirmedScopeId: CoreIdSchema,
  confirmedName: ScopeNameSchema.optional(),
  period: z
    .union([
      UsagePeriodSchema.required({ from: true }),
      UsagePeriodSchema.required({ to: true }),
    ])
    .optional(),
  dryRun: z.boolean().meta({ default: false }).optional(),
});
const DataExportOutputSchema = ScopeIdInputSchema.extend({
  status: z.literal("exported"),
  recordCount: CountSchema,
  bytes: CountSchema,
});
const DataImportOutputSchema = z.strictObject({
  status: z.enum(["planned", "imported"]),
  saved: CountSchema,
  duplicates: CountSchema,
  conflicts: CountSchema,
  invalid: CountSchema,
});
const DataPurgeOutputSchema = ScopeIdInputSchema.extend({
  status: z.enum(["planned", "purged"]),
  recordCount: CountSchema.optional(),
  oldestAt: MemoryDateSchema.optional(),
  newestAt: MemoryDateSchema.optional(),
});

const PersonaUsageRowSchema = UsageRowSchema.extend({
  stage: z.enum(["reflection", "consolidation"]),
});

const ContextItemsSchema = z.strictObject({
  units: CountSchema,
  included: CountSchema,
  omitted: CountSchema,
});
const ContextQuotesSchema = ContextItemsSchema.extend({
  excerpted: CountSchema,
  deduped: CountSchema,
});

export const PersonaContextMetricsSchema = z.strictObject({
  hostLimit: CountSchema,
  nudgeReserved: CountSchema,
  personaBudget: CountSchema,
  totalUnits: CountSchema,
  overflowed: z.boolean(),
  searchTimedOut: z.boolean(),
  full: z.boolean(),
  skipReasons: z.array(
    z.enum([
      "overflowed",
      "emptyQuery",
      "searchTimedOut",
      "semanticSearchFailed",
      "followUpEarlierSuppressed",
      "notesUnchanged",
      "followUpBeliefsSuppressed",
      "noRelevantSearchHits",
      "allQuotesDeduplicated",
      "workBoundaryOmitted",
    ]),
  ),
  sections: z.strictObject({
    fixed: z.strictObject({ units: CountSchema, beliefs: CountSchema }),
    notes: ContextItemsSchema,
    framing: z.strictObject({ units: CountSchema }),
    earlier: ContextQuotesSchema,
    beliefs: ContextItemsSchema.extend({
      evidenceIncluded: CountSchema,
      evidenceExcerpted: CountSchema,
    }),
    memories: ContextQuotesSchema,
    background: ContextQuotesSchema,
  }),
});

const IconInputSchema = z
  .base64()
  .min(1)
  .max(4 * 1024 * 1024);
const StoredIconSchema = z
  .base64()
  .min(1)
  .max(128 * 1024)
  .nullable();

const ForkSelectorSchema = z.union([
  z.enum(["all", "none"]),
  z.array(CoreIdSchema).max(10000),
]);
const ForkPolicySchema = z.enum(["new-seed", "effective", "none"]);
const ForkInputSchema = PersonaBindingSchema.extend({
  sourcePersonaId: PersonaIdSchema,
  copyIcon: z.boolean().optional(),
  seedJson: z.string(),
  notes: ForkSelectorSchema,
  backgrounds: ForkSelectorSchema,
  directionPolicy: ForkPolicySchema,
  additionalNotesJson: z.string().optional(),
  additionalBackgroundsJson: z.string().optional(),
  allowGlobalAdditionalBackgrounds: z.boolean().optional(),
  workBoundary: z.boolean().optional(),
});
const ForkBinding = {
  expectedSourceGeneration: PersonaGenerationSchema,
  expectedSnapshotDigest: HexSha256Schema,
};
const ForkResultSchema = PersonaBindingSchema.extend({
  sourcePersonaId: PersonaIdSchema,
  sourceGeneration: PersonaGenerationSchema,
  snapshotDigest: HexSha256Schema,
  ...ForkBinding,
  backgroundCount: CountSchema,
});
const ForkDirectionSchema = DirectionSchema.pick({
  source: true,
  statement: true,
});

const PersonaToggleInputSchema = PersonaBindingSchema.extend({
  action: z.enum(["on", "off", "status"]),
  dryRun: z.boolean(),
  expectedConfigRevision: CountSchema.optional(),
});

const PersonaInspectInputSchema = PersonaBindingSchema.extend({
  query: z.string().optional(),
  mode: z.literal("hook").optional(),
  directory: z.string().min(1).max(4096).optional(),
});

const RemoteSavePendingSchema = z.strictObject({
  present: z.boolean(),
  damaged: z.boolean(),
  digest: z.string().nullable(),
});

const TurnRecoverySchema = z.strictObject({
  remoteSavePending: RemoteSavePendingSchema.optional(),
  undeliverableTurns: z.array(
    PersonaBindingSchema.extend({ count: CountSchema }),
  ),
  totalUndeliverableTurns: CountSchema,
  undeliverableDigest: z.string().nullable(),
});

export const adminOperationSchemas = {
  ...personaReads,
  "admin.persona.direction.show": {
    input: PersonaBindingSchema,
    output: DirectionSchema.extend(PersonaBindingSchema.shape),
  },
  "admin.persona.direction.update": {
    input: z.union([
      DirectionUpdateSchema.options[0].extend(PersonaBindingSchema.shape),
      DirectionUpdateSchema.options[1].extend(PersonaBindingSchema.shape),
    ]),
    output: DirectionResultSchema.extend(PersonaBindingSchema.shape),
  },
  "admin.persona.icon.update": {
    input: PersonaBindingSchema.extend({
      icon: IconInputSchema.nullable(),
      dryRun: z.boolean().optional(),
    }),
    output: PersonaBindingSchema.extend({ icon: StoredIconSchema }),
  },
  "admin.persona.create": {
    input: z.strictObject({
      personaId: PersonaIdSchema,
      seedJson: z.string(),
      backgroundsJson: z.string().optional(),
      icon: IconInputSchema.optional(),
      dryRun: z.boolean(),
    }),
    output: PersonaBindingSchema.extend({
      creationState: z.enum(["new", "resume", "alreadyComplete"]).optional(),
      icon: z
        .strictObject({
          sourceFormat: z.enum(["png", "jpeg", "webp"]),
          sourceBytes: CountSchema,
          storedBytes: CountSchema,
          sourceSha256: HexSha256Schema,
        })
        .optional(),
      backgroundInputCount: CountSchema,
      backgroundCount: CountSchema,
      totalBytes: CountSchema,
    }),
  },
  "admin.persona.fork": {
    input: z.union([
      ForkInputSchema.extend({ dryRun: z.literal(true) }),
      ForkInputSchema.extend({ dryRun: z.literal(false), ...ForkBinding }),
    ]),
    output: z.union([
      ForkResultSchema.extend({ creationState: z.literal("alreadyComplete") }),
      ForkResultSchema.extend({
        creationState: z.enum(["new", "resume", "alreadyComplete"]),
        totalBytes: CountSchema,
        noteCount: CountSchema,
        additionalNoteCount: CountSchema,
        additionalBackgroundCount: CountSchema,
        globalBackgroundCount: CountSchema,
        privateBackgroundCount: CountSchema,
        directionPolicy: ForkPolicySchema,
        copyIcon: z.boolean(),
        sourceIconPresent: z.boolean(),
        sourceIconSha256: HexSha256Schema.nullable(),
        sourceDirection: ForkDirectionSchema,
        targetDirection: ForkDirectionSchema,
        sourceWorkBoundary: z.boolean(),
        targetWorkBoundary: z.boolean(),
        learning: z.literal(false),
        embedding: z.literal(false),
        valueChanges: z.array(
          personaReads["admin.persona.state"].output.shape.values.element.pick({
            valueId: true,
            statement: true,
            seedLevel: true,
            level: true,
          }),
        ),
        contextPreview: z.strictObject({
          budget: CountSchema,
          fixedUnits: CountSchema,
          notesIncluded: CountSchema,
          notesOmitted: CountSchema,
          beliefUnits: CountSchema,
          searchUnits: CountSchema,
        }),
      }),
    ]),
  },
  "admin.persona.work-boundary": {
    input: PersonaToggleInputSchema,
    output: PersonaBindingSchema.extend({
      configRevision: CountSchema,
      enabled: z.boolean(),
    }),
  },
  "admin.persona.embedding": {
    input: PersonaToggleInputSchema,
    output: PersonaBindingSchema.extend({
      configRevision: CountSchema,
      enabled: z.boolean(),
      providerId: z.string().nullable(),
      endpoint: z.string().nullable(),
      model: z.string().nullable(),
      backgroundCount: CountSchema.nullable(),
      pendingEmbeddings: CountSchema.nullable(),
      pendingAtLeast: z.boolean(),
      failedEmbeddings: CountSchema.nullable(),
    }),
  },
  "admin.persona.export": {
    input: PersonaBindingSchema,
    output: z.strictObject({
      templateJson: z.string(),
      backgroundCount: CountSchema,
      totalBytes: CountSchema,
    }),
  },
  "admin.persona.inspect": {
    input: z.union([
      PersonaBindingSchema.extend({
        query: z.string().optional(),
        mode: z.literal("explicit"),
        followUp: z.literal(false).optional(),
      }),
      PersonaInspectInputSchema.extend({ followUp: z.boolean().optional() }),
      PersonaInspectInputSchema.extend({
        priorQueries: z.array(z.string()).max(20),
        followUp: z.literal(false).optional(),
      }),
    ]),
    output: PersonaBindingSchema.extend({
      seed: z.record(z.string(), z.unknown()),
      context: PersonaContextMetricsSchema,
      workBoundary: z.boolean(),
      priorTurns: z.array(PersonaContextMetricsSchema).max(20).optional(),
      text: z.string().nullable(),
      personaText: z.string().nullable(),
      backgroundCount: CountSchema,
      pendingEmbeddings: CountSchema,
      pendingAtLeast: z.boolean(),
      failedEmbeddings: CountSchema,
      backgroundSemantic: z.enum(["used", "notRequested", "failed"]).optional(),
      matches: z
        .array(
          z.strictObject({
            inputId: CoreIdSchema,
            excerpt: z.string(),
            included: z.boolean(),
          }),
        )
        .optional(),
    }),
  },
  "admin.persona.inventory": {
    input: EmptyInputSchema,
    output: z.strictObject({
      personaId: PersonaIdSchema.nullable(),
      configRevision: CountSchema,
      personas: z.array(
        PersonaBindingSchema.extend({
          seedName: z.string().nullable(),
          icon: StoredIconSchema,
          learningEnabled: z.boolean(),
          embeddingEnabled: z.boolean(),
          workBoundary: z.boolean(),
          available: z.boolean(),
        }),
      ),
      // Each selected directory with its persona. Null uses none there.
      personaDirectories: z.record(z.string(), PersonaIdSchema.nullable()),
    }),
  },
  "admin.persona.usage.show": {
    input: PersonaBindingSchema.extend({
      period: UsagePeriodSchema.optional(),
    }),
    output: z.strictObject({ items: z.array(PersonaUsageRowSchema) }),
  },
  "admin.persona.usage.intervals": {
    input: z.strictObject({
      bounds: UsageBoundsSchema,
      personaId: PersonaIdSchema.optional(),
    }),
    output: z.strictObject({
      items: z.array(
        PersonaUsageRowSchema.extend({
          personaId: PersonaIdSchema,
          interval: CountSchema,
          batch: z.boolean(),
        }),
      ),
      unavailablePersonaIds: z.array(PersonaIdSchema),
    }),
  },
  "admin.persona.select": {
    // The home default always names its value. A directory selection is
    // removed by leaving the ID out, and null turns the persona off there.
    input: z.union([
      z.strictObject({
        personaId: PersonaIdSchema.nullable(),
        dryRun: z.boolean(),
        expectedConfigRevision: CountSchema.optional(),
      }),
      z.strictObject({
        personaId: PersonaIdSchema.nullable().optional(),
        directory: z
          .string()
          .min(1)
          .max(4096)
          .describe("Absolute path on the Worker's machine."),
        dryRun: z.boolean(),
        expectedConfigRevision: CountSchema.optional(),
      }),
    ]),
    output: z.strictObject({
      personaId: PersonaIdSchema.nullable(),
      configRevision: CountSchema,
      // The selected directory as it is stored and matched.
      directory: z.string().optional(),
    }),
  },
  "admin.persona.belief.delete": {
    input: z.union([
      BeliefTargetSchema.extend({ dryRun: z.literal(true) }),
      BeliefTargetSchema.extend({
        dryRun: z.literal(false),
        expectedStateVersion: CountSchema,
        expectedPersonaGeneration: PersonaGenerationSchema,
      }),
    ]),
    output: BeliefTargetSchema.extend({
      dryRun: z.boolean(),
      stateVersion: CountSchema,
      personaGeneration: PersonaGenerationSchema,
      deletedBeliefs: z.array(BeliefSummarySchema).min(1),
      links: CountSchema,
      replacements: CountSchema,
      exceptions: CountSchema,
    }),
  },
  "admin.persona.delete": {
    input: z.union([
      PersonaBindingSchema.extend({ dryRun: z.literal(true) }),
      PersonaBindingSchema.extend({
        dryRun: z.literal(false),
        expectedConfigRevision: CountSchema,
        expectedDeleteDigest: HexSha256Schema,
      }),
    ]),
    output: PersonaBindingSchema.extend({
      configRevision: CountSchema,
      deleteDigest: HexSha256Schema,
      archivePath: z.string(),
      directoryPresent: z.boolean(),
      homeDefault: z.boolean(),
      directoryPins: CountSchema,
      learningPermission: z.boolean(),
      embeddingPermission: z.boolean(),
      workBoundarySetting: z.boolean(),
      pendingTurns: CountSchema,
    }),
  },
  "admin.persona.discard": {
    input: z.union([
      RestorePreviewSchema,
      RestoreConfirmationSchema.extend({
        confirmedPersonaIds: z.array(PersonaIdSchema).nullable(),
        expectedConfigRevision: CountSchema,
      }),
    ]),
    output: z.discriminatedUnion("status", [
      DatabasePlanSchema.extend({
        configRevision: CountSchema,
        discardPersonas: z.array(PersonaIdSchema).nullable(),
        archivePath: z.string(),
      }),
      RestoredSchema.extend({
        backup: DatabasePlanSchema.shape.backup,
        archivePath: z.string(),
      }),
    ]),
  },
  "admin.persona.recover": {
    input: z.union([
      z.strictObject({
        dryRun: z.literal(true),
        personaId: PersonaIdSchema.optional(),
      }),
      z.strictObject({
        dryRun: z.literal(false),
        discardRemoteSave: z.literal(true),
        expectedRemoteSaveDigest: z.string(),
        discardIncompletePersonas: z.literal(false).optional(),
        discardUndeliverableTurns: z.literal(false).optional(),
      }),
      z.strictObject({
        dryRun: z.literal(false),
        discardRemoteSave: z.literal(false).optional(),
        discardUndeliverableTurns: z.literal(true),
        personaId: PersonaIdSchema.optional(),
        expectedUndeliverableDigest: z.string(),
        discardIncompletePersonas: z.literal(false).optional(),
      }),
      z.strictObject({
        dryRun: z.literal(false),
        discardIncompletePersonas: z.literal(true),
        expectedIncompletePersonasDigest: z.string(),
        personaId: PersonaIdSchema.optional(),
        discardRemoteSave: z.literal(false).optional(),
        discardUndeliverableTurns: z.literal(false).optional(),
      }),
    ]),
    // Execution may omit unrelated queues.
    output: z.union([
      TurnRecoverySchema.extend({
        remoteSavePending: RemoteSavePendingSchema,
        incompletePersonas: z.array(PersonaBindingSchema),
        damagedPersonas: z
          .array(
            z.strictObject({ personaId: PersonaIdSchema, reason: z.string() }),
          )
          .optional(),
        incompletePersonasDigest: z.string().nullable(),
      }),
      TurnRecoverySchema,
      z.strictObject({ archivePath: z.string() }),
      z.strictObject({ remoteSavePending: RemoteSavePendingSchema }),
    ]),
  },
  "admin.persona.learning": {
    input: PersonaBindingSchema.extend({
      action: z.enum(["on", "off", "status", "retry"]),
      dryRun: z.boolean(),
      expectedConfigRevision: CountSchema.optional(),
    }),
    output: PersonaBindingSchema.extend({
      configRevision: CountSchema,
      enabled: z.boolean(),
      model: z.string().nullable(),
      state: z.enum([
        "off",
        "idle",
        "waiting",
        "pending",
        "running",
        "blocked",
        "unknown",
      ]),
      reason: z.string().nullable(),
      pendingTraces: CountSchema.nullable(),
    }),
  },
  ...historyOperationSchemas,
  ...scopeOperations,
  "admin.search.cache.clear": {
    input: EmptyInputSchema,
    output: z.strictObject({ cleared: z.literal(true) }),
  },
  "admin.config.list": {
    input: EmptyInputSchema,
    output: ConfigListOutputSchema,
  },
  "admin.config.get": {
    input: ConfigGetInputSchema,
    output: ConfigGetOutputSchema,
  },
  "admin.config.init": {
    input: InitInputSchema,
    output: ChangePlanOutputSchema,
  },
  "admin.config.reset": {
    input: z.strictObject({
      dryRun: z.boolean().meta({ default: false }).optional(),
    }),
    output: ChangePlanOutputSchema,
  },
  "admin.database.status": {
    input: EmptyInputSchema,
    output: DatabaseStatusOutputSchema,
  },
  ...providerOperations,
  "admin.integration.list": {
    input: PageInputV1Schema,
    output: pageOutputSchema(IntegrationSummarySchema),
  },
  "admin.integration.add": {
    input: IntegrationAddInputSchema,
    output: IntegrationResultSchema,
  },
  "admin.integration.update": {
    input: IntegrationUpdateInputSchema,
    output: IntegrationResultSchema,
  },
  "admin.integration.test": {
    input: z.strictObject({ integrationId: PublicIdSchema }),
    output: IntegrationResultSchema,
  },
  "admin.integration.remove": {
    input: z.strictObject({
      integrationId: PublicIdSchema,
      dryRun: z.boolean().meta({ default: false }).optional(),
    }),
    output: IntegrationResultSchema,
  },
  "admin.remote.code": {
    input: EmptyInputSchema,
    output: z.strictObject({
      code: z.string().regex(/^[a-f0-9]{32}$/u),
      expiresAt: Rfc3339Schema,
    }),
  },
  "admin.remote.devices": {
    input: EmptyInputSchema,
    output: z.strictObject({
      items: z.array(
        z.strictObject({
          registrationId: PublicIdSchema,
          environmentId: EnvironmentIdSchema,
          name: z.string().min(1),
          registeredAt: Rfc3339Schema,
        }),
      ),
    }),
  },
  "admin.remote.revoke": {
    input: z.strictObject({ registrationId: PublicIdSchema }),
    output: z.strictObject({ registrationId: PublicIdSchema }),
  },
  "admin.worker.status": {
    input: z.strictObject({ expectedHome: z.string().min(1).optional() }),
    output: WorkerStatusOutputSchema,
  },
  "admin.worker.start": {
    input: EmptyInputSchema,
    output: WorkerStatusOutputSchema,
  },
  "admin.worker.stop": {
    input: WorkerStopInputSchema,
    output: WorkerStatusOutputSchema,
  },
  "admin.worker.logs": {
    input: WorkerLogInputSchema,
    output: WorkerLogOutputSchema,
  },
  "admin.backup.create": {
    input: BackupCreateInputSchema,
    output: BackupSummarySchema,
  },
  "admin.backup.list": {
    input: PageInputV1Schema,
    output: pageOutputSchema(
      z.union([
        BackupSummarySchema,
        z.strictObject({
          backupId: PublicIdSchema,
          status: z.literal("corrupt"),
        }),
      ]),
    ),
  },
  "admin.backup.show": {
    input: BackupIdInputSchema,
    output: BackupSummarySchema,
  },
  "admin.backup.restore": {
    input: BackupRestoreInputSchema,
    output: BackupRestoreOutputSchema,
  },
  "admin.backup.delete": {
    input: BackupIdInputSchema,
    output: RevisionedMutationOutputSchema,
  },
  "admin.data.export": {
    input: DataExportInputSchema,
    output: DataExportOutputSchema,
  },
  "admin.data.import": {
    input: DataImportInputSchema,
    output: DataImportOutputSchema,
  },
  "admin.data.purge": {
    input: DataPurgeInputSchema,
    output: DataPurgeOutputSchema,
  },
} as const satisfies Readonly<Record<string, OperationSchemaPair>>;

export type AdminOperationId = keyof typeof adminOperationSchemas;
export type AdminOperationOutput<T extends AdminOperationId> = z.output<
  (typeof adminOperationSchemas)[T]["output"]
>;
