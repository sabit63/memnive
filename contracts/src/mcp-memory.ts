import {
  DirectionResultSchema,
  DirectionStatementSchema,
  directionVersion,
} from "./persona-reads.js";
import { z } from "zod";
import {
  ClaimPositionSchema,
  CoreErrorSchema,
  SpeakerSchema,
  WellFormedUnicodeStringSchema,
} from "./common.js";
import { CountSchema, ExcerptSchema, PeriodSchema } from "./core-records.js";
import { MemoryDateSchema, MemoryKindSchema } from "./memory-types.js";
import { CaptureSkippedSchema, CaptureSpeakerSchema } from "./memory-write.js";
import {
  TopicRebuildInputSchema,
  TopicRebuildOutputSchema,
} from "./topic-rebuild.js";
import {
  MemoryForgetInputSchema as WorkerForgetInputSchema,
  MemoryForgetOutputSchema as WorkerForgetOutputSchema,
} from "./worker-memory-forget.js";
import { MemoryExportInputSchema } from "./worker-memory-read.js";

const reference = (pattern: RegExp) =>
  z
    .string()
    .max(128)
    .regex(pattern)
    .describe(
      "Pass the returned ref unchanged, including its timestamp if present.",
    );
const ref = reference(/^(?:m_[0-9a-fA-F]{32}|[cte]_[0-9a-fA-F]{32}_[0-9]+)$/u);
const memoryRef = reference(/^m_[0-9a-fA-F]{32}$/u);
const entityRef = reference(/^e_[0-9a-fA-F]{32}_[0-9]+$/u);
const sourceRef = reference(/^[ct]_[0-9a-fA-F]{32}_[0-9]+$/u);
const forgetRef = reference(
  /^(?:m_[0-9a-fA-F]{32}|[ct]_[0-9a-fA-F]{32}_[0-9]+)$/u,
);
const budget = z.number().int().min(1000).max(32000).optional();
// Keep each regex in a typed schema so shared JSON Schema definitions preserve
// the type of every pattern constraint.
const text = (min: number, max?: number) => {
  const nonNul = z
    .string()
    .min(min)
    // oxlint-disable-next-line eslint/no-control-regex -- Core rejects NUL in text.
    .regex(/^[^\x00]+$/u);
  return WellFormedUnicodeStringSchema.and(
    max === undefined ? nonNul : nonNul.max(max),
  );
};
const scopeName = WellFormedUnicodeStringSchema.and(
  // oxlint-disable-next-line eslint/no-control-regex -- Core rejects NUL in names.
  z.string().regex(/^[^\x00]{1,64}$/u),
);
const captureId = WellFormedUnicodeStringSchema.and(
  // oxlint-disable-next-line eslint/no-control-regex -- Core rejects NUL in IDs.
  z.string().regex(/^[^\x00]{1,512}$/u),
);
const scope = scopeName
  .describe(
    "Choose a name from session writeScopes. Omit to use the default writeScope.",
  )
  .optional();
const scopes = z
  .array(scopeName)
  .describe(
    "Omit to search session readScopes. Name scopes from readScopes to narrow the search. Include personaConversation by name to search persona turns.",
  )
  .optional();
const kinds = z.array(MemoryKindSchema).min(1).max(4).optional();
const knownAt = MemoryDateSchema.optional().describe(
  "Recorded-history cutoff in RFC 3339, at or after the Unix epoch.",
);
const period = z
  .union([
    PeriodSchema.required({ from: true }),
    PeriodSchema.required({ to: true }),
  ])
  .describe("Utterance time range with at least one RFC 3339 bound.");
const selection = {
  kinds,
  scopes,
  knownAt,
  limit: z.number().int().min(1).max(100).meta({ default: 20 }).optional(),
  charBudget: budget.describe(
    "Complete Markdown budget in Unicode scalars. Default 6000.",
  ),
};
const read = {
  scopes,
  charBudget: budget.describe(
    "Complete Markdown budget in Unicode scalars. Default 12000.",
  ),
};
const graphCondition = "Memories are unverified. See includeUnknown.";
const search = z.strictObject({
  action: z.literal("search").describe("Search by topic or reason."),
  preset: z
    .literal("current")
    .describe(
      "Default to observed recency, Memories and Claims, including represented Memories. Explicit options override these defaults.",
    )
    .optional(),
  timeline: z
    .boolean()
    .describe(
      "Review policy changes in event order within top matches. Compare evidence and validity, not just recency.",
    )
    .optional(),
  conversationOf: memoryRef
    .describe(
      "Only Memories in this Memory ref's conversation and Scope. Omit for cross-conversation search.",
    )
    .optional(),
  query: text(1, 2000).describe("Natural language query."),
  ...selection,
  knownSince: MemoryDateSchema.describe(
    "Recorded after this RFC 3339 time, through knownAt.",
  ).optional(),
  recency: z
    .enum(["observed", "recorded", "validFrom", "validTo"])
    .describe(
      "Rank newest first without filtering. observed uses utterance or save time, latest Claim evidence or Topic/Entity publication. recorded uses record time. validFrom/validTo use Claim applicability bounds, with open ends newest for validTo.",
    )
    .optional(),
  nearTime: MemoryDateSchema.describe(
    "Prefer records close to this RFC 3339 time without filtering.",
  ).optional(),
  observedPeriod: period.optional(),
  occurredPeriod: PeriodSchema.required()
    .describe(`When an event occurred. ${graphCondition}`)
    .optional(),
  validAt: MemoryDateSchema.describe(
    `When a Claim applies. ${graphCondition}`,
  ).optional(),
  validPeriod: PeriodSchema.required()
    .extend({
      mode: z.enum(["overlap", "covers"]).optional(),
    })
    .describe(
      `Applicability period. Default mode is overlap. Use either validAt or validPeriod. ${graphCondition}`,
    )
    .optional(),
  relatedTo: ref
    .describe("Follow the knowledge graph one step from this ref.")
    .optional(),
  appliesTo: entityRef
    .describe(`Restrict by applicability to this Entity. ${graphCondition}`)
    .optional(),
  position: ClaimPositionSchema.describe(
    `Claim position. ${graphCondition}`,
  ).optional(),
  includeUnknown: z
    .boolean()
    .describe(
      "Include unverified matches. Set false to exclude Memories from graph conditions.",
    )
    .optional(),
  includeRepresented: z
    .boolean()
    .describe(
      "Memory condition. Include Memories already represented by Claims.",
    )
    .optional(),
});
const find = z.strictObject({
  action: z
    .literal("find")
    .describe("Exact words, identifiers or utterance times, newest first."),
  words: z
    .union([text(1), z.array(text(1)).min(1)])
    .describe(
      "All words or identifiers must match in full. Japanese inflections match dictionary forms.",
    )
    .optional(),
  observedPeriod: period.optional(),
  ...selection,
});
const neighbours = z
  .number()
  .int()
  .min(0)
  .max(50)
  .meta({ default: 5 })
  .optional();
const recent = z.strictObject({
  action: z
    .literal("recent")
    .describe(
      "Newest conversations before connection start. Show first and last excerpts or search their utterances with query, newest preferred.",
    ),
  conversations: z
    .number()
    .int()
    .min(1)
    .max(100)
    .meta({ default: 10 })
    .describe("How many of the newest conversations to read.")
    .optional(),
  charBudget: selection.charBudget,
});
const continuation = z.strictObject({
  action: z.enum([
    "search",
    "find",
    "context",
    "recent",
    "remembered",
    "related",
    "get",
    "sources",
  ]),
  cursor: z
    .string()
    .max(16384)
    .regex(/^m1\.[A-Za-z0-9_-]+$/u)
    .describe(
      "Use the returned continuation call. Include only action, cursor and optional charBudget.",
    ),
  charBudget: budget.describe("Omit to inherit the previous Markdown budget."),
});
export const MemoryReadInputSchema = z.union([
  search.omit({ validPeriod: true }),
  search.omit({ validAt: true }).required({ validPeriod: true }),
  z.strictObject({
    action: z
      .literal("context")
      .describe(
        "Read the utterances around a Memory in the same conversation.",
      ),
    ref: memoryRef,
    before: neighbours,
    after: neighbours,
    knownAt,
    ...read,
  }),
  recent,
  recent.extend({ query: search.shape.query, limit: selection.limit }),
  z.strictObject({
    action: z
      .literal("remembered")
      .describe("List explicitly saved Memories newest first."),
    words: find.shape.words,
    knownAt,
    limit: selection.limit,
    charBudget: selection.charBudget,
  }),
  find.required({ words: true }),
  find.required({ observedPeriod: true }),
  z.strictObject({
    action: z
      .literal("related")
      .describe("List records one step from a ref, newest first."),
    ref,
    ...selection,
  }),
  z.strictObject({
    action: z
      .literal("get")
      .describe("Full record by ref. Follow continuations."),
    ref,
    ...read,
  }),
  z.strictObject({
    action: z
      .literal("sources")
      .describe("Evidence for a Claim or Topic only."),
    ref: sourceRef,
    ...read,
  }),
  z.strictObject({
    action: z
      .literal("session")
      .describe(
        "Show readable and writable Scope names, the default and capture settings. Capture scope can label a work log or a marked persona conversation.",
      ),
  }),
  z.strictObject({
    action: z
      .literal("status")
      .describe("Show Worker health and background work for readable Scopes."),
  }),
  z.strictObject({
    action: z
      .literal("help")
      .describe("Show memnive CLI help without local settings."),
    command: z
      .array(z.string())
      .optional()
      .describe(
        'Command path such as ["persona", "use"]. Omit for top-level help.',
      ),
  }),
  continuation,
]);

export const MemoryWriteInputSchema = z.strictObject({
  action: z.literal("remember").describe("Save an original Memory."),
  content: text(1, 1_048_576),
  observedAt: MemoryDateSchema.describe(
    "When the content was said or observed, in RFC 3339, at or after the Unix epoch. Omit it for content from this conversation: the save time is used.",
  ).optional(),
  speaker: SpeakerSchema.describe(
    "Whose statement the content is: user for what the user said, decided or prefers, assistant for what you found yourself, or a person's name or label for third-party text.",
  ).optional(),
  source: text(1, 500)
    .describe(
      "The name of the Agent that saves it, written like claude-code, codex, agy or gemini.",
    )
    .optional(),
  scope,
});

const httpTurn = {
  conversationId: captureId.describe(
    "Stable conversation ID across reconnects.",
  ),
  turnId: captureId.describe("Unique within the conversation. Reuse on retry."),
};

const contextKind = z.enum(["full", "incremental"]);
export const PersonaContextOutputSchema = z.strictObject({
  context: z.string(),
  contextTicket: z.uuid(),
  contextKind,
});

export const PersonaContextModeSchema = contextKind
  .describe(
    "Use full to replace the system prompt each turn (default). Use incremental to append updates to retained conversation history.",
  )
  .meta({ default: "full" })
  .optional();

export const PersonaMemoryReadInputSchema = z.union([
  ...MemoryReadInputSchema.options,
  z.strictObject({
    action: z
      .literal("persona_direction")
      .describe(
        "Read the active persona's learning direction and both version fields before changing it.",
      ),
  }),
]);

const directionWrites = [
  z.strictObject({
    action: z.literal("persona_direction_set"),
    ...directionVersion,
    statement: DirectionStatementSchema,
  }),
  z.strictObject({
    action: z
      .literal("persona_direction_clear")
      .describe("Disable guidance, including the seed direction."),
    ...directionVersion,
  }),
  z.strictObject({
    action: z
      .literal("persona_direction_reset")
      .describe("Resume following the seed direction."),
    ...directionVersion,
  }),
] as const;
export const PersonaMemoryWriteInputSchema = z.union([
  MemoryWriteInputSchema,
  ...directionWrites,
]);

export const HttpMemoryReadInputSchema = PersonaMemoryReadInputSchema;

export const MemoryPersonaContextInputSchema = z.strictObject({
  ...httpTurn,
  contextMode: PersonaContextModeSchema,
  query: text(1, 1_048_576),
});

const singleMessageWrites = [
  MemoryWriteInputSchema.extend({
    idempotencyKey: captureId
      .describe(
        "Optional stable ID for one work Memory per Scope. Reuse it with identical content and metadata across retries, even after reconnecting. It does not set conversation identity. Unsupported for persona notes.",
      )
      .optional(),
  }),
  z.strictObject({
    action: z
      .literal("capture")
      .describe(
        "Send one user message or final assistant reply to the configured capture Scope when capture is enabled.",
      ),
    speaker: CaptureSpeakerSchema,
    content: MemoryWriteInputSchema.shape.content,
    observedAt: MemoryWriteInputSchema.shape.observedAt,
    conversationId: captureId.describe(
      "Use the same ID throughout the conversation, including after reinitializing or reconnecting.",
    ),
    messageId: captureId
      .describe(
        "Host-provided ID of this message. Reuse it on retries to avoid saving a resend twice. It also distinguishes repeated identical messages. Omit it if the host provides none and do not invent one.",
      )
      .optional(),
  }),
] as const;

export const CaptureMemoryWriteInputSchema = z.union([
  ...singleMessageWrites,
  z.strictObject({
    action: z
      .literal("capture_turn")
      .describe(
        "Capture a user prompt then the final assistant reply independently. Check both results and retry with the same IDs and content.",
      ),
    ...httpTurn,
    prompt: MemoryWriteInputSchema.shape.content,
    reply: MemoryWriteInputSchema.shape.content,
    observedAt: MemoryWriteInputSchema.shape.observedAt,
  }),
]);

export const HttpMemoryWriteInputSchema = z.union([
  ...singleMessageWrites,
  ...directionWrites,
  z.strictObject({
    action: z
      .literal("persona_turn")
      .describe("Save one complete turn, including work capture when enabled."),
    ...httpTurn,
    prompt: MemoryWriteInputSchema.shape.content,
    reply: MemoryWriteInputSchema.shape.content,
    contextTicket: z.string().max(512).optional(),
    observedAt: MemoryWriteInputSchema.shape.observedAt,
  }),
]);

const forgetScope = scopeName
  .describe(
    "Choose one name from writeScopes, captureScope (work log) or personaConversation. Omit to locate the refs.",
  )
  .optional();
const refs = z.array(forgetRef).min(1).max(100);
const execute = z.strictObject({
  action: z
    .literal("execute")
    .describe("Use the call supplied by preview after reviewing its targets."),
  refs,
  scope: forgetScope,
  confirmation: z
    .string()
    .max(85)
    .regex(/^[0-9]+\.[0-9a-f]{64}$/u),
});
export const MemoryForgetInputSchema = z.discriminatedUnion("action", [
  z.strictObject({
    action: z
      .literal("preview")
      .describe(
        "Resolve Memory, Claim or Topic refs to the Memories that would be forgotten.",
      ),
    refs,
    scope: forgetScope,
    charBudget: budget.describe(
      "Complete Markdown budget in Unicode scalars. Default 6000.",
    ),
  }),
  execute,
]);

const [forgetPreview, forgetExecute] = WorkerForgetInputSchema.options;
const [refTarget, ...idTargets] = forgetPreview.shape.targets.element.options;
const [memoryTarget, claimTarget, topicTarget] = refTarget.shape.ref.options;
const adminForgetTarget = z.union([
  refTarget.extend({
    ref: z.discriminatedUnion("kind", [
      memoryTarget,
      claimTarget.extend({ knownAt: knownAt.nonoptional() }),
      topicTarget.extend({ knownAt: knownAt.nonoptional() }),
    ]),
  }),
  ...idTargets,
]);
export const MemoryAdminInputSchema = z.union([
  z.strictObject({
    action: z
      .literal("export")
      .describe(
        "Export complete Memories in the requested ID order as Markdown.",
      ),
    ids: MemoryExportInputSchema.shape.ids,
    knownAt,
    charBudget: z
      .number()
      .int()
      .min(1000)
      .max(256000)
      .optional()
      .describe(
        "Complete Markdown budget in Unicode scalars. Default 64000. Truncated exports have no continuation cursor.",
      ),
  }),
  TopicRebuildInputSchema.extend({
    action: z
      .literal("topic.rebuild")
      .describe("Rebuild knowledge from a Topic ID and optional Scope ID."),
  }),
  forgetPreview.extend({
    action: z.literal("memory.forget"),
    targets: z.array(adminForgetTarget).min(1).max(100),
  }),
  forgetExecute.extend({ action: z.literal("memory.forget") }),
]);
export const MemoryAdminOutputSchema = z.union([
  z.strictObject({
    status: z.literal("ok"),
    charBudgetUsed: CountSchema,
    truncated: z.boolean(),
    markdown: z.string(),
  }),
  TopicRebuildOutputSchema,
  WorkerForgetOutputSchema,
]);

// Ordinary reads return Markdown TextContent.
export const MemoryReadOutputSchema = z.strictObject({ text: z.string() });
export const MemoryWriteOutputSchema = z.strictObject({
  status: z.literal("stored"),
  stored: z.literal(true),
  ref: memoryRef,
});
export const HttpMemoryReadOutputSchema = z.union([
  MemoryReadOutputSchema,
  MemoryReadOutputSchema.extend({
    readOnly: z.boolean(),
    allowedTools: z.array(
      z.enum([
        "memory_read",
        "memory_write",
        "memory_forget",
        "memory_persona_context",
      ]),
    ),
    allowedActions: z.strictObject({
      read: z.boolean(),
      write: z.boolean(),
      capture: z.boolean(),
      forget: z.boolean(),
      persona: z.boolean(),
    }),
    readScopes: z.array(scopeName),
    writeScopes: z.array(scopeName),
    defaultScope: scopeName.nullable(),
    captureScope: scopeName.nullable(),
    captureEnabled: z.boolean(),
    personaEnabled: z.boolean(),
  }),
]);
const singleMessageResults = [
  MemoryWriteOutputSchema,
  CaptureSkippedSchema,
] as const;
const captureFailure = z.strictObject({
  status: z.literal("failed"),
  error: CoreErrorSchema,
});
export const CaptureTurnOutputSchema = z.strictObject({
  user: z.union(singleMessageResults),
  assistant: z.union([...singleMessageResults, captureFailure]),
});
export const CaptureMemoryWriteOutputSchema = z.union([
  ...singleMessageResults,
  CaptureTurnOutputSchema,
]);
export const PersonaMemoryWriteOutputSchema = z.union([
  MemoryWriteOutputSchema,
  DirectionResultSchema,
]);
export const HttpMemoryWriteOutputSchema = z.union([
  ...singleMessageResults,
  DirectionResultSchema,
  z.strictObject({
    status: z.literal("stored"),
    stored: z.literal(true),
    contextSupplied: z.boolean(),
    captured: z.boolean(),
  }),
]);
export const MemoryForgetOutputSchema = z.union([
  z.strictObject({
    scope: scopeName,
    items: z.array(z.strictObject({ ref: memoryRef, excerpt: ExcerptSchema })),
    notices: z.array(z.string()),
    nextCalls: z
      .array(
        z.strictObject({
          name: z.literal("memory_forget"),
          arguments: execute.required({ scope: true }),
        }),
      )
      .length(1),
  }),
  z.strictObject({ forgotten: z.array(memoryRef) }),
]);
