import { z } from "zod";

import { HexSha256Schema, PublicIdSchema } from "./common.js";

export const IntegrationComponentSchema = z.enum([
  "mcp",
  "hook",
  "instructions",
  "permissions",
  "skills",
]);

export const IntegrationChangeV1Schema = z.strictObject({
  component: IntegrationComponentSchema,
  action: z.enum(["create", "update", "remove"]),
  locator: z.string().min(1),
  expectedContentSha256: HexSha256Schema.optional(),
  replacementContentSha256: HexSha256Schema.optional(),
});

export const IntegrationChangePlanV1Schema = z.strictObject({
  schemaVersion: z.literal(1),
  integrationId: PublicIdSchema,
  adapterId: z.string().min(1),
  changes: z.array(IntegrationChangeV1Schema),
});
