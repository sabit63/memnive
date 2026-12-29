import {
  adminOperationSchemas,
  type AdminOperationOutput,
} from "@memnive/contracts";
import { useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { DashboardApiError, invokeValue } from "./api.js";
import { IconButton } from "./icon-button.js";
import {
  embeddingNotice,
  knowledgeWriteRefused,
  staleKnowledgePreview,
  writeKnowledge,
  type KnowledgeActionProps,
  type KnowledgePreview,
  type KnowledgeSettings,
} from "./knowledge-change.js";
import { ModelDialog } from "./model-dialog.js";
import { PanelHeading } from "./panel-heading.js";
import { dashboardErrorMessage } from "./read-messages.js";
import {
  EmptyState,
  ErrorState,
  LoadingState,
  formatDate,
} from "./view-shared.js";

const sessionsMethod = "admin.knowledge.sessions";
const rebuildMethod = "admin.knowledge.rebuild";
const limit = 100;
type Page = AdminOperationOutput<typeof sessionsMethod>;
type Preview = KnowledgePreview<typeof rebuildMethod>;
type Target = { all: true } | { ids: string[] };

const blockedReasons = {
  GENERATION_NOT_SELECTED: "AI is off.",
  SCOPE_PERMISSION_REQUIRED: "AI is not allowed for this Scope.",
  CREDENTIAL_MISSING: "The Worker cannot read the AI Provider’s API key.",
};

type List = {
  settings: KnowledgeSettings;
  page?: Page;
  ids: string[];
  /** Every session of the Scope, also those not loaded, in place of `ids`. */
  all?: boolean;
  message?: string;
};
type Dialog =
  | { kind: "closed" }
  | (List & { kind: "loading" | "list" | "previewing" | "stale" })
  | (List & {
      kind: "confirm" | "executing";
      target: Target;
      preview: Preview;
    });

export function KnowledgeRebuild({
  api,
  scopeId,
  name,
  model,
  count,
  revision,
  onRefreshSettings,
  onMutation,
}: KnowledgeActionProps) {
  const [dialog, setDialog] = useState<Dialog>({ kind: "closed" });
  const opener = useRef<HTMLButtonElement>(null);
  const request = useRef<AbortController | null>(null);
  useEffect(() => () => request.current?.abort(), []);

  async function load(list: List, cursor?: string) {
    request.current?.abort();
    const controller = new AbortController();
    request.current = controller;
    const { signal } = controller;
    setDialog({ ...list, kind: "loading" });
    try {
      const result = await invokeValue(
        api,
        sessionsMethod,
        {
          scopeId,
          limit,
          ...(cursor && { cursor }),
        },
        { scopeId, scopeScoped: true, signal },
      );
      if (signal.aborted) return;
      const parsed =
        adminOperationSchemas[sessionsMethod].output.safeParse(result);
      if (!parsed.success)
        throw new Error("The session list could not be read.");
      const page = parsed.data;
      if (cursor && list.page) {
        // An outdated session that opened the list comes again at its own time,
        // and a new first Memory can move a session across the page boundary.
        const items = new Map(list.page.items.map((item) => [item.id, item]));
        for (const item of page.items) items.set(item.id, item);
        page.items = [...items.values()];
      }
      // The list opens with its outdated sessions, which come first, selected.
      const ids = cursor
        ? list.ids
        : page.items
            .filter((item) => item.outdated)
            .slice(0, limit)
            .map((item) => item.id);
      setDialog({ ...list, kind: "list", page, ids });
    } catch (error) {
      if (signal.aborted) return;
      const message = [list.message, dashboardErrorMessage(error)]
        .filter(Boolean)
        .join(" ");
      setDialog({ ...list, kind: "list", message });
    } finally {
      if (request.current === controller) request.current = null;
    }
  }

  function open() {
    if (revision !== undefined)
      void load({ settings: { revision, model }, ids: [] });
  }

  function refused(list: List, error: unknown) {
    if (staleKnowledgePreview(error)) {
      setDialog({
        ...list,
        kind: "stale",
        message:
          "Settings or sessions changed since loading. Reload sessions and try again.",
      });
      onRefreshSettings();
      return;
    }
    const reason =
      error instanceof DashboardApiError ? error.reason : undefined;
    if (
      error instanceof DashboardApiError &&
      reason === "PROVIDER_CHECK_FAILED"
    ) {
      const code = error.details?.failureCode;
      const detail = typeof code === "string" ? ` (${code})` : "";
      const message = `The AI Provider's last call failed${detail}. Test the Provider in Settings, then try again. No knowledge was deleted.`;
      setDialog({ ...list, kind: "list", message });
      return;
    }
    const message =
      reason && Object.hasOwn(blockedReasons, reason)
        ? blockedReasons[reason as keyof typeof blockedReasons]
        : dashboardErrorMessage(error);
    setDialog({ ...list, kind: "list", message });
  }

  async function preview(target: Target) {
    if (dialog.kind !== "list" || !dialog.page || dialog.page.rebuildBlocked)
      return;
    setDialog({ ...dialog, kind: "previewing", message: undefined });
    try {
      const preview = await writeKnowledge(
        api,
        rebuildMethod,
        dialog.settings.revision,
        {
          scopeId,
          mode: "preview",
          sessions: target,
        },
      );
      setDialog({
        ...dialog,
        kind: "confirm",
        preview,
        target,
        message: undefined,
      });
    } catch (error) {
      refused(dialog, error);
    }
  }

  async function execute() {
    if (dialog.kind !== "confirm") return;
    setDialog({ ...dialog, kind: "executing" });
    const list = { settings: dialog.settings, ids: [] };
    try {
      const result = await writeKnowledge(
        api,
        rebuildMethod,
        dialog.settings.revision,
        {
          scopeId,
          mode: "execute",
          sessions: dialog.target,
          confirmation: dialog.preview.confirmation,
        },
      );
      onMutation(`Rebuild started for ${sessionCount(result.sessions)}.`);
    } catch (error) {
      if (knowledgeWriteRefused(error)) {
        refused(dialog, error);
        return;
      }
      await load({
        ...list,
        message:
          "The rebuild response did not arrive. Check the current extraction state below.",
      });
      return;
    }
    await load(list);
  }

  const trigger = (
    <button
      type="button"
      ref={opener}
      className="button secondary count-button"
      aria-label="View sessions"
      title="View sessions"
      disabled={revision === undefined}
      onClick={open}
    >
      {count}
      <span aria-hidden="true">›</span>
    </button>
  );
  if (dialog.kind === "closed") return trigger;

  const confirming = dialog.kind === "confirm" || dialog.kind === "executing";
  const { page, ids, all = false } = dialog;
  const canRebuild = dialog.kind === "list" && !!page && !page.rebuildBlocked;
  const loading = dialog.kind === "loading" || dialog.kind === "previewing";
  return (
    <>
      {trigger}
      {createPortal(
        <ModelDialog
          label={confirming ? "Confirm rebuild" : `Sessions in ${name}`}
          busy={dialog.kind === "executing" || dialog.kind === "previewing"}
          returnFocusRef={opener}
          onClose={() => {
            request.current?.abort();
            setDialog({ kind: "closed" });
          }}
        >
          <PanelHeading
            title={confirming ? "Rebuild knowledge?" : `Sessions in ${name}`}
          />
          {dialog.message && <ErrorState message={dialog.message} />}
          {confirming ? (
            <>
              <p>
                {name} · {sessionCount(dialog.preview.sessions)} ·{" "}
                {dialog.settings.model ?? "AI off"}
              </p>
              <ul>
                <li>
                  Knowledge from these sessions stays out of search until it is
                  rebuilt.
                </li>
                <li>This cannot be undone.</li>
                <li>Linked shared profile names can change.</li>
                {dialog.preview.notices.some(
                  ({ code }) => code === "EMBEDDING_REQUIRED",
                ) && <li>{embeddingNotice}</li>}
              </ul>
              <div className="button-row dialog-actions">
                <IconButton
                  icon="previous"
                  className="button secondary"
                  label="Back"
                  autoFocus
                  disabled={dialog.kind === "executing"}
                  onClick={() => setDialog({ ...dialog, kind: "list" })}
                />
                <IconButton
                  icon="check"
                  label="Confirm rebuild"
                  disabled={dialog.kind === "executing"}
                  onClick={() => void execute()}
                />
              </div>
            </>
          ) : (
            <>
              {dialog.kind === "loading" && (
                <LoadingState message="Loading sessions…" />
              )}
              {page?.rebuildBlocked && (
                <p className="notice-card">
                  {blockedReasons[page.rebuildBlocked.code]}
                </p>
              )}
              {!all && ids.length >= limit && (
                <p role="status">You can select up to 100 sessions.</p>
              )}
              <div className="button-row dialog-actions">
                <IconButton
                  icon="refresh"
                  label="Reload sessions"
                  className="button secondary"
                  disabled={revision === undefined || loading}
                  onClick={open}
                />
                <IconButton
                  icon="play"
                  label={
                    all
                      ? "Rebuild all sessions in this Scope"
                      : "Rebuild selected sessions"
                  }
                  text={all ? "All" : ids.length.toLocaleString()}
                  disabled={
                    !canRebuild || !(all ? page?.items.length : ids.length)
                  }
                  onClick={() => void preview(all ? { all: true } : { ids })}
                />
              </div>
              {page && (
                <SessionTable
                  items={page.items}
                  ids={ids}
                  all={all}
                  disabled={dialog.kind !== "list"}
                  onSelect={(selected) =>
                    setDialog({ ...dialog, ids: selected })
                  }
                  onAll={(checked) => setDialog({ ...dialog, all: checked })}
                />
              )}
              {page?.nextCursor && (
                <div className="button-row dialog-actions">
                  <IconButton
                    icon="loadEarlier"
                    className="button secondary"
                    label="Load more"
                    disabled={dialog.kind !== "list"}
                    onClick={() =>
                      void load(
                        { ...dialog, message: undefined },
                        page.nextCursor,
                      )
                    }
                  />
                </div>
              )}
            </>
          )}
        </ModelDialog>,
        document.body,
      )}
    </>
  );
}

function sessionCount(count: number) {
  return `${count} ${count === 1 ? "session" : "sessions"}`;
}

function SessionTable({
  items,
  ids,
  all,
  disabled,
  onSelect,
  onAll,
}: {
  items: Page["items"];
  ids: string[];
  all: boolean;
  disabled: boolean;
  onSelect: (ids: string[]) => void;
  onAll: (all: boolean) => void;
}) {
  if (!items.length) return <EmptyState title="No sessions in this Scope." />;
  // Outdated sessions open the list; a rule closes their block.
  const others = items.findIndex((item) => !item.outdated);
  return (
    <div className="table-wrap">
      <table
        className="list data-table session-table"
        aria-label="Conversation sessions"
      >
        <thead>
          <tr>
            <th>
              <input
                type="checkbox"
                aria-label="Select all sessions in this Scope"
                checked={all}
                disabled={disabled}
                onChange={(event) => onAll(event.target.checked)}
              />
            </th>
            <th>First Memory</th>
            <th className="numeric">Memories</th>
            <th>Extraction</th>
            <th>Outdated</th>
          </tr>
        </thead>
        <tbody>
          {items.map(({ id, firstAt, memories, extraction, outdated }, at) => {
            const checked = all || ids.includes(id);
            return (
              <tr key={id} data-block-end={at === others - 1 || undefined}>
                <td>
                  <input
                    type="checkbox"
                    aria-label={`Select session ${id}`}
                    checked={checked}
                    disabled={
                      disabled || all || (!checked && ids.length >= limit)
                    }
                    onChange={() =>
                      onSelect(
                        checked
                          ? ids.filter((selected) => selected !== id)
                          : [...ids, id],
                      )
                    }
                  />
                </td>
                <td>
                  <time dateTime={firstAt}>{formatDate(firstAt)}</time>
                </td>
                <td className="numeric">{memories}</td>
                <td>
                  {extraction.state === "failed"
                    ? `failed (${extraction.stage})`
                    : extraction.state}
                </td>
                <td>
                  {outdated && (
                    <span
                      className="status-dot"
                      role="img"
                      aria-label="Outdated"
                    />
                  )}
                </td>
              </tr>
            );
          })}
        </tbody>
      </table>
    </div>
  );
}
