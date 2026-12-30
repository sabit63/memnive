import { z } from "zod";
import { CoreIdSchema, PersonaIdSchema } from "./common.js";

const permission = z.boolean().meta({ default: false }).optional();

export const MemniveConfigV1Schema = z.strictObject({
  schemaVersion: z.literal(1),
  queryVectorCache: z.boolean().meta({ default: true }).optional(),
  personaFullContextInterval: z
    .number()
    .int()
    .nonnegative()
    .max(4_294_967_295)
    .meta({
      default: 0,
      description:
        "Repeat full persona context every N turns. Zero disables periodic refresh. One sends full context every turn.",
    })
    .optional(),
  waitHours: z
    .number()
    .int()
    .nonnegative()
    .meta({
      default: 1,
      description:
        "Quiet period in hours before knowledge extraction or persona learning. For extraction it starts at the last pending Memory save in the conversation.",
    })
    .optional(),
  generationConcurrency: z
    .number()
    .int()
    .min(1)
    .max(8)
    .meta({
      default: 4,
      description:
        "Maximum concurrent generation calls shared by knowledge extraction, entity judgments and persona learning.",
    })
    .optional(),
  personaId: PersonaIdSchema.optional(),
  personaLearning: z.record(PersonaIdSchema, z.boolean()).optional(),
  personaEmbedding: z.record(PersonaIdSchema, z.boolean()).optional(),
  personaWorkBoundary: z.record(PersonaIdSchema, z.boolean()).optional(),
  scopePermissions: z
    .record(
      CoreIdSchema,
      z.strictObject({
        logOf: CoreIdSchema.optional(),
        allowCapture: permission,
        allowGeneration: permission,
        allowEmbedding: permission,
      }),
    )
    .optional(),
  // Provider IDs selected for generation and Vector; null means none.
  providerSelection: z
    .strictObject({
      generation: z.string().min(1).nullable(),
      vector: z.string().min(1).nullable(),
    })
    .optional(),
  revision: z.number().int().nonnegative(),
});
