import {
  adminOperationSchemas,
  type AdminOperationOutput,
} from "@memnive/contracts";
import { useEffect, useState } from "react";
import {
  invokeAllPages,
  stringValue,
  type DashboardApi,
  type JsonRecord,
} from "./api.js";
import { IconButton } from "./icon-button.js";
import { ModelDialog } from "./model-dialog.js";
import { PanelHeading } from "./panel-heading.js";
import { dashboardErrorMessage } from "./read-messages.js";
import {
  type DataWrite,
  EmptyState,
  ErrorState,
  LoadingState,
  formatBytes,
  formatDate,
  itemsValue,
} from "./view-shared.js";

const restoreSchema = adminOperationSchemas["admin.backup.restore"].output;
type Restore = AdminOperationOutput<"admin.backup.restore">;
type Plan = Extract<Restore, { status: "planned" }>;

export function BackupsView({
  api,
  refresh,
  busy,
  onRetry,
  onDataAction,
}: {
  api: DashboardApi;
  refresh: number;
  busy: boolean;
  onRetry: () => void;
  onDataAction: DataWrite;
}) {
  const [data, setData] = useState<JsonRecord>({});
  useEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    void invokeAllPages(
      api,
      "admin.backup.list",
      { limit: 100 },
      { signal },
    ).then(
      (backups) => {
        if (!signal.aborted) setData({ backups });
      },
      (error: unknown) => {
        if (!signal.aborted)
          setData({ backupsError: dashboardErrorMessage(error) });
      },
    );
    return () => {
      controller.abort();
    };
  }, [api, refresh]);
  const backups = itemsValue(data.backups);
  const [selectedBackupId, setSelectedBackupId] = useState("");
  const [confirmation, setConfirmation] = useState<{
    plan: Plan;
    configRevision: number;
  }>();
  const [warning, setWarning] = useState("");
  const [removal, setRemoval] = useState<{ backupId: string; name: string }>();
  async function remove() {
    if (!removal) return;
    await onDataAction(
      "admin.backup.delete",
      { backupId: removal.backupId },
      "Backup deleted.",
      "latest",
    );
    setRemoval(undefined);
  }
  async function previewRestore(backupId: string) {
    setSelectedBackupId(backupId);
    setWarning("");
    const result = await onDataAction(
      "admin.backup.restore",
      { backupId, dryRun: true },
      "Restore ready to confirm.",
      "latest",
    );
    if (!result) return;
    const plan = restoreSchema.safeParse(result.value).data;
    if (
      plan?.status !== "planned" ||
      plan.backup.backupId !== backupId ||
      ("configRevision" in plan &&
        plan.configRevision !== result.configRevision)
    ) {
      setWarning(
        "The restore preview could not be verified. Refresh and try again.",
      );
      return;
    }
    setConfirmation({ plan, configRevision: result.configRevision });
  }

  async function restore() {
    if (!confirmation) return;
    const { plan, configRevision } = confirmation;
    const { backupId } = plan.backup;
    const result = await onDataAction(
      "admin.backup.restore",
      {
        backupId,
        confirmedBackupId: backupId,
        ...("manifestDigest" in plan
          ? {
              expectedConfigRevision: plan.configRevision,
              confirmedManifestDigest: plan.manifestDigest,
            }
          : {}),
      },
      "Backup restored.",
      configRevision,
    );
    const restored = restoreSchema.safeParse(result?.value).data;
    if (restored?.status === "restored") {
      setWarning(
        (restored.notices ?? [])
          .map(({ code, values }) => {
            if (code === "BUNDLE_CLEANUP_PENDING")
              return "The bundle was restored. Cleanup is pending. Restart the Worker to finish cleanup. Do not repeat the restore.";
            if (code === "PERSONA_SCOPE_CLEANUP_FAILED")
              return "Some private persona Scopes could not be removed from the restored database.";
            if (code === "DAMAGED_DATABASE_PRESERVED")
              return `The damaged database was preserved at ${stringValue(values.path)}.`;
            if (code === "INCOMPLETE_PERSONAS_PRESERVED")
              return `The incomplete persona archive was preserved at ${stringValue(values.path)}.`;
            if (code === "DAMAGED_PERSONAS_PRESERVED")
              return `The previous database and persona files were preserved at ${stringValue(values.path)}.`;
            return code;
          })
          .join(" "),
      );
    }
    setConfirmation(undefined);
  }
  return (
    <>
      {warning && (
        <p className="notice-card" role="alert">
          {warning}
        </p>
      )}
      <div className="panel">
        {typeof data.backupsError === "string" ? (
          <ErrorState message={data.backupsError} onRetry={onRetry} />
        ) : data.backups === undefined ? (
          <LoadingState message="Loading backups…" />
        ) : backups.length === 0 ? (
          <EmptyState title="No backups" />
        ) : (
          <div className="table-wrap">
            <table className="list data-table stack-table backup-table">
              <thead>
                <tr>
                  <th>Created</th>
                  <th>Backup</th>
                  <th>Format</th>
                  <th className="numeric">Size</th>
                  <th aria-label="Restore" />
                  <th aria-label="Delete" />
                </tr>
              </thead>
              <tbody>
                {backups.map((item, index) => {
                  const backupId = stringValue(item.backupId, "");
                  const unreadable = item.status === "corrupt";
                  const name = unreadable
                    ? `Unreadable (${backupId})`
                    : formatDate(item.createdAt);
                  return (
                    <tr
                      key={`${backupId}:${index}`}
                      data-selected={backupId === selectedBackupId}
                    >
                      <td className="break">{name}</td>
                      <td data-label="Backup">
                        {unreadable
                          ? "—"
                          : item.kind === "pre-restore"
                            ? "Pre-restore"
                            : "Manual"}
                      </td>
                      <td data-label="Format">
                        {unreadable
                          ? "—"
                          : item.format === "local-bundle"
                            ? `Local bundle · ${String(item.personaCount)} ${item.personaCount === 1 ? "persona" : "personas"}`
                            : item.includesScopePermissions
                              ? "Database + Scope permissions"
                              : "Database only"}
                      </td>
                      <td className="numeric" data-label="Size">
                        {unreadable ? "—" : formatBytes(item.bytes)}
                      </td>
                      <td className="row-action">
                        {!unreadable && (
                          <IconButton
                            className="button ghost"
                            type="button"
                            data-action="backup-restore-check"
                            disabled={busy}
                            onClick={() => void previewRestore(backupId)}
                            icon="restore"
                            label="Restore backup"
                          />
                        )}
                      </td>
                      <td className="row-action">
                        <IconButton
                          className="button ghost destructive"
                          disabled={busy}
                          onClick={() => setRemoval({ backupId, name })}
                          icon="trash"
                          label="Delete backup"
                        />
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        )}
      </div>
      {confirmation && (
        <ModelDialog
          label="Restore backup?"
          busy={busy}
          onClose={() => setConfirmation(undefined)}
        >
          <PanelHeading title="Restore backup?" />
          <RestorePreview plan={confirmation.plan} />
          <div className="button-row dialog-actions">
            <IconButton
              className="button danger"
              withLabel
              data-action="backup-restore"
              icon="restore"
              label="Confirm restore"
              disabled={busy}
              onClick={() => void restore()}
            />
          </div>
        </ModelDialog>
      )}
      {removal && (
        <ModelDialog
          label="Delete backup?"
          busy={busy}
          onClose={() => setRemoval(undefined)}
        >
          <PanelHeading title="Delete backup?" />
          <p>Deletes the backup {removal.name}. It cannot be restored.</p>
          <div className="button-row dialog-actions">
            <IconButton
              className="button danger"
              withLabel
              icon="trash"
              label="Confirm delete"
              disabled={busy}
              onClick={() => void remove()}
            />
          </div>
        </ModelDialog>
      )}
    </>
  );
}

function RestorePreview({ plan }: { plan: Plan }) {
  const forgotten = plan.notices.some(
    ({ code }) => code === "FORGOTTEN_MEMORIES_RETURN",
  )
    ? " Memories forgotten since the backup will return."
    : "";
  if (!("manifestDigest" in plan)) {
    const changes = plan.scopePermissionReplacement;
    if (!changes) return <p>Restore replaces the database.{forgotten}</p>;
    return (
      <>
        <p>
          Restore replaces the database and overwrites all current Scope
          permissions.{forgotten}
        </p>
        <p>
          Scope permissions: {changes.added} added, {changes.changed} changed,{" "}
          {changes.removed} removed.
        </p>
      </>
    );
  }
  const generation = plan.generationModel
    ? `the currently selected generation model ${plan.generationModel}.`
    : "the generation model you select later. No generation model is selected yet.";
  const vector = plan.vectorProvider
    ? `the currently selected Vector provider ${plan.vectorProvider.providerId} at ${plan.vectorProvider.endpoint} (model ${plan.vectorProvider.model}).`
    : "the Vector provider you select later. No Vector provider is selected yet.";
  return (
    <>
      <p>
        Restore replaces the database, all local personas, queued conversations
        and Scope permissions.{forgotten}
      </p>
      <p>
        Current personas: {plan.currentPersonas.join(", ") || "None"} (selected:{" "}
        {plan.currentPersonaId ?? "None"})
      </p>
      <p>
        Restored personas: {plan.restoredPersonas.join(", ") || "None"}{" "}
        (selected: {plan.restoredPersonaId ?? "None"})
      </p>
      {plan.restoredLearning.length > 0 && (
        <p>
          Learning will be enabled for {plan.restoredLearning.join(", ")}.
          Learning will send conversations and thoughts to {generation}
        </p>
      )}
      {plan.restoredEmbedding.length > 0 && (
        <p>
          Embedding will be enabled for {plan.restoredEmbedding.join(", ")}.
          Embedding will send background texts and every message (including
          inspection queries) to {vector}
        </p>
      )}
      {plan.restoredWorkBoundary.length > 0 && (
        <p>
          The technical work boundary will be enabled for{" "}
          {plan.restoredWorkBoundary.join(", ")}.
        </p>
      )}
      {plan.restoredScopeGeneration.length > 0 && (
        <p>
          Restoring Scope permissions for{" "}
          {plan.restoredScopeGeneration.join(", ")} enables generation. Memories
          and related knowledge will be sent to {generation}
        </p>
      )}
      {plan.restoredScopeEmbedding.length > 0 && (
        <p>
          Restoring Scope permissions for{" "}
          {plan.restoredScopeEmbedding.join(", ")} enables embedding. Memories,
          related knowledge and search queries will be sent to {vector}
        </p>
      )}
    </>
  );
}
