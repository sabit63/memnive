import { z } from "zod";
import {
  CoreIdSchema,
  PersonaIdSchema,
  PersonaGenerationSchema,
  WellFormedUnicodeStringSchema,
} from "./common.js";
import { CountSchema } from "./core-records.js";
import { MemoryDateSchema } from "./memory-types.js";

export const PersonaBindingSchema = z.strictObject({
  personaId: PersonaIdSchema,
});
const cursor = z.string().min(1);
const page = PersonaBindingSchema.extend({ cursor: cursor.optional() });
const scope = z.enum(["global", "partner"]);
const rigidity = z.enum(["hard_boundary", "core_value", "preference"]);
const level = z.enum(["very_low", "low", "neutral", "high", "very_high"]);
const beliefId = CountSchema.positive();
const totals = z.strictObject({ traces: CountSchema, sessions: CountSchema });
const belief = z.strictObject({
  beliefId,
  statement: z.string(),
  status: z.enum(["hypothesis", "active", "contested", "archived"]),
  seed: z.boolean(),
  revisable: z.boolean(),
  scope,
  createdAt: MemoryDateSchema,
  replaces: beliefId.nullable(),
  support: totals,
  counter: totals,
});
export const BeliefSummarySchema = belief.pick({
  beliefId: true,
  statement: true,
  status: true,
  scope: true,
});
const memory = z.strictObject({
  inputId: CoreIdSchema,
  occurredAt: MemoryDateSchema.nullable(),
  text: z.string(),
  scope: scope.optional(),
});
const preview = memory.extend({ truncated: z.boolean() });
const message = preview
  .omit({ scope: true })
  .extend({ occurredAt: MemoryDateSchema });
const reply = message.extend({ contextSupplied: z.boolean() });
// Capture uses a session digest, not the Core conversation UUID.
const conversationId = z.string().min(1);
const change = z.discriminatedUnion("kind", [
  z.strictObject({
    kind: z.enum([
      "created",
      "linked",
      "archived",
      "consolidated",
      "recognized",
      "deleteBelief",
      "removeSupport",
      "removeCounter",
      "removeReplacement",
      "removeException",
    ]),
    beliefId,
    links: CountSchema.optional(),
    replaces: beliefId.optional(),
    sources: z.array(beliefId).optional(),
    exceptionOf: beliefId.optional(),
  }),
  z.strictObject({
    kind: z.enum(["valueLinked", "removeValueEvidence", "resetValue"]),
    valueId: z.string(),
    links: CountSchema.optional(),
  }),
]);
export const DirectionStatementSchema = WellFormedUnicodeStringSchema.and(
  // oxlint-disable-next-line eslint/no-control-regex -- Core rejects NUL and counts Unicode scalars.
  z.string().regex(/^[^\x00]{1,2000}$/u),
).and(z.string().regex(/\S/u));

export const directionVersion = {
  expectedStateVersion: CountSchema,
  expectedPersonaGeneration: PersonaGenerationSchema,
};
export const DirectionUpdateSchema = z.union([
  z.strictObject({
    ...directionVersion,
    action: z.literal("set"),
    statement: DirectionStatementSchema,
  }),
  z.strictObject({ ...directionVersion, action: z.enum(["clear", "reset"]) }),
]);
export const DirectionSchema = z.strictObject({
  stateVersion: CountSchema,
  personaGeneration: PersonaGenerationSchema,
  statement: DirectionStatementSchema.nullable(),
  source: z.enum(["seed", "override", "cleared"]),
  revision: CountSchema,
  updatedAt: MemoryDateSchema.nullable(),
});
export const DirectionResultSchema = DirectionSchema.extend({
  changed: z.boolean(),
});

const event = z.discriminatedUnion("kind", [
  z.strictObject({
    version: CountSchema,
    createdAt: MemoryDateSchema,
    kind: z.literal("direction"),
    action: z.enum(["set", "clear", "reset"]),
    revision: CountSchema,
  }),
  z.strictObject({
    version: CountSchema,
    createdAt: MemoryDateSchema,
    kind: z.enum(["proposal", "forget", "consolidation", "admin"]),
    changes: z.array(change),
    counts: z.strictObject({
      reviewed: CountSchema.optional(),
      inputs: CountSchema.optional(),
      traces: CountSchema.optional(),
      beliefs: CountSchema.optional(),
      links: CountSchema.optional(),
      replacements: CountSchema.optional(),
      exceptions: CountSchema.optional(),
    }),
  }),
]);

export const personaReads = {
  "admin.persona.seed": {
    input: PersonaBindingSchema,
    output: PersonaBindingSchema.extend({
      backgroundCount: CountSchema,
      seed: z.strictObject({
        name: z.string(),
        profile: z.string(),
        learning_direction: DirectionStatementSchema.nullish(),
        beliefs: z.array(z.string()),
        revisable_beliefs: z.array(z.string()),
        traits: z.array(
          z.strictObject({
            id: z.string(),
            label: z.string(),
            description: z.string(),
            baseline: z.number(),
          }),
        ),
        values: z.array(
          z.strictObject({
            id: z.string(),
            statement: z.string(),
            rigidity,
            priority: z.number(),
          }),
        ),
        value_shift_steps: CountSchema,
        voice: z.unknown(),
      }),
    }),
  },
  "admin.persona.conversations": {
    input: page,
    output: PersonaBindingSchema.extend({
      conversations: z.array(
        z.strictObject({
          conversationId,
          turns: z.array(z.strictObject({ utterance: message, reply })).min(1),
        }),
      ),
      nextCursor: cursor.nullable(),
    }),
  },
  "admin.persona.memories": {
    input: page.extend({ kind: z.enum(["notes", "background"]) }),
    output: PersonaBindingSchema.extend({
      items: z.array(preview),
      nextCursor: cursor.nullable(),
    }),
  },
  "admin.persona.memory": {
    input: PersonaBindingSchema.extend({ inputId: CoreIdSchema }),
    output: PersonaBindingSchema.extend({ item: memory.nullable() }),
  },
  "admin.persona.state": {
    input: PersonaBindingSchema,
    output: PersonaBindingSchema.extend({
      beliefs: z.array(belief),
      values: z.array(
        z.strictObject({
          valueId: z.string(),
          statement: z.string(),
          rigidity,
          seedLevel: level,
          level,
          upUnits: CountSchema,
          downUnits: CountSchema,
        }),
      ),
    }),
  },
  "admin.persona.evidence": {
    input: page.extend({ beliefId }),
    output: PersonaBindingSchema.extend({
      beliefId,
      nextCursor: cursor.nullable(),
      items: z.array(
        z.strictObject({
          links: z.array(
            z.strictObject({
              beliefId,
              stance: z.enum(["support", "counter"]),
              origin: z.boolean(),
            }),
          ),
          conversationId,
          utterance: message,
          reply: reply.nullable(),
        }),
      ),
    }),
  },
  "admin.persona.history": {
    input: PersonaBindingSchema.extend({
      cursor: CountSchema.positive().optional(),
    }),
    output: PersonaBindingSchema.extend({
      events: z.array(event),
      nextCursor: CountSchema.nullable(),
    }),
  },
} as const;
