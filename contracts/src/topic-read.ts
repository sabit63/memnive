import { z } from "zod";
import { CategorySchema, CoreIdSchema } from "./common.js";
import {
  EnvironmentSchema,
  ExcerptSchema,
  FindCursorSchema,
  MemoryTextSchema,
  PeriodSchema,
  ReadSelectionFields,
  TopicRefSchema,
  recordIdSchema,
} from "./core-records.js";
import { MemoryDateSchema } from "./memory-types.js";

export const TopicListInputSchema = z.strictObject({
  ...ReadSelectionFields,
  words: MemoryTextSchema.optional(),
  period: PeriodSchema.optional(),
  cursor: FindCursorSchema.optional(),
});
const topic = recordIdSchema("topic");
export const TopicListItemSchema = z.strictObject({
  at: MemoryDateSchema,
  scopeId: CoreIdSchema,
  ref: TopicRefSchema,
  record: topic.extend({
    category: CategorySchema,
    environment: EnvironmentSchema.optional(),
  }),
  excerpt: ExcerptSchema,
});
export const TopicListOutputSchema = z.strictObject({
  items: z.array(TopicListItemSchema).max(100),
  knownAt: MemoryDateSchema,
  nextCursor: FindCursorSchema.optional(),
});

export type TopicListInput = z.infer<typeof TopicListInputSchema>;
export type TopicListItem = z.infer<typeof TopicListItemSchema>;
export type TopicListOutput = z.infer<typeof TopicListOutputSchema>;
