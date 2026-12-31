import { z } from "zod";
import * as memory from "./worker-memory-read.js";
import * as profile from "./profile-read.js";
import * as topic from "./topic-read.js";

import {
  CoreIdSchema,
  CoreReasonCodeSchema,
  HexSha256Schema,
  ProviderFailureCodeSchema,
} from "./common.js";

const SafeIntegerSchema = z.number().int().min(0).max(Number.MAX_SAFE_INTEGER);
const Sha256Schema = HexSha256Schema.length(64);

export const DashboardStageIdSchema = z
  .string()
  .length(36)
  .regex(
    /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/u,
  );

// Operation inputs/results are deliberately opaque here: their Worker contracts
// own validation. Connection permissions also remain in the runtime.
export const DashboardReadRequestV1Schema = z.strictObject({
  schemaVersion: z.literal(1),
  operation: z.enum([
    "memory.conversations",
    "memory.context",
    "memory.find",
    "memory.related",
    "memory.search",
    "memory.get",
    "memory.sources",
    "profile.list",
    "profile.history",
    "topic.list",
  ]),
  input: z.unknown(),
  scopeId: CoreIdSchema.optional(),
});

const readSchemas = {
  "memory.conversations": {
    input: memory.MemoryConversationsInputSchema,
    output: memory.MemoryConversationsOutputSchema,
  },
  "memory.context": {
    input: memory.MemoryContextInputSchema,
    output: memory.MemoryContextOutputSchema,
  },
  "memory.find": {
    input: memory.MemoryFindInputSchema,
    output: memory.MemoryFindOutputSchema,
  },
  "memory.related": {
    input: memory.MemoryRelatedInputSchema,
    output: memory.MemoryRelatedOutputSchema,
  },
  "memory.search": {
    input: memory.MemorySearchInputSchema,
    output: memory.MemorySearchOutputSchema,
  },
  "memory.get": {
    input: memory.MemoryGetInputSchema,
    output: memory.MemoryGetOutputSchema,
  },
  "memory.sources": {
    input: memory.MemorySourcesInputSchema,
    output: memory.MemorySourcesOutputSchema,
  },
  "profile.list": {
    input: profile.ProfileListInputSchema,
    output: profile.ProfileListOutputSchema,
  },
  "profile.history": {
    input: profile.ProfileHistoryInputSchema,
    output: profile.ProfileHistoryOutputSchema,
  },
  "topic.list": {
    input: topic.TopicListInputSchema,
    output: topic.TopicListOutputSchema,
  },
} satisfies Record<
  DashboardReadRequestV1["operation"],
  { input: z.ZodType; output: z.ZodType }
>;

export type DashboardReads = {
  [K in keyof typeof readSchemas]: {
    input: z.infer<(typeof readSchemas)[K]["input"]>;
    output: z.infer<(typeof readSchemas)[K]["output"]>;
  };
};

export const dashboardReadSchemas: {
  [K in keyof DashboardReads]: {
    input: z.ZodType<DashboardReads[K]["input"]>;
    output: z.ZodType<DashboardReads[K]["output"]>;
  };
} = readSchemas;

export const DashboardTransferInputV1Schema = z.strictObject({
  kind: z.literal("export"),
});

// Rust checks required fields and allowed keys before dispatch, then validates
// optional fields in the Worker. Both phases use this single generated schema.
export const DashboardAdminRequestV1Schema = z.strictObject({
  schemaVersion: z.literal(1),
  operation: z.string(),
  input: z.unknown(),
  scopeId: CoreIdSchema.optional(),
  expectedConfigRevision: SafeIntegerSchema.optional(),
  transfer: DashboardTransferInputV1Schema.optional(),
});

export const DashboardSystemRequestV1Schema = z.strictObject({
  schemaVersion: z.literal(1),
  operation: z.enum(["system.status", "system.diagnose", "system.work"]),
  input: z.unknown(),
});

export const DashboardTransferV1Schema = z.strictObject({
  schemaVersion: z.literal(1),
  kind: z.literal("download"),
  stageId: DashboardStageIdSchema,
  sizeBytes: SafeIntegerSchema,
  sha256: Sha256Schema,
});

// Heartbeat POST, stage DELETE and the successful DELETE response.
export const DashboardVersionV1Schema = z.strictObject({
  schemaVersion: z.literal(1),
});

export const DashboardSessionV1Schema = z.strictObject({
  schemaVersion: z.literal(1),
  csrfToken: z.string(),
  destination: Sha256Schema,
  applicationVersion: z.string().min(1),
});

const RemoteOperation = z.enum([
  "offline",
  "online",
  "leave",
  "serve",
  "unserve",
  "join",
]);
// What a switch moves. Without one, both databases stay as they are.
const RemoteTransfer = z.enum(["download", "memories", "database"]);
const RemotePort = z.number().int().min(1).max(65535);
const RemotePending = z.strictObject({
  captures: SafeIntegerSchema,
  forgets: SafeIntegerSchema,
});
const RemoteScope = z.strictObject({ scopeId: CoreIdSchema, name: z.string() });
const RemoteScopePermission = RemoteScope.extend({
  logOf: CoreIdSchema.optional(),
  allowCapture: z.boolean(),
  allowGeneration: z.boolean(),
  allowEmbedding: z.boolean(),
});

export const DashboardRemoteRequestV1Schema = z.union([
  DashboardVersionV1Schema.extend({ action: z.literal("status") }),
  DashboardVersionV1Schema.extend({
    action: z.literal("plan"),
    operation: RemoteOperation.extract(["leave", "unserve"]),
  }),
  DashboardVersionV1Schema.extend({
    action: z.literal("plan"),
    operation: z.literal("offline"),
    transfer: RemoteTransfer.extract(["download"]).optional(),
  }),
  DashboardVersionV1Schema.extend({
    action: z.literal("plan"),
    operation: z.literal("online"),
    transfer: RemoteTransfer.extract(["memories", "database"]).optional(),
  }),
  DashboardVersionV1Schema.extend({
    action: z.literal("plan"),
    operation: z.literal("serve"),
    port: RemotePort,
  }),
  DashboardVersionV1Schema.extend({
    action: z.literal("join"),
    host: z.string().min(1).max(253),
    port: RemotePort,
    code: z.string().min(1).max(256),
  }),
  DashboardVersionV1Schema.extend({
    action: z.literal("run"),
    jobId: z.string(),
    // The server Scope for each planned Scope that has no target yet.
    destinations: z
      .record(CoreIdSchema, z.union([CoreIdSchema, z.literal("new")]))
      .optional(),
  }),
  DashboardVersionV1Schema.extend({
    action: z.literal("cancel"),
    jobId: z.string(),
  }),
]);

export const DashboardRemoteStateV1Schema = DashboardVersionV1Schema.extend({
  destination: Sha256Schema,
  mode: z.enum(["standalone", "server", "online", "offline"]),
  // The server's address, or on the server this machine's own name.
  host: z.string().optional(),
  port: RemotePort.optional(),
  pending: RemotePending.optional(),
  job: z
    .strictObject({
      id: z.string(),
      operation: RemoteOperation,
      transfer: RemoteTransfer.optional(),
      // A change that leaves something to report stays "finished" until dismissed.
      state: z.enum(["planning", "planned", "running", "failed", "finished"]),
      plan: z
        .union([
          z.strictObject({
            pending: RemotePending,
            kept: RemotePending.optional(),
            // Memories only this device has, which a download replaces.
            unuploaded: SafeIntegerSchema.optional(),
            // Whether the server can take this device's whole database.
            databaseAllowed: z.boolean().optional(),
            memories: z
              .strictObject({
                // With no record of earlier uploads, forgotten memories can return.
                resend: z.boolean(),
                // Main Scopes, each counted together with its log Scope.
                scopes: z.array(
                  RemoteScope.extend({
                    count: SafeIntegerSchema,
                    target: RemoteScope.optional(),
                  }),
                ),
                targets: z.array(RemoteScope.extend({ hasLog: z.boolean() })),
                // Scopes of this device that need a new one on the server, which
                // takes these permissions. Without a target, the choice decides.
                created: z.array(RemoteScopePermission),
                existing: z.array(RemoteScopePermission),
              })
              .optional(),
            database: z
              .union([
                z.strictObject({
                  memories: SafeIntegerSchema,
                  vectors: z.enum(["kept", "rebuilt"]),
                  scopes: z.array(RemoteScopePermission),
                }),
                // An earlier upload already reached the server.
                z.strictObject({
                  restored: z.literal(true),
                  added: SafeIntegerSchema,
                }),
              ])
              .optional(),
          }),
          z.strictObject({ port: RemotePort, devices: SafeIntegerSchema }),
        ])
        .optional(),
      progress: z
        .strictObject({
          // Once "switching" starts, the change can no longer be stopped.
          stage: z.enum([
            "preparing",
            "transferring",
            "verifying",
            "switching",
          ]),
          // Memories for "memories", otherwise bytes.
          done: SafeIntegerSchema.optional(),
          total: SafeIntegerSchema.optional(),
        })
        .optional(),
      rejected: z
        .array(z.strictObject({ reason: z.string(), count: SafeIntegerSchema }))
        .min(1)
        .optional(),
      failure: z
        .enum([
          "PLAN_CHANGED",
          "BUSY",
          "PENDING",
          "LOCAL_PENDING",
          "PERSONAS_PRESENT",
          "FORGET_PENDING",
          "CODE_REJECTED",
          // A chosen server Scope cannot take the log Scope that has to go with it.
          "DESTINATION_UNUSABLE",
          "NO_SPACE",
          "UPSTREAM_NO_SPACE",
          "UPSTREAM_UNREACHABLE",
          "UPSTREAM_REJECTED",
          "UPSTREAM_INCOMPATIBLE",
          "PORT_UNAVAILABLE",
          "WORKER_NOT_STARTED",
          "FAILED",
        ])
        .optional(),
    })
    .optional(),
});

export type DashboardRemoteRequestV1 = z.infer<
  typeof DashboardRemoteRequestV1Schema
>;
export type DashboardRemoteStateV1 = z.infer<
  typeof DashboardRemoteStateV1Schema
>;

export const DashboardResponseV1Schema = z.strictObject({
  schemaVersion: z.literal(1),
  result: z.unknown(),
});

export const DashboardAdminResponseV1Schema = DashboardResponseV1Schema.extend({
  operation: z.string(),
  transfer: DashboardTransferV1Schema.optional(),
});

export const DashboardWorkerCodeSchema = z
  .string()
  .regex(/^[A-Z0-9_]+$(?![\s\S])/u);

export const DashboardErrorV1Schema = z.strictObject({
  schemaVersion: z.literal(1),
  error: z.strictObject({
    code: z.number().int().min(100).max(599),
    message: z.string(),
    workerCode: DashboardWorkerCodeSchema.optional(),
    workerReason: CoreReasonCodeSchema.optional(),
    // Worker error values reach the browser only in the shapes listed here.
    workerValues: z
      .strictObject({ failureCode: ProviderFailureCodeSchema })
      .optional(),
  }),
});

export type DashboardReadRequestV1 = z.infer<
  typeof DashboardReadRequestV1Schema
>;
export type DashboardAdminRequestV1 = z.infer<
  typeof DashboardAdminRequestV1Schema
>;
export type DashboardTransferInputV1 = z.infer<
  typeof DashboardTransferInputV1Schema
>;
export type DashboardVersionV1 = z.infer<typeof DashboardVersionV1Schema>;
export type DashboardTransferV1 = z.infer<typeof DashboardTransferV1Schema>;
export type DashboardAdminResponseV1 = z.infer<
  typeof DashboardAdminResponseV1Schema
>;
