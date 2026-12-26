import { z } from "zod";
import { Rfc3339Schema, SafeDetailValueSchema } from "./common.js";

export const MemoryKindSchema = z.enum(["memory", "claim", "topic", "entity"]);
export const MemoryDateSchema = Rfc3339Schema.and(
  z.iso.datetime({ offset: true }),
);
export const MemoryCodeValueSchema = z.strictObject({
  code: z.string().regex(/^[A-Z][A-Z0-9_]*$/u),
  values: z.record(z.string(), SafeDetailValueSchema),
});
export type MemoryKind = z.infer<typeof MemoryKindSchema>;
export type MemoryCodeValue = z.infer<typeof MemoryCodeValueSchema>;
