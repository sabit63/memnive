import { z } from "zod";
import {
  ConversationIdSchema,
  CoreIdSchema,
  HexSha256Schema,
  SpeakerSchema,
} from "./common.js";
import { MemoryTextSchema, SourceTagSchema } from "./core-records.js";
import { MemoryDateSchema } from "./memory-types.js";

export const MemoryRememberInputSchema = z.strictObject({
  scope: CoreIdSchema.optional(),
  conversationId: ConversationIdSchema.optional(),
  retryKey: HexSha256Schema.optional(),
  body: MemoryTextSchema.max(1_048_576),
  occurredAt: MemoryDateSchema.optional(),
  speaker: SpeakerSchema.optional(),
  sourceTag: SourceTagSchema.optional(),
});
export const MemoryRememberOutputSchema = z.strictObject({ id: CoreIdSchema });

export const CaptureSpeakerSchema = z.enum(["user", "assistant"]);
export const CaptureSkippedSchema = z.strictObject({
  status: z.literal("skipped"),
  stored: z.literal(false),
  reason: z.enum(["captureScopeUnset", "captureOff", "alreadyCaptured"]),
});

// The adapter prepares the masked message and keyed digests before Worker IPC.
export const MemoryCaptureInputSchema = z.strictObject({
  sourceTag: z
    .string()
    .regex(
      /^(?!(?:codex|claude-code|agy|gemini|mcp-http)$)[a-z0-9][a-z0-9._-]{0,63}$/u,
    )
    .optional(),
  session: HexSha256Schema,
  event: HexSha256Schema,
  speaker: CaptureSpeakerSchema,
  body: MemoryTextSchema.max(1_048_576),
  occurredAt: MemoryDateSchema.optional(),
});
export const MemoryCaptureOutputSchema = z.union([
  MemoryRememberOutputSchema,
  CaptureSkippedSchema,
]);
