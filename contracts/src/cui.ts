import { z } from "zod";
import { CoreErrorSchema, PublicIdSchema } from "./common.js";
import {
  CaptureTurnOutputSchema,
  HttpMemoryReadOutputSchema,
  PersonaContextOutputSchema,
  HttpMemoryWriteOutputSchema,
  MemoryForgetOutputSchema,
} from "./mcp-memory.js";

const toolSchema = z.record(z.string(), z.unknown());
const tool = z.strictObject({
  name: z.enum([
    "memory_read",
    "memory_write",
    "memory_forget",
    "memory_persona_context",
  ]),
  description: z.string().min(1),
  inputSchema: toolSchema,
  outputSchema: toolSchema.optional(),
  annotations: z.strictObject({
    readOnlyHint: z.boolean(),
    destructiveHint: z.boolean(),
    idempotentHint: z.boolean(),
    openWorldHint: z.boolean(),
  }),
});

const failure = z.strictObject({
  ok: z.literal(false),
  error: CoreErrorSchema.extend({ requestId: PublicIdSchema.optional() }),
});

export const ToolsListSchema = z.discriminatedUnion("ok", [
  z.strictObject({ ok: z.literal(true), tools: z.array(tool) }),
  failure,
]);

export const ToolCallSchema = z.discriminatedUnion("ok", [
  z.strictObject({
    ok: z.literal(true),
    text: z.string(),
    structuredContent: z
      .union([
        HttpMemoryReadOutputSchema,
        PersonaContextOutputSchema,
        CaptureTurnOutputSchema,
        HttpMemoryWriteOutputSchema,
        MemoryForgetOutputSchema,
      ])
      .optional(),
  }),
  failure,
]);
