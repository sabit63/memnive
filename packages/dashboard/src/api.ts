import {
  DashboardAdminResponseV1Schema,
  DashboardErrorV1Schema,
  dashboardReadSchemas,
  DashboardResponseV1Schema,
  DashboardSessionV1Schema,
  DashboardRemoteStateV1Schema,
} from "@memnive/contracts";
import type {
  DashboardRemoteRequestV1,
  DashboardRemoteStateV1,
  DashboardReadRequestV1,
  DashboardAdminRequestV1,
  DashboardAdminResponseV1,
  DashboardTransferInputV1,
  DashboardVersionV1,
  DashboardTransferV1 as DashboardTransferDescriptorV1,
  DashboardReads,
} from "@memnive/contracts";

export type { DashboardReads };

export type ConnectionState = "pending" | "ready" | "error";

export type JsonRecord = Record<string, unknown>;

export interface DashboardInvokeOptions {
  readonly scopeId?: string;
  readonly scopeScoped?: boolean;
  readonly expectedConfigRevision?: number;
  readonly transfer?: DashboardTransferInputV1;
  /**
   * Aborting it ends the wait here; it never undoes what was already done.
   * - `/read` and `/system`: Desktop gives the request up as well.
   * - `/admin` with a deadline: Desktop gives it up only before it is sent.
   *   After that it waits for the outcome, up to the deadline, and the
   *   operation can still complete.
   * - `/admin` without a deadline: Desktop gives up a read, a preview, and a
   *   history scan or import. It closes its connection and the Worker is asked
   *   to stop. What was saved until then stays, so an import can remain partly
   *   applied. Any other write, once sent, runs to its end.
   * After aborting a write, read the state again instead of assuming that
   * nothing changed.
   */
  readonly signal?: AbortSignal;
}

/** A write names the revision the user saw, so that a stale page is refused. */
export type DashboardWriteOptions = DashboardInvokeOptions & {
  readonly expectedConfigRevision: number;
};

export type DashboardApiErrorKind =
  "session" | "network" | "operation" | "conflict" | "transfer";

export type DashboardSafeDetailValue =
  string | number | boolean | null | readonly string[] | readonly number[];

export type DashboardSafeDetails = Readonly<
  Record<string, DashboardSafeDetailValue>
>;

export class DashboardApiError extends Error {
  readonly kind: DashboardApiErrorKind;
  readonly status?: number;
  readonly code?: string;
  readonly reason?: string;
  readonly details?: DashboardSafeDetails;

  constructor(
    kind: DashboardApiErrorKind,
    message: string,
    status?: number,
    metadata: {
      readonly code?: string;
      readonly reason?: string;
      readonly details?: DashboardSafeDetails;
    } = {},
  ) {
    super(message);
    this.name = "DashboardApiError";
    this.kind = kind;
    this.status = status;
    this.code = metadata.code;
    this.reason = metadata.reason;
    this.details = metadata.details;
  }
}

// Views receive metadata without the wire envelope's version tag.
export type DashboardTransferV1 = Omit<
  DashboardTransferDescriptorV1,
  "schemaVersion"
>;
export type DashboardTransferResultV1 = Pick<
  DashboardAdminResponseV1,
  "result"
> & {
  readonly transfer?: DashboardTransferV1;
};
/** Whether the Worker answered the latest request sent to it. */
export type WorkerConnection = "ready" | "error";

type WithoutVersion<T> = T extends unknown ? Omit<T, "schemaVersion"> : never;

/** Writes that delete or replace data and cannot be taken back. */
const destructiveWrites: ReadonlySet<string> = new Set([
  "admin.backup.delete",
  "admin.backup.restore",
  "admin.data.purge",
  "admin.knowledge.delete",
  "admin.knowledge.rebuild",
  "admin.knowledge.rejudge",
  "admin.persona.belief.delete",
  "admin.persona.delete",
  "admin.scope.delete",
]);

function isDestructive(method: string, params: JsonRecord): boolean {
  return (
    destructiveWrites.has(method) &&
    params.dryRun !== true &&
    params.mode !== "preview"
  );
}

/** What the user can do where the Dashboard runs, after a failure that asking
 *  again does not resolve. */
export interface DashboardRecovery {
  /** The session could not be read. */
  readonly session: string;
  /** The runtime answered in a form this Dashboard does not know. */
  readonly invalidResponse: string;
}

const browserRecovery: DashboardRecovery = {
  session: "Restart memnive dashboard --http and open the printed URL.",
  invalidResponse:
    "The response is invalid. Reload the Dashboard after updating the runtime.",
};

export class DashboardApi {
  #destination?: string;
  #session?: Promise<void>;
  readonly #switchListeners = new Set<() => void>();
  #destructive = 0;
  readonly #destructiveListeners = new Set<(running: boolean) => void>();

  #csrfToken = "";
  #applicationVersion: string | undefined;
  #heartbeat: Promise<void> | undefined;
  #renewal: Promise<string> | undefined;
  #connection: WorkerConnection | undefined;
  readonly #connectionListeners = new Set<
    (connection: WorkerConnection) => void
  >();
  readonly #request: typeof fetch;
  readonly #recovery: DashboardRecovery;
  readonly #launchSecret: string;

  /**
   * `launchSecret` proves to the HTTP server, together with the cookie, that
   * this page is the one it launched. Desktop has no server and needs none.
   */
  constructor(
    request: typeof fetch = (...args) => globalThis.fetch(...args),
    recovery: DashboardRecovery = browserRecovery,
    launchSecret = "",
  ) {
    this.#request = request;
    this.#recovery = recovery;
    this.#launchSecret = launchSecret;
  }

  /** The runtime's version, undefined until the session is read. */
  get applicationVersion(): string | undefined {
    return this.#applicationVersion;
  }

  /**
   * Undefined until a Worker request or a heartbeat failure says something
   * about the Worker. A busy Dashboard's 429 does not.
   */
  get connection(): WorkerConnection | undefined {
    return this.#connection;
  }

  /**
   * Observe every Worker request made through this client, whichever view
   * issued it. The heartbeat only keeps the Dashboard server alive, so its
   * success never reports the Worker as reachable; its failure does report
   * the Worker as unreachable, unless the Dashboard was only busy.
   */
  onConnectionChange(
    listener: (connection: WorkerConnection) => void,
  ): () => void {
    this.#connectionListeners.add(listener);
    return () => {
      this.#connectionListeners.delete(listener);
    };
  }

  onSwitched(listener: () => void): () => void {
    this.#switchListeners.add(listener);
    return () => {
      this.#switchListeners.delete(listener);
    };
  }

  /** Told when the first destructive write starts and when the last one ends. */
  onDestructiveWrite(listener: (running: boolean) => void): () => void {
    this.#destructiveListeners.add(listener);
    return () => {
      this.#destructiveListeners.delete(listener);
    };
  }

  #countDestructive(change: 1 | -1): void {
    const before = this.#destructive > 0;
    this.#destructive += change;
    const running = this.#destructive > 0;
    if (running === before) return;
    for (const listener of this.#destructiveListeners) listener(running);
  }

  #checkDestination(destination?: string): void {
    if (destination !== this.#destination || destination === undefined) {
      for (const listener of this.#switchListeners) listener();
    }
  }

  async remote(
    request: WithoutVersion<DashboardRemoteRequestV1>,
  ): Promise<DashboardRemoteStateV1> {
    if (!this.#csrfToken) await this.#readSession();
    const send = () =>
      this.#fetch(
        "/api/dashboard/remote",
        {
          method: "POST",
          headers: this.#jsonHeaders(),
          body: JSON.stringify({
            ...request,
            schemaVersion: 1,
          } satisfies DashboardRemoteRequestV1),
        },
        "network",
      );
    const token = this.#csrfToken;
    let response = await send();
    if (await refusedCsrf(response)) {
      if (token === this.#csrfToken) await this.#readSession();
      response = await send();
    }
    const body = await readResponseBody(response);
    if (!response.ok) throw responseError(response.status, body);
    const parsed = DashboardRemoteStateV1Schema.safeParse(body);
    if (!parsed.success) {
      throw new DashboardApiError("operation", this.#recovery.invalidResponse);
    }
    this.#checkDestination(parsed.data.destination);
    return parsed.data;
  }

  heartbeat(): Promise<void> {
    this.#heartbeat ??= this.#sendHeartbeat()
      .catch((error: unknown) => {
        if (!isBusy(error)) this.#reportConnection("error");
        throw error;
      })
      .finally(() => {
        this.#heartbeat = undefined;
      });
    return this.#heartbeat;
  }

  async #sendHeartbeat(): Promise<void> {
    // A refused token is read again once. A restarted Dashboard server also
    // refuses this page's launch secret, which reports the session as lost.
    for (const renewed of [false, true]) {
      if (!this.#csrfToken) await this.#readSession();
      const sent = this.#csrfToken;
      const response = await this.#fetch(
        "/api/heartbeat",
        {
          method: "POST",
          headers: this.#jsonHeaders(),
          body: JSON.stringify({
            schemaVersion: 1,
          } satisfies DashboardVersionV1),
        },
        "network",
      );
      if (response.ok) return;
      if (renewed || !(await refusedCsrf(response))) {
        throw new DashboardApiError(
          "network",
          "Dashboard heartbeat failed",
          response.status,
        );
      }
      // Keep a token that another request read meanwhile.
      if (this.#csrfToken === sent) this.#csrfToken = "";
    }
  }

  /**
   * The token to send again after `refused` was refused. Requests refused
   * together share one renewal, and a token read since `refused` is kept.
   */
  #renewCsrf(refused: string): Promise<string> {
    if (this.#csrfToken !== "" && this.#csrfToken !== refused) {
      return Promise.resolve(this.#csrfToken);
    }
    this.#renewal ??= (async () => {
      this.#csrfToken = "";
      await this.heartbeat();
      return this.#csrfToken;
    })().finally(() => {
      this.#renewal = undefined;
    });
    return this.#renewal;
  }

  #readSession(): Promise<void> {
    this.#session ??= this.#loadSession().finally(() => {
      this.#session = undefined;
    });
    return this.#session;
  }

  async #loadSession(): Promise<void> {
    const sessionResponse = await this.#fetch(
      "/api/session",
      this.#launchSecret === ""
        ? undefined
        : { headers: { "x-memnive-csrf": this.#launchSecret } },
      "session",
    );
    const session: unknown = await sessionResponse.json().catch(() => ({}));
    const parsed = DashboardSessionV1Schema.safeParse(session);
    if (!sessionResponse.ok || !parsed.success) {
      throw new DashboardApiError(
        "session",
        this.#recovery.session,
        sessionResponse.status,
      );
    }
    this.#destination ??= parsed.data.destination;
    this.#checkDestination(parsed.data.destination);
    this.#csrfToken = parsed.data.csrfToken;
    this.#applicationVersion = parsed.data.applicationVersion;
  }

  async invoke(
    method: string,
    params: JsonRecord,
    options: DashboardInvokeOptions = {},
  ): Promise<unknown> {
    const systemOperation = method.startsWith("system.");
    if (options.scopeScoped === true && !options.scopeId) {
      throw new DashboardApiError(
        "operation",
        "Select a scope before opening this view",
      );
    }
    const requestBody: DashboardAdminRequestV1 = {
      schemaVersion: 1,
      operation: method,
      input: params,
    };
    if (options.scopeScoped !== false && options.scopeId !== undefined) {
      requestBody.scopeId = options.scopeId;
    }
    if (options.expectedConfigRevision !== undefined) {
      requestBody.expectedConfigRevision = options.expectedConfigRevision;
    }
    if (options.transfer !== undefined) requestBody.transfer = options.transfer;
    const destructive = isDestructive(method, params);
    if (destructive) this.#countDestructive(1);
    try {
      const workerResult = await this.#workerResult(
        systemOperation ? "/api/dashboard/system" : "/api/dashboard/admin",
        requestBody,
        options.signal,
      );
      return systemOperation ? asRecord(workerResult)?.value : workerResult;
    } finally {
      if (destructive) this.#countDestructive(-1);
    }
  }

  /** Read using the Worker's contracts and unwrap its successful result. */
  async read<K extends keyof DashboardReads>(
    operation: K,
    input: DashboardReads[K]["input"],
    scopeId?: string,
    signal?: AbortSignal,
  ): Promise<DashboardReads[K]["output"]> {
    const result = await this.#workerResult(
      "/api/dashboard/read",
      {
        schemaVersion: 1,
        operation,
        input,
        ...(scopeId === undefined ? {} : { scopeId }),
      } satisfies DashboardReadRequestV1,
      signal,
    );
    const parsed = dashboardReadSchemas[operation].output.safeParse(
      isRecord(result) && result.ok === true ? result.value : undefined,
    );
    if (!parsed.success)
      throw new DashboardApiError("operation", this.#recovery.invalidResponse);
    return parsed.data;
  }

  /** Send a request to the Worker and unwrap the envelope of its result. */
  async #workerResult(
    path: string,
    requestBody: object,
    signal?: AbortSignal,
  ): Promise<unknown> {
    if (!this.#csrfToken) await this.heartbeat();
    const response = await this.#workerFetch(
      path,
      {
        method: "POST",
        headers: this.#workerHeaders(),
        body: JSON.stringify(requestBody),
        signal,
      },
      "network",
    );
    const body = await readResponseBody(response);
    if (!response.ok) throw responseError(response.status, body);
    const parsed = DashboardResponseV1Schema.safeParse(body);
    if (!parsed.success) {
      throw new DashboardApiError("operation", this.#recovery.invalidResponse);
    }
    const failure = coreFailure(parsed.data);
    if (failure !== undefined) {
      throw new DashboardApiError(
        failure.code === "CONFLICT" ? "conflict" : "operation",
        failure.message,
        undefined,
        failure,
      );
    }
    return parsed.data.result;
  }

  /**
   * Invoke a Dashboard write with the configuration revision it is based on.
   * The revision is carried in the Dashboard envelope, while operation-specific
   * revisions (usage/model-setting revisions and plan hashes) remain in params.
   */
  async invokeWrite(
    method: string,
    params: JsonRecord,
    options: DashboardWriteOptions,
  ): Promise<unknown> {
    return this.invoke(method, params, options);
  }

  /**
   * Invoke a Dashboard write with whatever configuration revision is current,
   * so that a change since the page was read is not refused. Only for a write
   * that does not depend on the configuration on screen, or that another
   * version in its params guards. Answers with the revision that was sent: a
   * preview can carry it into its later apply.
   */
  async invokeWriteAtLatestRevision(
    method: string,
    params: JsonRecord,
    options: Omit<DashboardInvokeOptions, "expectedConfigRevision"> = {},
  ): Promise<{ readonly result: unknown; readonly configRevision: number }> {
    const revision = asRecord(
      await invokeValue(this, "admin.config.get", { key: "revision" }),
    )?.value;
    if (typeof revision !== "number" || !Number.isSafeInteger(revision)) {
      throw new DashboardApiError(
        "operation",
        "Current configuration revision is unavailable",
      );
    }
    return {
      result: await this.invokeWrite(method, params, {
        ...options,
        expectedConfigRevision: revision,
      }),
      configRevision: revision,
    };
  }

  /** A transfer reads the Scope as it is now, at the latest revision. */
  async invokeTransferAction(
    method: string,
    params: JsonRecord,
    scopeId: string,
    transfer: DashboardTransferInputV1,
  ): Promise<DashboardTransferResultV1> {
    const { result } = await this.invokeWriteAtLatestRevision(method, params, {
      scopeId,
      scopeScoped: true,
      transfer,
    });
    const parsed = DashboardAdminResponseV1Schema.safeParse(result);
    if (!parsed.success) {
      throw new DashboardApiError(
        "transfer",
        "Export transfer response is invalid",
      );
    }
    const envelope = parsed.data;
    const candidate = envelope.transfer;
    const download =
      candidate === undefined
        ? undefined
        : {
            kind: candidate.kind,
            stageId: candidate.stageId,
            sizeBytes: candidate.sizeBytes,
            sha256: candidate.sha256,
          };
    return {
      result: adminResultValue(envelope),
      transfer: download,
    };
  }

  async deleteStage(stageId: string): Promise<void> {
    if (!this.#csrfToken) await this.heartbeat();
    const response = await this.#fetch(
      `/api/dashboard/stage/${encodeURIComponent(stageId)}`,
      {
        method: "DELETE",
        headers: this.#jsonHeaders(),
        body: JSON.stringify({ schemaVersion: 1 } satisfies DashboardVersionV1),
      },
      "transfer",
    );
    if (!response.ok && response.status !== 404) {
      throw new DashboardApiError(
        "transfer",
        "Export staging cleanup failed",
        response.status,
      );
    }
  }

  /** Verify the published file before handing a one-use URL to the browser's download manager. */
  async downloadStage(transfer: DashboardTransferV1): Promise<string> {
    if (!this.#csrfToken) await this.heartbeat();
    const path = `/api/dashboard/stage/${encodeURIComponent(transfer.stageId)}`;
    const response = await this.#fetch(
      path,
      { method: "HEAD", headers: { "x-memnive-csrf": this.#csrfToken } },
      "transfer",
    );
    if (!response.ok) {
      throw new DashboardApiError(
        "transfer",
        "Export download failed",
        response.status,
      );
    }
    if (
      response.headers.get("content-length") !== String(transfer.sizeBytes) ||
      response.headers.get("etag") !== `"${transfer.sha256}"`
    ) {
      throw new DashboardApiError(
        "transfer",
        "Export integrity verification failed",
      );
    }
    return `${path}?sha256=${encodeURIComponent(transfer.sha256)}`;
  }

  #workerHeaders(): Record<string, string> {
    return {
      ...this.#jsonHeaders(),
      "x-memnive-destination": this.#destination ?? "",
    };
  }

  #jsonHeaders(): Record<string, string> {
    return {
      "content-type": "application/json",
      "x-memnive-csrf": this.#csrfToken,
    };
  }

  async #fetch(
    input: RequestInfo | URL,
    init: RequestInit | undefined,
    kind: DashboardApiErrorKind,
  ): Promise<Response> {
    try {
      const response = await this.#request(input, init);
      if (response.status === 412) this.#checkDestination();
      return response;
    } catch {
      throw new DashboardApiError(kind, "Dashboard connection unavailable");
    }
  }

  /**
   * The Dashboard server answers 503 only when it cannot reach the Worker,
   * and 504 when the Worker did not answer in time. It answers 412 and 429
   * without asking the Worker, so these say nothing about the connection.
   * It refuses an outdated CSRF token without asking the Worker, so the
   * request is sent again once if the session still yields a token.
   */
  async #workerFetch(
    input: RequestInfo | URL,
    init: RequestInit,
    kind: DashboardApiErrorKind,
  ): Promise<Response> {
    let response: Response;
    let refused = false;
    try {
      response = await this.#fetch(input, init, kind);
      if (await refusedCsrf(response)) {
        const headers = init.headers as Record<string, string>;
        const token = await this.#renewCsrf(headers["x-memnive-csrf"] ?? "");
        response = await this.#fetch(
          input,
          { ...init, headers: { ...headers, "x-memnive-csrf": token } },
          kind,
        );
        refused = await refusedCsrf(response);
      }
    } catch (error: unknown) {
      // A cancelled request says nothing about the Worker, and neither does
      // a CSRF renewal that a busy Dashboard refused.
      if (init.signal?.aborted !== true && !isBusy(error))
        this.#reportConnection("error");
      throw error;
    }
    if (response.status === 412 || response.status === 429) return response;
    this.#reportConnection(
      refused || [401, 503, 504].includes(response.status) ? "error" : "ready",
    );
    return response;
  }

  #reportConnection(connection: WorkerConnection): void {
    this.#connection = connection;
    for (const listener of this.#connectionListeners) listener(connection);
  }
}

/** Whether the Dashboard refused a request as busy, without the Worker. */
function isBusy(error: unknown): boolean {
  return error instanceof DashboardApiError && error.status === 429;
}

/** The Dashboard server's answer to a missing or outdated CSRF token. */
async function refusedCsrf(response: Response): Promise<boolean> {
  if (response.status !== 403) return false;
  const text = await response
    .clone()
    .text()
    .catch(() => "");
  return text === "csrf required";
}

async function readResponseBody(response: Response): Promise<unknown> {
  const text = await response.text().catch(() => "Invalid JSON response");
  try {
    return JSON.parse(text) as unknown;
  } catch {
    return { error: text || "Invalid JSON response" };
  }
}

export function isRecord(value: unknown): value is JsonRecord {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

/** The Dashboard admin envelope contains the named operation's Core result. */
export function adminResultValue(envelope: unknown): unknown {
  return asRecord(asRecord(envelope)?.result)?.value;
}

/** The error of a refused request. The server answers 503 only when it cannot
 *  reach the Worker, or when the Worker is unavailable. */
function responseError(status: number, body: unknown): DashboardApiError {
  return new DashboardApiError(
    status === 409 ? "conflict" : status === 503 ? "network" : "operation",
    errorMessage(body),
    status,
    failureMetadata(body),
  );
}

function errorMessage(body: unknown): string {
  const parsed = DashboardErrorV1Schema.safeParse(body);
  if (parsed.success) return parsed.data.error.message;
  return isRecord(body) && typeof body.error === "string"
    ? body.error
    : "Dashboard request failed";
}

function coreFailure(body: unknown):
  | {
      readonly code?: string;
      readonly reason?: string;
      readonly message: string;
      readonly details?: DashboardSafeDetails;
    }
  | undefined {
  if (!isRecord(body)) return undefined;
  const outer = isRecord(body.result) ? body.result : undefined;
  const core = outer && isRecord(outer.result) ? outer.result : outer;
  if (!core || core.ok !== false || !isRecord(core.error)) return undefined;
  const details = safeDetails(core.error.details);
  return {
    ...(typeof core.error.code === "string" ? { code: core.error.code } : {}),
    ...(typeof core.error.reason === "string"
      ? { reason: core.error.reason }
      : {}),
    message:
      typeof core.error.message === "string"
        ? core.error.message
        : "Dashboard operation failed",
    ...(details === undefined ? {} : { details }),
  };
}

function failureMetadata(body: unknown): {
  readonly code?: string;
  readonly reason?: string;
  readonly details?: DashboardSafeDetails;
} {
  const envelope = DashboardErrorV1Schema.safeParse(body);
  if (envelope.success) {
    const { workerCode, workerReason, workerValues } = envelope.data.error;
    const details = safeDetails(workerValues);
    return {
      ...(workerCode === undefined ? {} : { code: workerCode }),
      ...(workerReason === undefined ? {} : { reason: workerReason }),
      ...(details === undefined ? {} : { details }),
    };
  }
  return {};
}

function safeDetails(value: unknown): DashboardSafeDetails | undefined {
  if (!isRecord(value)) return undefined;
  const details: Record<string, DashboardSafeDetailValue> = {};
  for (const [key, candidate] of Object.entries(value)) {
    if (
      candidate === null ||
      typeof candidate === "string" ||
      (typeof candidate === "number" && Number.isFinite(candidate)) ||
      typeof candidate === "boolean"
    ) {
      details[key] = candidate;
      continue;
    }
    if (Array.isArray(candidate)) {
      const strings = candidate.every((item) => typeof item === "string");
      const numbers = candidate.every((item) => typeof item === "number");
      if (strings || numbers) {
        details[key] = strings
          ? candidate.filter((item): item is string => typeof item === "string")
          : candidate.filter(
              (item): item is number => typeof item === "number",
            );
      }
    }
  }
  return Object.keys(details).length === 0 ? undefined : details;
}

export async function invokeValue(
  api: DashboardApi,
  method: string,
  params: JsonRecord,
  options: {
    readonly scopeId?: string;
    readonly scopeScoped?: boolean;
    readonly signal?: AbortSignal;
  } = {},
): Promise<unknown> {
  const result = await api.invoke(method, params, options);
  return method.startsWith("system.") ? result : adminResultValue(result);
}

/** Load a complete list before callers validate selections or filter its items. */
export async function invokeAllPages(
  api: DashboardApi,
  method: string,
  params: JsonRecord,
  options: DashboardInvokeOptions = {},
): Promise<JsonRecord> {
  const items: JsonRecord[] = [];
  let firstPage: JsonRecord | undefined;
  let cursor: string | undefined;
  do {
    options.signal?.throwIfAborted();
    const page = asRecord(
      await invokeValue(
        api,
        method,
        { ...params, ...(cursor ? { cursor } : {}) },
        options,
      ),
    );
    firstPage ??= page;
    if (Array.isArray(page?.items)) {
      items.push(...page.items.filter(isRecord));
    }
    cursor = typeof page?.nextCursor === "string" ? page.nextCursor : undefined;
  } while (cursor);
  const merged: JsonRecord = { ...firstPage, items };
  delete merged.nextCursor;
  return merged;
}

export function asRecord(value: unknown): JsonRecord | undefined {
  return isRecord(value) ? value : undefined;
}

export function stringValue(value: unknown, fallback = "—"): string {
  return typeof value === "string" ? value : fallback;
}
