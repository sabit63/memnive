import { z } from "zod";
import { CoreIdSchema } from "./common.js";
import {
  ClaimViewSchema,
  CountSchema,
  EntityNameSchema,
  EnvironmentSchema,
  EntityRefSchema,
  EntityTargetSchema,
  FindCursorSchema,
  MemoryTextSchema,
  ReadSelectionFields,
  TopicHeadingSchema,
} from "./core-records.js";
import { MemoryDateSchema } from "./memory-types.js";

export const ProfileListInputSchema = z.strictObject({
  ...ReadSelectionFields,
  words: MemoryTextSchema.optional(),
  cursor: FindCursorSchema.optional(),
});

export const ProfileListOutputSchema = z.strictObject({
  items: z
    .array(
      z.strictObject({
        scopeId: CoreIdSchema,
        // The Entity to pass to profile.history.
        ref: EntityRefSchema,
        environment: EnvironmentSchema.optional(),
        entityName: z.string(),
        name: z.string().optional(),
        entities: CountSchema,
        at: MemoryDateSchema,
      }),
    )
    .max(100),
  knownAt: MemoryDateSchema,
  nextCursor: FindCursorSchema.optional(),
});

export const ProfileHistoryInputSchema = z.strictObject({
  ...ReadSelectionFields,
  entity: EntityTargetSchema.optional(),
  cursor: FindCursorSchema.optional(),
});

const period = z.strictObject({
  knownFrom: MemoryDateSchema,
  knownTo: MemoryDateSchema.optional(),
});
const present = z.array(period).min(1);

export const ProfileHistoryOutputSchema = z.strictObject({
  knownAt: MemoryDateSchema,
  // null when the Entity is not visible in the readable Scopes, or when
  // there is no profile to default to.
  profile: z
    .strictObject({
      scopeId: CoreIdSchema,
      // The Entity that centered the read: the given one, or the first hit
      // of profile.list when entity was omitted.
      ref: EntityRefSchema,
      names: z.array(z.strictObject({ name: z.string(), period })),
      entities: z
        .array(
          z.strictObject({
            entity: EntityNameSchema.extend({
              description: z.string().optional(),
              knownFrom: MemoryDateSchema,
            }),
            claims: z.array(
              z.strictObject({ claimId: CoreIdSchema, isTarget: z.boolean() }),
            ),
            present,
          }),
        )
        .max(100),
      claims: z.array(
        z.strictObject({
          claim: ClaimViewSchema,
          others: z.array(
            EntityNameSchema.extend({ profileName: z.string().optional() }),
          ),
          present,
        }),
      ),
      topics: z.array(
        z.strictObject({
          topic: TopicHeadingSchema.extend({ claims: z.array(CoreIdSchema) }),
          present,
        }),
      ),
      nextCursor: FindCursorSchema.optional(),
    })
    .nullable(),
});

export type ProfileListInput = z.infer<typeof ProfileListInputSchema>;
export type ProfileListOutput = z.infer<typeof ProfileListOutputSchema>;
export type ProfileHistoryInput = z.infer<typeof ProfileHistoryInputSchema>;
export type ProfileHistoryOutput = z.infer<typeof ProfileHistoryOutputSchema>;
