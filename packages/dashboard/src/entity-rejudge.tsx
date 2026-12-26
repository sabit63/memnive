import { useRef, useState, type RefObject } from "react";
import { createPortal } from "react-dom";
import {
  embeddingNotice,
  knowledgeWriteRefused,
  staleKnowledgePreview,
  writeKnowledge,
  type KnowledgeActionProps,
  type KnowledgePreview,
  type KnowledgeSettings,
} from "./knowledge-change.js";
import { IconButton } from "./icon-button.js";
import { ModelDialog } from "./model-dialog.js";
import { ErrorState, LoadingState } from "./view-shared.js";
import { PanelHeading } from "./panel-heading.js";
import { dashboardErrorMessage } from "./read-messages.js";

const method = "admin.knowledge.rejudge";
type Preview = KnowledgePreview<typeof method>;
type Dialog =
  | { kind: "closed" }
  | (KnowledgeSettings & { kind: "previewing" })
  | (KnowledgeSettings & { kind: "failed"; message: string })
  | (KnowledgeSettings & { kind: "confirm" | "executing"; preview: Preview });

/** Has the selected model compare the Scope's Entities again. */
export function EntityRejudge({
  api,
  scopeId,
  name,
  model,
  count,
  revision,
  scopesPanel,
  onRefreshSettings,
  onMutation,
}: KnowledgeActionProps & {
  scopesPanel: RefObject<HTMLElement | null>;
}) {
  const [dialog, setDialog] = useState<Dialog>({ kind: "closed" });
  const opener = useRef<HTMLButtonElement>(null);

  function failed(opened: KnowledgeSettings, error: unknown): Dialog {
    const stale = staleKnowledgePreview(error);
    if (stale) onRefreshSettings();
    const message = stale
      ? "Settings changed since loading. Try again."
      : dashboardErrorMessage(error);
    return { ...opened, kind: "failed", message };
  }

  async function open() {
    if (revision === undefined) return;
    const opened = { revision, model };
    const previewing = { ...opened, kind: "previewing" } as const;
    setDialog(previewing);
    let next: Dialog;
    try {
      const preview = await writeKnowledge(api, method, revision, {
        scopeId,
        mode: "preview",
      });
      next = { ...opened, kind: "confirm", preview };
    } catch (error) {
      next = failed(opened, error);
    }
    // The answer may arrive after the dialog was closed.
    setDialog((current) => (current === previewing ? next : current));
  }

  async function execute() {
    if (dialog.kind !== "confirm") return;
    const { revision: sent, model: shown, preview } = dialog;
    const opened = { revision: sent, model: shown };
    setDialog({ ...dialog, kind: "executing" });
    try {
      await writeKnowledge(api, method, opened.revision, {
        scopeId,
        mode: "execute",
        confirmation: preview.confirmation,
      });
    } catch (error) {
      setDialog(
        knowledgeWriteRefused(error)
          ? failed(opened, error)
          : {
              ...opened,
              kind: "failed",
              message:
                "The response did not arrive. Check Overview before comparing again.",
            },
      );
      return;
    }
    setDialog({ kind: "closed" });
    onMutation(`Comparing Entities again in ${name}.`);
  }

  const trigger = (
    <IconButton
      ref={opener}
      icon="compare"
      className="button secondary"
      label="Compare Entities again"
      text={count}
      disabled={revision === undefined || dialog.kind !== "closed"}
      onClick={() => void open()}
    />
  );
  if (dialog.kind === "closed") return trigger;

  // A pending preview can be dismissed: open() ignores a late answer.
  const busy = dialog.kind === "executing";
  return (
    <>
      {trigger}
      {createPortal(
        <ModelDialog
          label="Confirm comparing Entities again"
          busy={busy}
          returnFocusRef={busy || revision === undefined ? scopesPanel : opener}
          onClose={() => setDialog({ kind: "closed" })}
        >
          <PanelHeading title="Compare Entities again?" />
          {dialog.kind === "previewing" && (
            <LoadingState message="Loading comparison preview…" />
          )}
          {dialog.kind === "failed" && <ErrorState message={dialog.message} />}
          {(dialog.kind === "confirm" || dialog.kind === "executing") && (
            <>
              <p>
                {name} · {dialog.preview.entities.toLocaleString()}{" "}
                {dialog.preview.entities === 1 ? "Entity" : "Entities"} ·{" "}
                {dialog.model ?? "AI off"}
              </p>
              {dialog.preview.notices.some(
                ({ code }) => code === "EMBEDDING_REQUIRED",
              ) && <p className="notice-card">{embeddingNotice}</p>}
              <div className="button-row dialog-actions">
                <IconButton
                  icon="check"
                  label="Compare again"
                  disabled={busy}
                  onClick={() => void execute()}
                />
              </div>
            </>
          )}
        </ModelDialog>,
        document.body,
      )}
    </>
  );
}
