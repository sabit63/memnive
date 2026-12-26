import { z } from "zod";
import { CoreIdSchema, HexSha256Schema, Rfc3339Schema } from "./common.js";
import { CountSchema } from "./core-records.js";

const root = z.string().min(1).max(4096);
const reason = z.enum([
  "RECORD_INVALID",
  "RECORD_EMPTY_AFTER_REDACTION",
  "RECORD_UNSUPPORTED",
  "TIMESTAMP_INVALID",
  "TURN_INVALID",
  "TURN_INCOMPLETE",
  "AFTER_CAPTURE_START",
  "FORGET_TURN",
  "CHILD_TASK",
  "LAUNCH_DIRECTORY_UNKNOWN",
  "FILE_INVALID",
  "SOURCE_UNSAFE",
  "SOURCE_MISSING",
  "SETTINGS_UNAVAILABLE",
  "SOURCE_CHANGED",
  "SOURCE_BUSY",
  "TRANSCRIPT_UNAVAILABLE",
  "CONVERSATION_TOO_LARGE",
  "EVENT_FRAME_TOO_LARGE",
  "READER_FAILED",
  "DB_FAILED",
  "SCOPE_DENIED",
  "CONFLICT",
  "CANCELLED",
]);
const issues = z.partialRecord(reason, CountSchema);
const source = z.enum(["codex", "claude-code", "agy"]);
const codex = z.literal("codex");
const claude = z.literal("claude-code");
const agy = z.literal("agy");
const version = z.literal(3);
const input = {
  version,
  directory: z
    .string()
    .regex(/^(?:\/|[A-Za-z]:[\\/]|\\\\)/u)
    .optional(),
  sources: z
    .union([
      z.tuple([source]),
      z.tuple([codex, z.union([claude, agy])]),
      z.tuple([claude, z.union([codex, agy])]),
      z.tuple([agy, z.union([codex, claude])]),
      z.tuple([codex, claude, agy]),
      z.tuple([codex, agy, claude]),
      z.tuple([claude, codex, agy]),
      z.tuple([claude, agy, codex]),
      z.tuple([agy, codex, claude]),
      z.tuple([agy, claude, codex]),
    ])
    .optional(),
  roots: z
    .strictObject({
      codex: root.optional(),
      "claude-code": root.optional(),
      agy: root.optional(),
    })
    .optional(),
};
const sources = z.array(z.strictObject({ source, found: z.boolean(), issues }));
const group = z.strictObject({
  key: HexSha256Schema,
  source,
  sessions: CountSchema.min(1),
  firstAt: Rfc3339Schema,
  lastAt: Rfc3339Schema,
});
export const historyOperationSchemas = {
  "admin.history.scan": {
    input: z.strictObject(input),
    output: z.strictObject({
      version,
      configRevision: CountSchema,
      scopes: z.array(
        z.strictObject({
          scopeId: CoreIdSchema,
          generation: z.boolean(),
          embedding: z.boolean(),
        }),
      ),
      sources,
      rows: z.array(
        z.strictObject({
          directory: z.string().min(1),
          suggestion: z.strictObject({
            scopeId: CoreIdSchema.nullable(),
            reason: z.enum([
              "init",
              "projectPath",
              "disabled",
              "none",
              "mixed",
            ]),
          }),
          groups: z.array(group).min(1),
        }),
      ),
    }),
  },
  "admin.history.import": {
    input: z.strictObject({
      ...input,
      mappings: z.record(HexSha256Schema, CoreIdSchema.nullable()),
      expectedConfigRevision: CountSchema,
    }),
    output: z.strictObject({
      version,
      scopes: z.array(
        z.strictObject({
          scopeId: CoreIdSchema,
          saved: CountSchema,
          duplicates: CountSchema,
          conflicts: CountSchema,
          invalid: CountSchema,
        }),
      ),
      sources,
    }),
  },
} as const;
