import { z } from "zod";
import { CoreIdSchema } from "./common.js";
import { CountSchema } from "./core-records.js";

export const TopicRebuildInputSchema = z.strictObject({
  id: CoreIdSchema,
  scope: CoreIdSchema.optional(),
});
export const TopicRebuildOutputSchema = z.strictObject({
  deletedTopics: CountSchema.nullable(),
});
