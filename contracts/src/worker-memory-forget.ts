import { z } from "zod";
import { CoreIdSchema, HexSha256Schema } from "./common.js";
import { ExcerptSchema, ForgetTargetSchema } from "./core-records.js";
import { MemoryCodeValueSchema, MemoryDateSchema } from "./memory-types.js";

const ids = z.array(CoreIdSchema);
const confirmation = z.strictObject({
  issuedAt: MemoryDateSchema,
  hmac: HexSha256Schema,
});
export const MemoryForgetInputSchema = z.discriminatedUnion("mode", [
  z.strictObject({
    mode: z.literal("preview"),
    scope: CoreIdSchema.optional(),
    targets: z.array(ForgetTargetSchema).min(1).max(100),
  }),
  z.strictObject({
    mode: z.literal("execute"),
    scope: CoreIdSchema,
    ids,
    confirmation,
  }),
]);
export const MemoryForgetOutputSchema = z.discriminatedUnion("mode", [
  z.strictObject({
    mode: z.literal("preview"),
    scope: CoreIdSchema,
    items: z.array(
      z.strictObject({ id: CoreIdSchema, excerpt: ExcerptSchema }),
    ),
    confirmation,
    // Values, not sentences: KNOWLEDGE_REBUILT says that knowledge built from
    // these Memories is deleted and rebuilt, which the preview cannot list.
    notices: z.array(MemoryCodeValueSchema).min(1),
  }),
  z.strictObject({
    mode: z.literal("execute"),
    ids,
  }),
]);
