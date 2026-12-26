import { z } from "zod";
import {
  CategorySchema,
  ClaimPositionSchema,
  ConversationIdSchema,
  CoreIdSchema,
} from "./common.js";
import {
  ClaimViewSchema,
  CountSchema,
  EntityNameSchema,
  EnvironmentSchema,
  EntityViewSchema,
  EvidenceSpanSchema,
  ExcerptSchema,
  FindCursorSchema,
  MemoryAttributesSchema,
  MemoryRecordSchema,
  MemoryTextSchema,
  PeriodSchema,
  ProfileViewSchema,
  ReadSelectionFields,
  RecordRefSchema,
  RecordTargetSchema,
  ScopesSchema,
  SourceTagSchema,
  SourceTargetSchema,
  TopicHeadingSchema,
  TopicViewSchema,
  recordIdSchema,
} from "./core-records.js";
import {
  MemoryCodeValueSchema,
  MemoryDateSchema,
  MemoryKindSchema,
} from "./memory-types.js";

const timeRange = PeriodSchema.required();
const validity = z.discriminatedUnion("kind", [
  z.strictObject({ kind: z.literal("at"), at: MemoryDateSchema }),
  z.strictObject({
    kind: z.literal("period"),
    range: timeRange,
    mode: z.enum(["overlap", "covers"]).optional(),
  }),
]);

export const MemorySearchInputSchema = z.strictObject({
  ...ReadSelectionFields,
  conversationOf: CoreIdSchema.optional(),
  query: MemoryTextSchema.max(2000),
  sourceTag: SourceTagSchema.optional(),
  knownSince: MemoryDateSchema.optional(),
  ranking: z
    .strictObject({
      recency: z.enum(["at", "recorded", "validFrom", "expiry"]).optional(),
      nearTime: MemoryDateSchema.optional(),
    })
    .optional(),
  period: PeriodSchema.optional(),
  scope: z
    .strictObject({
      kinds: z.array(MemoryKindSchema).min(1).max(4).optional(),
      includeRepresented: z.boolean().optional(),
    })
    .optional(),
  conditions: z
    .strictObject({
      validity: validity.optional(),
      occurredPeriod: timeRange.optional(),
      relatedTo: RecordTargetSchema.optional(),
      appliesTo: CoreIdSchema.optional(),
      position: ClaimPositionSchema.optional(),
      includeUnknown: z.boolean().optional(),
    })
    .optional(),
});

const searchRecord = z.discriminatedUnion("kind", [
  z.strictObject({
    kind: z.literal("memory"),
    conversationId: ConversationIdSchema.optional(),
    attributes: MemoryAttributesSchema,
    excerpt: ExcerptSchema,
  }),
  z.strictObject({
    kind: z.literal("claim"),
    claim: ClaimViewSchema,
    topics: z.array(
      TopicHeadingSchema.extend({ claims: z.array(CoreIdSchema) }),
    ),
    entities: z.array(EntityNameSchema),
  }),
  TopicHeadingSchema.extend({
    kind: z.literal("topic"),
    claims: z.array(CoreIdSchema),
  }),
  z.strictObject({
    kind: z.literal("entity"),
    entity: EntityNameSchema,
    description: z.string().optional(),
    knownFrom: MemoryDateSchema,
    profile: ProfileViewSchema,
  }),
]);

const hitFields = {
  scopeId: CoreIdSchema,
  at: MemoryDateSchema,
  ref: RecordRefSchema,
};
export const MemorySearchItemSchema = z.strictObject({
  ...hitFields,
  record: searchRecord,
  lexical: z.number().min(0).max(1),
  similarity: z.number().min(-1).max(1).optional(),
  unverified: z.boolean(),
});
export const MemorySearchOutputSchema = z.strictObject({
  hits: z.array(MemorySearchItemSchema).max(100),
  candidates: CountSchema,
  knownAt: MemoryDateSchema,
  searchRoute: z.strictObject({
    lexical: z.boolean(),
    semantic: z.enum(["disabled", "available", "unavailable"]),
  }),
  diagnostics: z.array(MemoryCodeValueSchema),
});

const findInput = z.strictObject({
  ...ReadSelectionFields,
  words: MemoryTextSchema.optional(),
  period: PeriodSchema.optional(),
  sourceTag: SourceTagSchema.optional(),
  targets: z
    .strictObject({
      memory: z.boolean(),
      claim: z.boolean(),
      topic: z.boolean(),
      entity: z.boolean(),
    })
    .optional(),
  cursor: FindCursorSchema.optional(),
});
export const MemoryFindInputSchema = z.union([
  findInput.required({ words: true }),
  findInput.required({ period: true }),
  findInput.required({ sourceTag: true }),
]);
export const MemoryFindItemSchema = z.strictObject({
  ...hitFields,
  record: z.discriminatedUnion("kind", [
    z.strictObject({
      kind: z.literal("memory"),
      attributes: MemoryAttributesSchema,
    }),
    recordIdSchema("claim").extend({
      environment: EnvironmentSchema.optional(),
      position: ClaimPositionSchema.optional(),
    }),
    recordIdSchema("topic").extend({
      environment: EnvironmentSchema.optional(),
      category: CategorySchema,
    }),
    recordIdSchema("entity").extend({
      environment: EnvironmentSchema.optional(),
    }),
  ]),
  excerpt: ExcerptSchema,
});
export const MemoryFindOutputSchema = z.strictObject({
  hits: z.array(MemoryFindItemSchema).max(100),
  knownAt: MemoryDateSchema,
  nextCursor: FindCursorSchema.optional(),
  diagnostics: z.array(MemoryCodeValueSchema),
});

const memoryRef = recordIdSchema("memory");
const neighbours = z
  .number()
  .int()
  .min(0)
  .max(50)
  .meta({ default: 5 })
  .optional();
/** Selects a Memory and a bounded window of neighbouring utterances. */
export const MemoryContextInputSchema = z.strictObject({
  target: z.union([memoryRef, z.strictObject({ ref: memoryRef })]),
  before: neighbours,
  after: neighbours,
  scopes: ReadSelectionFields.scopes,
  knownAt: ReadSelectionFields.knownAt,
});
/** The visible conversation window and its anchor at the resolved record time. */
export const MemoryContextOutputSchema = z.strictObject({
  knownAt: MemoryDateSchema,
  context: z
    .strictObject({
      scopeId: CoreIdSchema,
      conversationId: ConversationIdSchema.optional(),
      items: z
        .array(
          z.strictObject({
            ref: memoryRef,
            attributes: MemoryAttributesSchema,
            text: z.string(),
            truncated: z.boolean(),
          }),
        )
        .min(1)
        .max(101),
      anchor: CountSchema.max(50),
      moreBefore: z.boolean(),
      moreAfter: z.boolean(),
    })
    .nullable(),
});

const recent = z.strictObject({
  conversations: z
    .number()
    .int()
    .min(1)
    .max(100)
    .meta({ default: 10 })
    .optional(),
  knownAt: ReadSelectionFields.knownAt,
});
/** Selects the newest readable log conversations, optionally searching their utterances. */
export const MemoryRecentInputSchema = z.union([
  recent,
  recent.extend({
    query: MemorySearchInputSchema.shape.query,
    limit: ReadSelectionFields.limit,
  }),
]);
const utterance = z.strictObject({
  ref: memoryRef,
  at: MemoryDateSchema,
  attributes: MemoryAttributesSchema,
  excerpt: ExcerptSchema,
});
const conversation = z.strictObject({
  scopeId: CoreIdSchema,
  conversationId: ConversationIdSchema,
  memories: CountSchema.min(1),
  environment: EnvironmentSchema.optional(),
  first: utterance,
  last: utterance,
});
const conversations = z.array(conversation).max(100);

// One row per Scope and conversation, newest last utterance first.
// Continue with the first page's knownAt and the previous page's nextCursor.
export const MemoryConversationsInputSchema = z.strictObject({
  ...ReadSelectionFields,
  cursor: FindCursorSchema.optional(),
});
export const MemoryConversationsOutputSchema = z.strictObject({
  items: conversations,
  knownAt: MemoryDateSchema,
  nextCursor: FindCursorSchema.optional(),
});

/** Conversation summaries or a search page from the selected conversations. */
export const MemoryRecentOutputSchema = z.union([
  z.strictObject({
    knownAt: MemoryDateSchema,
    conversations,
  }),
  MemorySearchOutputSchema,
]);

/** Lists explicitly saved Memories with optional words and find pagination. */
export const MemoryRememberedInputSchema = findInput.pick({
  words: true,
  knownAt: true,
  limit: true,
  cursor: true,
});
/** A newest-first find page from readable knowledge Scopes. */
export const MemoryRememberedOutputSchema = MemoryFindOutputSchema;

// Lists every record one step from the target, newest first like find. A
// continuation passes the same input, including the knownAt first passed.
export const MemoryRelatedInputSchema = z.strictObject({
  ...ReadSelectionFields,
  target: RecordTargetSchema,
  // Omitted kinds read every kind; order and repeats do not matter.
  kinds: z.array(MemoryKindSchema).min(1).max(4).optional(),
  cursor: FindCursorSchema.optional(),
});
export const MemoryRelatedOutputSchema = MemoryFindOutputSchema;

const bodyCursor = z.string().min(1).max(1024);
export const MemoryGetInputSchema = z.strictObject({
  target: RecordTargetSchema,
  scopes: ScopesSchema.optional(),
  knownAt: MemoryDateSchema.optional(),
  cursor: bodyCursor.optional(),
});
const getRecord = z.discriminatedUnion("kind", [
  MemoryRecordSchema.omit({ scopeId: true }).extend({
    kind: z.literal("memory"),
    // Offsets count Unicode scalars, like core's excerpts and evidence
    // spans; the Worker keeps each part within 256 KiB of UTF-8.
    bodyRange: z
      .strictObject({
        start: CountSchema,
        end: CountSchema,
        total: CountSchema,
      })
      .optional(),
    nextCursor: bodyCursor.optional(),
  }),
  ClaimViewSchema.extend({ kind: z.literal("claim") }),
  TopicViewSchema.extend({ kind: z.literal("topic") }),
  EntityViewSchema.extend({ kind: z.literal("entity") }),
]);
export const MemoryGetOutputSchema = z.union([
  z.strictObject({ record: z.null() }),
  z.strictObject({
    record: getRecord,
    scopeId: CoreIdSchema,
    knownAt: MemoryDateSchema,
    ref: RecordRefSchema,
  }),
]);

export const MemorySourcesInputSchema = z.strictObject({
  target: SourceTargetSchema,
  scopes: ScopesSchema.optional(),
  knownAt: MemoryDateSchema.optional(),
});
export const MemorySourcesOutputSchema = z.strictObject({
  items: z.array(
    EvidenceSpanSchema.extend({
      scopeId: CoreIdSchema,
      claimId: CoreIdSchema,
      attributes: MemoryAttributesSchema,
      text: z.string(),
      total: CountSchema.describe("Characters in the whole Memory body."),
    }),
  ),
  knownAt: MemoryDateSchema,
});
export const MemoryExportInputSchema = z.strictObject({
  ids: z.array(CoreIdSchema).min(1).max(100),
  scopes: ScopesSchema.optional(),
});
export const MemoryExportOutputSchema = z.strictObject({
  items: z.array(MemoryRecordSchema).max(100),
});

export type MemorySearchInput = z.infer<typeof MemorySearchInputSchema>;
export type MemorySearchItem = z.infer<typeof MemorySearchItemSchema>;
export type MemorySearchOutput = z.infer<typeof MemorySearchOutputSchema>;
/** Selects a Memory and a bounded window of neighbouring utterances. */
export type MemoryContextInput = z.infer<typeof MemoryContextInputSchema>;
/** The visible conversation window and its anchor at the resolved record time. */
export type MemoryContextOutput = z.infer<typeof MemoryContextOutputSchema>;
/** Selects the newest readable log conversations, optionally searching their utterances. */
export type MemoryRecentInput = z.infer<typeof MemoryRecentInputSchema>;
/** Conversation summaries or a search page from the selected conversations. */
export type MemoryRecentOutput = z.infer<typeof MemoryRecentOutputSchema>;
/** Lists explicitly saved Memories with optional words and find pagination. */
export type MemoryRememberedInput = z.infer<typeof MemoryRememberedInputSchema>;
/** A newest-first find page from readable knowledge Scopes. */
export type MemoryRememberedOutput = z.infer<
  typeof MemoryRememberedOutputSchema
>;
export type MemoryConversationsInput = z.infer<
  typeof MemoryConversationsInputSchema
>;
export type MemoryConversationsOutput = z.infer<
  typeof MemoryConversationsOutputSchema
>;
export type MemoryFindInput = z.infer<typeof MemoryFindInputSchema>;
export type MemoryFindOutput = z.infer<typeof MemoryFindOutputSchema>;
export type MemoryRelatedInput = z.infer<typeof MemoryRelatedInputSchema>;
export type MemoryRelatedOutput = z.infer<typeof MemoryRelatedOutputSchema>;
export type MemoryGetInput = z.infer<typeof MemoryGetInputSchema>;
export type MemoryGetOutput = z.infer<typeof MemoryGetOutputSchema>;
export type MemorySourcesInput = z.infer<typeof MemorySourcesInputSchema>;
export type MemorySourcesOutput = z.infer<typeof MemorySourcesOutputSchema>;
