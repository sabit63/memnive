import { z } from "zod";
import {
  adminOperationSchemas,
  PersonaContextMetricsSchema,
  DataMemoryRowSchema,
  DataEnvironmentRowSchema,
} from "./admin-operations.js";
import {
  DirectionSchema,
  DirectionUpdateSchema,
  DirectionResultSchema,
} from "./persona-reads.js";
import * as common from "./common.js";
import * as cui from "./cui.js";
import * as dashboard from "./dashboard.js";
import * as core from "./core-operations.js";
import * as maintenance from "./topic-rebuild.js";
import * as mcpMemory from "./mcp-memory.js";
import * as writes from "./memory-write.js";
import * as forget from "./worker-memory-forget.js";
import * as profiles from "./profile-read.js";
import * as session from "./session.js";
import {
  MemoryContextInputSchema,
  MemoryContextOutputSchema,
  MemoryRecentInputSchema,
  MemoryRecentOutputSchema,
  MemoryRememberedInputSchema,
  MemoryRememberedOutputSchema,
  MemoryConversationsInputSchema,
  MemoryConversationsOutputSchema,
  MemoryFindInputSchema,
  MemoryFindOutputSchema,
  MemorySearchInputSchema,
  MemorySearchOutputSchema,
  MemoryGetInputSchema,
  MemoryGetOutputSchema,
  MemorySourcesInputSchema,
  MemorySourcesOutputSchema,
  MemoryExportInputSchema,
  MemoryExportOutputSchema,
  MemoryRelatedInputSchema,
  MemoryRelatedOutputSchema,
} from "./worker-memory-read.js";
import { TopicListInputSchema, TopicListOutputSchema } from "./topic-read.js";

function operation(
  operationId: string,
  inputSchema: z.ZodType,
  outputSchema: z.ZodType,
) {
  return { kind: "operation" as const, operationId, inputSchema, outputSchema };
}

// Like memory.capture, only keyed identities and masked text cross IPC.
const httpTurn = {
  session: common.HexSha256Schema,
  turn: common.HexSha256Schema,
};
const operations = [
  operation("persona.direction.show", z.strictObject({}), DirectionSchema),
  operation(
    "persona.direction.update",
    DirectionUpdateSchema,
    DirectionResultSchema,
  ),
  operation(
    "persona.http-context",
    z.strictObject({
      ...httpTurn,
      contextMode: mcpMemory.PersonaContextModeSchema,
      query: writes.MemoryCaptureInputSchema.shape.body,
    }),
    mcpMemory.PersonaContextOutputSchema,
  ),
  operation(
    "persona.http-turn",
    z.strictObject({
      ...httpTurn,
      sourceTag: writes.MemoryCaptureInputSchema.shape.sourceTag,
      fingerprint: common.HexSha256Schema,
      prompt: writes.MemoryCaptureInputSchema.shape.body,
      reply: writes.MemoryCaptureInputSchema.shape.body,
      contextTicket: z.string().max(512).optional(),
      occurredAt: writes.MemoryCaptureInputSchema.shape.occurredAt,
    }),
    z.strictObject({ contextSupplied: z.boolean(), captured: z.boolean() }),
  ),
  operation(
    "memory.capture",
    writes.MemoryCaptureInputSchema,
    writes.MemoryCaptureOutputSchema,
  ),
  operation(
    "memory.forget",
    forget.MemoryForgetInputSchema,
    forget.MemoryForgetOutputSchema,
  ),
  operation(
    "memory.remember",
    writes.MemoryRememberInputSchema,
    writes.MemoryRememberOutputSchema,
  ),
  operation(
    "persona.context",
    z.strictObject({
      turnKey: z.string().regex(/^[0-9a-f]{64}$/),
      remote: z
        .strictObject({
          attempt: z.uuid(),
          query: z.string().max(2048),
        })
        .optional(),
    }),
    z.strictObject({
      context: z.string().nullable(),
      metrics: PersonaContextMetricsSchema.optional(),
      ticket: z.uuid().optional(),
    }),
  ),
  operation(
    "session.get",
    session.SessionGetInputSchema,
    session.SessionGetOutputSchema,
  ),
  operation(
    "profile.list",
    profiles.ProfileListInputSchema,
    profiles.ProfileListOutputSchema,
  ),
  operation(
    "profile.history",
    profiles.ProfileHistoryInputSchema,
    profiles.ProfileHistoryOutputSchema,
  ),
  operation("topic.list", TopicListInputSchema, TopicListOutputSchema),
  operation(
    "memory.context",
    MemoryContextInputSchema,
    MemoryContextOutputSchema,
  ),
  operation("memory.recent", MemoryRecentInputSchema, MemoryRecentOutputSchema),
  operation(
    "memory.remembered",
    MemoryRememberedInputSchema,
    MemoryRememberedOutputSchema,
  ),
  operation(
    "memory.conversations",
    MemoryConversationsInputSchema,
    MemoryConversationsOutputSchema,
  ),
  operation("memory.find", MemoryFindInputSchema, MemoryFindOutputSchema),
  operation(
    "memory.related",
    MemoryRelatedInputSchema,
    MemoryRelatedOutputSchema,
  ),
  operation("memory.search", MemorySearchInputSchema, MemorySearchOutputSchema),
  operation("memory.get", MemoryGetInputSchema, MemoryGetOutputSchema),
  operation(
    "memory.sources",
    MemorySourcesInputSchema,
    MemorySourcesOutputSchema,
  ),
  operation("memory.export", MemoryExportInputSchema, MemoryExportOutputSchema),
  ...Object.entries(adminOperationSchemas).map(([id, schemas]) =>
    operation(id, schemas.input, schemas.output),
  ),
  operation(
    "topic.rebuild",
    maintenance.TopicRebuildInputSchema,
    maintenance.TopicRebuildOutputSchema,
  ),
  operation(
    "system.hello",
    core.SystemHelloInputSchema,
    core.SystemHelloOutputSchema,
  ),
  operation(
    "system.status",
    core.SystemStatusInputSchema,
    core.SystemStatusOutputSchema,
  ),
  operation(
    "system.diagnose",
    core.SystemDiagnoseInputSchema,
    core.SystemDiagnoseOutputSchema,
  ),
  operation(
    "system.work",
    core.SystemWorkInputSchema,
    core.SystemWorkOutputSchema,
  ),
];

const schemas = {
  "admin.data.environment-row": DataEnvironmentRowSchema,
  "admin.data.memory-row": DataMemoryRowSchema,
  "dashboard.read-request": dashboard.DashboardReadRequestV1Schema,
  "dashboard.admin-request": dashboard.DashboardAdminRequestV1Schema,
  "dashboard.system-request": dashboard.DashboardSystemRequestV1Schema,
  "dashboard.stage-id": dashboard.DashboardStageIdSchema,
  "dashboard.version": dashboard.DashboardVersionV1Schema,
  "dashboard.remote-request": dashboard.DashboardRemoteRequestV1Schema,
  "dashboard.remote-state": dashboard.DashboardRemoteStateV1Schema,
  "dashboard.session": dashboard.DashboardSessionV1Schema,
  "dashboard.response": dashboard.DashboardResponseV1Schema,
  "dashboard.admin-response": dashboard.DashboardAdminResponseV1Schema,
  "dashboard.error": dashboard.DashboardErrorV1Schema,
  "dashboard.worker-code": dashboard.DashboardWorkerCodeSchema,
  "common.core-error": common.CoreErrorSchema,
  "common.core-result": common.CoreResultSchema,
  "cui.tools-list": cui.ToolsListSchema,
  "cui.tool-call": cui.ToolCallSchema,
  "ipc.error-response": core.IpcErrorResponseSchema,
};

export const contractRegistry = [
  ...[
    ["memory-read", mcpMemory.MemoryReadInputSchema],
    ["memory-write", mcpMemory.MemoryWriteInputSchema],
    ["memory-forget", mcpMemory.MemoryForgetInputSchema],
    ["memory-admin", mcpMemory.MemoryAdminInputSchema],
  ].map(([name, schema]) => ({
    ...operation(
      `mcp.${name as string}`,
      schema as z.ZodType,
      name === "memory-read"
        ? mcpMemory.MemoryReadOutputSchema
        : name === "memory-write"
          ? mcpMemory.MemoryWriteOutputSchema
          : name === "memory-forget"
            ? mcpMemory.MemoryForgetOutputSchema
            : mcpMemory.MemoryAdminOutputSchema,
    ),
  })),
  operation(
    "mcp.memory-read-persona",
    mcpMemory.PersonaMemoryReadInputSchema,
    mcpMemory.MemoryReadOutputSchema,
  ),
  operation(
    "mcp.memory-write-persona",
    mcpMemory.PersonaMemoryWriteInputSchema,
    mcpMemory.PersonaMemoryWriteOutputSchema,
  ),
  operation(
    "mcp.memory-read-http",
    mcpMemory.HttpMemoryReadInputSchema,
    mcpMemory.HttpMemoryReadOutputSchema,
  ),
  operation(
    "mcp.memory-persona-context",
    mcpMemory.MemoryPersonaContextInputSchema,
    mcpMemory.PersonaContextOutputSchema,
  ),
  operation(
    "mcp.memory-write-capture",
    mcpMemory.CaptureMemoryWriteInputSchema,
    mcpMemory.CaptureMemoryWriteOutputSchema,
  ),
  operation(
    "mcp.memory-write-http",
    mcpMemory.HttpMemoryWriteInputSchema,
    mcpMemory.HttpMemoryWriteOutputSchema,
  ),
  ...operations,
  ...Object.entries(schemas).map(([contractId, schema]) => ({
    kind: "standalone" as const,
    contractId,
    schema,
  })),
].map((entry) => {
  const id = entry.kind === "operation" ? entry.operationId : entry.contractId;
  const [group, ...parts] = id.split(".");
  const family = group === "admin" ? `admin-${parts.shift()}` : group!;
  return {
    ...entry,
    family: id === "system.hello" ? "ipc" : family,
    slug: id === "system.hello" ? "system-hello" : parts.join("-"),
  };
});
