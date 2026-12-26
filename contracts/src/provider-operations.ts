import { z } from "zod";
import {
  CredentialReferenceSchema,
  EmptyInputSchema,
  HexSha256Schema,
  PageInputV1Schema,
  ProviderObservationSchema,
  RevisionedMutationOutputSchema,
  Rfc3339Schema,
  pageOutputSchema,
} from "./common.js";
import { CountSchema, MemoryTextSchema } from "./core-records.js";

const providerId = z.string().min(1);
const apiKey = z.string().regex(/^[!-~]{1,16384}$/u);
const providerCommon = {
  providerId,
  apiKey: apiKey.optional(),
  credential: CredentialReferenceSchema.optional(),
};
const generationProvider = z.strictObject({
  ...providerCommon,
  kind: z.literal("generation"),
  model: z.enum(["gpt-6-luna", "claude-haiku-5-5"]),
});
const embeddingProvider = z.strictObject({
  ...providerCommon,
  kind: z.literal("http_embedding"),
  endpoint: z.url().regex(/^https?:\/\/[^/?#@\s]+(?:\/[^?#\s]*)?$/u),
  modelId: MemoryTextSchema.max(256),
  timeoutSeconds: z.number().int().min(1).max(1800).optional(),
  // memnive-core HttpEmbedder accepts 1 to 8,192 dimensions.
  dimensions: z.number().int().positive().max(8192),
  maxChars: z.number().int().positive().max(0xffff_ffff),
  textsPerCall: z.number().int().min(1).max(64).meta({ default: 8 }).optional(),
  minSimilarity: z.number().min(0).max(1).meta({ default: 0.78 }).optional(),
  entityMinSimilarity: z
    .number()
    .min(0)
    .max(1)
    .meta({ default: 0.8 })
    .optional(),
});
const updateKey = { apiKey: apiKey.nullable().optional() };
const generationUpdate = generationProvider.extend(updateKey);
const embeddingUpdate = embeddingProvider.extend(updateKey);
// A probe can inherit or clear a saved key, but does not write a revision.
const updateRevision = { expectedConfigRevision: CountSchema.optional() };
const providerConfiguration = z.discriminatedUnion("kind", [
  generationUpdate.omit({ providerId: true }),
  embeddingUpdate.omit({ providerId: true }).partial({ dimensions: true }),
]);
const providerSummaryFields = {
  observation: ProviderObservationSchema.optional(),
  state: z.enum(["ready", "degraded", "disabled"]),
  createdAt: Rfc3339Schema,
};
const privateFields = { credential: true, apiKey: true } as const;
const ProviderSummarySchema = z.discriminatedUnion("kind", [
  generationProvider.omit(privateFields).extend(providerSummaryFields),
  embeddingProvider.omit(privateFields).extend(providerSummaryFields),
]);
const credentialFields = {
  credential: CredentialReferenceSchema,
  credentialState: z.enum(["available", "missing"]),
};
const providerSelection = {
  generation: providerId.nullable(),
  vector: providerId.nullable(),
};
const ProviderSelectionSchema = z.strictObject(providerSelection);
const selectionRequest = {
  ...providerSelection,
  expectedConfigRevision: CountSchema,
};
const ProviderSelectInputSchema = z.discriminatedUnion("mode", [
  z.strictObject({ mode: z.literal("preview"), ...selectionRequest }),
  z.strictObject({
    mode: z.literal("apply"),
    ...selectionRequest,
    confirmedPlanHash: HexSha256Schema,
  }),
]);
const ProviderSelectOutputSchema = z.strictObject({
  status: z.enum(["planned", "applied", "already_selected"]),
  previous: ProviderSelectionSchema,
  selection: ProviderSelectionSchema,
  configRevision: CountSchema,
  previewPlanHash: HexSha256Schema,
});
const ProviderIdInputSchema = z.strictObject({ providerId });

export const providerOperations = {
  "admin.provider.list": {
    input: PageInputV1Schema,
    output: pageOutputSchema(ProviderSummarySchema).extend({
      selection: ProviderSelectionSchema,
    }),
  },
  "admin.provider.add": {
    input: z.discriminatedUnion("kind", [
      generationProvider,
      embeddingProvider,
    ]),
    output: ProviderSummarySchema,
  },
  "admin.provider.select": {
    input: ProviderSelectInputSchema,
    output: ProviderSelectOutputSchema,
  },
  "admin.provider.update": {
    input: z.discriminatedUnion("kind", [
      generationUpdate.extend(updateRevision),
      embeddingUpdate.extend(updateRevision),
    ]),
    output: z.strictObject({
      provider: ProviderSummarySchema,
      // The one this update leaves, for the next change.
      configRevision: CountSchema,
    }),
  },
  "admin.provider.test": {
    input: ProviderIdInputSchema.extend({
      configuration: providerConfiguration.optional(),
    }),
    output: z.strictObject({
      providerId,
      status: z.enum(["passed", "failed"]),
      dimensions: embeddingProvider.shape.dimensions.optional(),
      diagnostic: z
        .strictObject({
          code: ProviderObservationSchema.shape.failureCode.unwrap(),
          providerKind: z.enum(["generation", "http_embedding"]).optional(),
        })
        .optional(),
    }),
  },
  "admin.provider.remove": {
    input: ProviderIdInputSchema,
    output: RevisionedMutationOutputSchema,
  },
  "admin.provider.credential.check": {
    input: CredentialReferenceSchema,
    output: z.strictObject({
      state: credentialFields.credentialState,
    }),
  },
  "admin.provider.credentials": {
    input: EmptyInputSchema,
    output: z.strictObject({
      generationModels: z.array(
        z.strictObject({
          model: generationProvider.shape.model,
          endpoint: embeddingProvider.shape.endpoint,
          ...credentialFields,
        }),
      ),
      providers: z.array(
        z.strictObject({
          providerId,
          credential: CredentialReferenceSchema.optional(),
          credentialState: z.enum(["saved", "available", "missing"]),
        }),
      ),
    }),
  },
} as const;
