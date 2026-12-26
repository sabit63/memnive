import { z } from "zod";
import { CoreIdSchema } from "./common.js";
import { ScopeNameSchema } from "./core-records.js";
import { MemoryCodeValueSchema } from "./memory-types.js";

const scope = z.strictObject({
  id: CoreIdSchema,
  name: ScopeNameSchema,
});
export const SessionGetInputSchema = z.strictObject({
  workOnly: z.literal(true).optional(),
});
export const SessionGetOutputSchema = z.strictObject({
  readScopes: z.array(scope),
  writeScopes: z.array(scope),
  writeScope: scope.optional(),
  captureScope: scope.optional(),
  personaConversation: scope.optional(),
  capture: z.boolean(),
  readOnly: z.boolean(),
  diagnostics: z.array(MemoryCodeValueSchema),
});
