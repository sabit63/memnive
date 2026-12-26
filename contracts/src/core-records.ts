import { z } from "zod";
import {
  CategorySchema,
  ClaimPositionSchema,
  CoreIdSchema,
  WellFormedUnicodeStringSchema,
} from "./common.js";
import { MemoryDateSchema, MemoryKindSchema } from "./memory-types.js";

export const CountSchema = z.number().int().nonnegative();
export const PeriodSchema = z.strictObject({
  from: MemoryDateSchema.optional(),
  to: MemoryDateSchema.optional(),
});
export const ScopesSchema = z.array(CoreIdSchema);
export const ReadSelectionFields = {
  scopes: ScopesSchema.optional(),
  knownAt: MemoryDateSchema.optional(),
  limit: z.number().int().min(1).max(100).meta({ default: 20 }).optional(),
};
export const FindCursorSchema = z.string().min(1).max(1024);

export function recordIdSchema<K extends z.infer<typeof MemoryKindSchema>>(
  kind: K,
) {
  return z.strictObject({ kind: z.literal(kind), id: CoreIdSchema });
}

const memoryId = recordIdSchema("memory");
const claimId = recordIdSchema("claim");
const topicId = recordIdSchema("topic");
const entityId = recordIdSchema("entity");
const claimRef = claimId.extend({ knownAt: MemoryDateSchema });
export const TopicRefSchema = topicId.extend({ knownAt: MemoryDateSchema });
export const EntityRefSchema = entityId.extend({ knownAt: MemoryDateSchema });

export const RecordRefSchema = z.discriminatedUnion("kind", [
  memoryId,
  claimRef,
  TopicRefSchema,
  EntityRefSchema,
]);
export const RecordTargetSchema = z.union([
  z.strictObject({ ref: RecordRefSchema }),
  memoryId,
  claimId,
  topicId,
  entityId,
]);
export const SourceTargetSchema = z.union([
  z.strictObject({
    ref: z.discriminatedUnion("kind", [claimRef, TopicRefSchema]),
  }),
  claimId,
  topicId,
]);
export const EntityTargetSchema = z.union([
  z.strictObject({ ref: EntityRefSchema }),
  entityId,
]);
export const ForgetTargetSchema = z.union([
  z.strictObject({
    ref: z.discriminatedUnion("kind", [memoryId, claimRef, TopicRefSchema]),
  }),
  memoryId,
  claimId,
  topicId,
]);

export const MemoryTextSchema = WellFormedUnicodeStringSchema.regex(
  // oxlint-disable-next-line eslint/no-control-regex -- Core rejects NUL in text.
  /^[^\x00]+$/u,
);
export const ScopeNameSchema = MemoryTextSchema.regex(/^[\s\S]{1,64}$/u);
export const EnvironmentSchema = z.strictObject({
  name: ScopeNameSchema,
  os: ScopeNameSchema,
});
export const SourceTagSchema = MemoryTextSchema.max(500);
export const MemoryAttributesSchema = z.strictObject({
  environment: EnvironmentSchema.optional(),
  inputId: CoreIdSchema,
  speaker: z.string().optional(),
  occurredAt: MemoryDateSchema.optional(),
  savedAt: MemoryDateSchema,
  savedTimeZone: z.string(),
  sourceTag: z.string().optional(),
});
export const MemoryRecordSchema = z.strictObject({
  scopeId: CoreIdSchema,
  attributes: MemoryAttributesSchema,
  body: z.string(),
});
export const ExcerptSchema = z.strictObject({
  text: z.string(),
  start: CountSchema,
  end: CountSchema,
  total: CountSchema,
  omittedBefore: z.boolean(),
  omittedAfter: z.boolean(),
});
export const EvidenceSpanSchema = z.strictObject({
  inputId: CoreIdSchema,
  startChar: CountSchema,
  endChar: CountSchema,
});

const timeBasis = {
  basis: CountSchema,
  resolvedAt: MemoryDateSchema.optional(),
};
const TimeBoundSchema = z.discriminatedUnion("kind", [
  z.strictObject({ kind: z.literal("unknown") }),
  z.strictObject({ kind: z.literal("unbounded") }),
  z.strictObject({
    kind: z.literal("absolute"),
    value: z.string(),
    ...timeBasis,
  }),
  z.strictObject({
    kind: z.literal("relative"),
    offsetDays: z.number().int(),
    ...timeBasis,
  }),
]);
export const ClaimViewSchema = z.strictObject({
  environment: EnvironmentSchema.optional(),
  id: CoreIdSchema,
  text: z.string(),
  position: ClaimPositionSchema.optional(),
  validFrom: TimeBoundSchema,
  validTo: TimeBoundSchema,
  occurred: z
    .strictObject({ from: TimeBoundSchema, to: TimeBoundSchema })
    .optional(),
  evidence: z.array(EvidenceSpanSchema),
  knownFrom: MemoryDateSchema,
});
export const TopicHeadingSchema = z.strictObject({
  environment: EnvironmentSchema.optional(),
  id: CoreIdSchema,
  title: z.string(),
  category: CategorySchema,
  knownFrom: MemoryDateSchema,
});
export const TopicViewSchema = TopicHeadingSchema.extend({
  claims: z.array(z.strictObject({ claimId: CoreIdSchema, text: z.string() })),
});
export const EntityNameSchema = z.strictObject({
  environment: EnvironmentSchema.optional(),
  id: CoreIdSchema,
  name: z.string(),
});
export const ProfileViewSchema = z.strictObject({
  name: z.string().optional(),
  description: z.string().optional(),
  members: z.array(CoreIdSchema),
});
export const EntityViewSchema = EntityNameSchema.extend({
  description: z.string().optional(),
  claims: z.array(
    z.strictObject({ claimId: CoreIdSchema, isTarget: z.boolean() }),
  ),
  profile: ProfileViewSchema,
  knownFrom: MemoryDateSchema,
});

export const StageSchema = z.enum(["plan", "contents", "entity"]);
export const VectorSubjectSchema = z.enum([
  "memory",
  "claim",
  "entityName",
  "entityDescription",
]);
