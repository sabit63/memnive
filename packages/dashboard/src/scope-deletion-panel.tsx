import { useEffect, useRef, useState, type ReactElement } from "react";
import {
  adminOperationSchemas,
  type AdminOperationOutput,
} from "@memnive/contracts";
import { DashboardApiError, type JsonRecord } from "./api.js";
import { IconButton } from "./icon-button.js";
import { ModelDialog } from "./model-dialog.js";
import { PanelHeading } from "./panel-heading.js";
import { dashboardErrorMessage } from "./read-messages.js";
import {
  type DataWrite,
  deletionPhrase,
  ErrorState,
  InfoItem,
} from "./view-shared.js";

export function ScopeDeletionPanel({
  scopeId,
  open,
  busy,
  onRead,
  onDelete,
}: {
  readonly scopeId: string;
  /** Whether the disclosure around this panel shows it. */
  readonly open: boolean;
  readonly busy: boolean;
  readonly onRead: (
    method: string,
    params: JsonRecord,
    signal: AbortSignal,
  ) => Promise<unknown>;
  readonly onDelete: DataWrite;
}): ReactElement {
  const [preview, setPreview] =
    useState<AdminOperationOutput<"admin.scope.delete.preview">>();
  const [confirmation, setConfirmation] = useState("");
  const [error, setError] = useState<string>();
  const reading = useRef<AbortController>(undefined);
  // Closing the disclosure gives the preview up: its dialog or error would
  // otherwise appear where nobody can see it.
  useEffect(() => {
    if (open) return;
    reading.current?.abort();
    setPreview(undefined);
  }, [open]);
  const phrase = deletionPhrase(preview?.name ?? "", scopeId);
  const ready = preview?.scopeId === scopeId && confirmation === phrase.text;
  async function showPreview() {
    setPreview(undefined);
    setError(undefined);
    setConfirmation("");
    const method = "admin.scope.delete.preview";
    const controller = new AbortController();
    const { signal } = controller;
    reading.current = controller;
    try {
      const { data } = adminOperationSchemas[method].output.safeParse(
        await onRead(method, { scopeId }, signal),
      );
      if (signal.aborted) return;
      if (data?.scopeId !== scopeId)
        throw new Error(
          "The scope deletion preview is invalid. Nothing was deleted. Preview scope deletion again.",
        );
      setPreview(data);
    } catch (failure: unknown) {
      if (!signal.aborted) setError(dashboardErrorMessage(failure));
    }
  }
  async function removeScope() {
    if (!ready) return;
    setError(undefined);
    const result = await onDelete(
      "admin.scope.delete",
      {
        scopeId,
        confirmedName: preview.name,
        expectedConfigRevision: preview.configRevision,
        expectedLogScopeId: preview.logScope?.scopeId ?? null,
      },
      "Scope and its memories deleted.",
      preview.configRevision,
    ).catch((failure: unknown) => {
      if (
        failure instanceof DashboardApiError &&
        (failure.kind === "conflict" || failure.code === "CONFLICT")
      ) {
        setPreview(undefined);
        setConfirmation("");
        setError("Scope settings changed. Preview scope deletion again.");
        return undefined;
      }
      setError(dashboardErrorMessage(failure));
      return undefined;
    });
    if (result) {
      setPreview(undefined);
      setConfirmation("");
    }
  }
  return (
    <>
      <IconButton
        type="button"
        className="button danger"
        disabled={busy}
        onClick={() => void showPreview()}
        icon="trash"
        label="Preview scope deletion"
      />
      {!preview && error && <ErrorState message={error} />}
      {preview && (
        <ModelDialog
          label="Delete scope"
          busy={busy}
          onClose={() => setPreview(undefined)}
        >
          <PanelHeading title="Delete scope" />
          {error && <ErrorState message={error} />}
          <p className="summary-note">
            Delete this Scope and its contents. Backups are kept.
          </p>
          <p>Conversations saved in persona memory are kept.</p>
          <div className="detail-stack" aria-label="Scope deletion preview">
            {preview.logScope && (
              <p>
                Deleting this Scope also deletes its log and all records in that
                log.
              </p>
            )}
            <div className="info-grid compact">
              <InfoItem
                label="Directories"
                value={preview.references.directoryPaths.length}
              />
              <InfoItem
                label="Pending sessions"
                value={preview.references.pendingSessionIds.length}
              />
            </div>
            <label className="field">
              Type {phrase.prompt} to confirm deletion
              <input
                value={confirmation}
                autoComplete="off"
                onChange={(event) => setConfirmation(event.target.value)}
              />
            </label>
            <IconButton
              type="button"
              className="button danger action-submit"
              disabled={busy || !ready}
              onClick={() => void removeScope()}
              icon="trash"
              label="Delete scope and memories"
            />
          </div>
        </ModelDialog>
      )}
    </>
  );
}
