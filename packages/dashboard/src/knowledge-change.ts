import {
  adminOperationSchemas,
  type AdminOperationOutput,
} from "@memnive/contracts";
import {
  DashboardApiError,
  adminResultValue,
  type DashboardApi,
} from "./api.js";

export interface KnowledgeActionProps {
  api: DashboardApi;
  scopeId: string;
  name: string;
  model: string | null;
  count: string;
  revision?: number;
  onRefreshSettings: () => void;
  onMutation: (message: string) => void;
}

/** The settings shown when the user opened the dialog. */
export type KnowledgeSettings = { revision: number; model: string | null };

type Method = "admin.knowledge.rebuild" | "admin.knowledge.rejudge";
type Input<M extends Method> = ReturnType<
  (typeof adminOperationSchemas)[M]["input"]["parse"]
>;
export type KnowledgePreview<M extends Method> = Extract<
  AdminOperationOutput<M>,
  { mode: "preview" }
>;

/** Both steps use the revision the user saw. Only the requested Scope and
 *  step may supply a confirmation or a successful outcome. */
export function writeKnowledge<M extends Method, I extends Input<M>>(
  api: DashboardApi,
  method: M,
  revision: number,
  input: I,
): Promise<Extract<AdminOperationOutput<M>, { mode: I["mode"] }>>;
export async function writeKnowledge(
  api: DashboardApi,
  method: Method,
  revision: number,
  input: Input<Method>,
) {
  const { result } = await api.invokeWriteWithRevision(method, input, {
    scopeId: input.scopeId,
    scopeScoped: true,
    expectedConfigRevision: revision,
  });
  const parsed = adminOperationSchemas[method].output.safeParse(
    adminResultValue(result),
  );
  if (
    !parsed.success ||
    parsed.data.scopeId !== input.scopeId ||
    parsed.data.mode !== input.mode
  ) {
    throw new Error(
      method === "admin.knowledge.rebuild"
        ? "The rebuild response could not be read."
        : "The response could not be read.",
    );
  }
  return parsed.data;
}

export function staleKnowledgePreview(error: unknown) {
  return (
    error instanceof DashboardApiError &&
    (error.code === "CONFLICT" ||
      error.kind === "conflict" ||
      error.reason === "CONFIRMATION_REQUIRED")
  );
}

/** A refusal means nothing ran. A missing reply or a server error without
 *  a Worker code leaves the outcome unknown, so do not offer to retry it. */
export function knowledgeWriteRefused(error: unknown) {
  return (
    error instanceof DashboardApiError &&
    (!!error.code ||
      error.kind === "conflict" ||
      (error.status !== undefined && error.status < 500))
  );
}

export const embeddingNotice =
  "Shared profile merges wait until a Vector Provider is connected and allowed for this Scope.";
