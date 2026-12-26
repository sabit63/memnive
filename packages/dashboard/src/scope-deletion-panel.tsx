import { useState, type ReactElement } from "react";
import { asRecord, stringValue, type JsonRecord } from "./api.js";
import { IconButton } from "./icon-button.js";
import { ModelDialog } from "./model-dialog.js";
import { PanelHeading } from "./panel-heading.js";
import { dashboardErrorMessage } from "./read-messages.js";
import { type DataActionResult, ErrorState, InfoItem } from "./view-shared.js";

export function ScopeDeletionPanel({
  scopeId,
  name,
  busy,
  onRead,
  onDelete,
}: {
  readonly scopeId: string;
  readonly name: string;
  readonly busy: boolean;
  readonly onRead: (
    method: string,
    params: JsonRecord,
    message: string,
  ) => Promise<unknown>;
  readonly onDelete: (
    method: string,
    params: JsonRecord,
    message: string,
  ) => Promise<DataActionResult | undefined>;
}): ReactElement {
  const [preview, setPreview] = useState<JsonRecord>();
  const [confirmation, setConfirmation] = useState("");
  const [error, setError] = useState<string>();
  const ready = preview?.scopeId === scopeId && confirmation === preview.name;
  async function showPreview() {
    setPreview(undefined);
    setError(undefined);
    setConfirmation("");
    setPreview(
      asRecord(
        await onRead(
          "admin.scope.delete.preview",
          { scopeId },
          "Scope deletion preview ready.",
        ),
      ),
    );
  }
  async function removeScope() {
    if (!ready) return;
    setError(undefined);
    const result = await onDelete(
      "admin.scope.delete",
      { scopeId, confirmedName: confirmation },
      "Scope and its memories deleted.",
    ).catch((failure: unknown) => {
      setError(dashboardErrorMessage(failure));
      return undefined;
    });
    if (result) {
      setPreview(undefined);
      setConfirmation("");
    }
  }
  const references = asRecord(preview?.references);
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
            {asRecord(preview.logScope) && (
              <p>
                Deleting this Scope also deletes its log and all records in that
                log.
              </p>
            )}
            <div className="info-grid compact">
              <InfoItem
                label="Directories"
                value={
                  Array.isArray(references?.directoryPaths)
                    ? references.directoryPaths.length
                    : 0
                }
              />
              <InfoItem
                label="Pending sessions"
                value={
                  Array.isArray(references?.pendingSessionIds)
                    ? references.pendingSessionIds.length
                    : 0
                }
              />
            </div>
            <label className="field">
              Type {stringValue(preview.name, name)} to confirm deletion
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
