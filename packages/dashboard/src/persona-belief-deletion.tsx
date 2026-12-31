import {
  adminOperationSchemas,
  type AdminOperationOutput,
} from "@memnive/contracts";
import { useRef, type RefObject } from "react";
import { adminResultValue, DashboardApiError } from "./api.js";
import { IconButton } from "./icon-button.js";
import { ModelDialog } from "./model-dialog.js";
import { PanelHeading } from "./panel-heading.js";
import { readPersona, usePersonaRequest, type Target } from "./persona-read.js";

const method = "admin.persona.belief.delete";
type Deletion = AdminOperationOutput<typeof method>;

/** Previews the deletion of a learned belief, and deletes it once confirmed. */
export function BeliefDeletion({
  api,
  personaId,
  beliefId,
  busy: held,
  onSaving,
  onOutdated,
  onDeleted,
  onClose,
  returnFocusRef,
}: Target & {
  beliefId: number;
  /** A change is being saved, or the inventory is being read again. */
  busy: boolean;
  /** Told while the deletion is being saved. */
  onSaving: (saving: boolean) => void;
  /** Told when the beliefs on screen may be out of date. */
  onOutdated: () => void;
  onDeleted: () => void;
  onClose: () => void;
  returnFocusRef: RefObject<HTMLElement | null>;
}) {
  async function preview(signal: AbortSignal) {
    try {
      const plan = await readPersona(
        api,
        method,
        { personaId, beliefId, dryRun: true },
        signal,
      );
      if (!plan.dryRun || !target(plan))
        throw new Error("Invalid persona response.");
      return plan;
    } catch (error) {
      if (
        !signal.aborted &&
        error instanceof DashboardApiError &&
        ["NOT_FOUND", "CONFLICT", seedRejection].includes(error.code ?? "")
      )
        onOutdated();
      throw explained(error);
    }
  }
  const { data: plan, run, status, busy } = usePersonaRequest(preview);
  // A plan whose deletion failed is not offered again: it is previewed anew.
  const failed = !busy && status !== null;

  // Set at once, unlike the disabled button of the next render.
  const removing = useRef(false);

  async function remove(reviewed: Deletion) {
    const { stateVersion, personaGeneration } = reviewed;
    onSaving(true);
    try {
      if (reviewed.personaId !== personaId || reviewed.beliefId !== beliefId)
        throw new Error("Invalid persona response.");
      // The state version and the generation guard what was reviewed, so the
      // envelope takes the current configuration revision.
      const { result } = await api.invokeWriteAtLatestRevision(method, {
        personaId,
        beliefId,
        dryRun: false,
        expectedStateVersion: stateVersion,
        expectedPersonaGeneration: personaGeneration,
      });
      const deleted = adminOperationSchemas[method].output.safeParse(
        adminResultValue(result),
      );
      if (
        !deleted.success ||
        deleted.data.personaId !== personaId ||
        deleted.data.beliefId !== beliefId ||
        deleted.data.dryRun ||
        deleted.data.personaGeneration !== personaGeneration ||
        deleted.data.stateVersion !== stateVersion + 1 ||
        !target(deleted.data)
      )
        throw new Error("Invalid persona response.");
      onDeleted();
      return deleted.data;
    } catch (error) {
      // It can have been deleted even so, for example when the answer is lost.
      onOutdated();
      throw explained(error);
    } finally {
      removing.current = false;
      onSaving(false);
    }
  }

  return (
    <ModelDialog
      label="Delete belief?"
      busy={held}
      onClose={onClose}
      returnFocusRef={returnFocusRef}
    >
      <PanelHeading title="Delete belief?" />
      {plan && !failed && <DeletionPreview plan={plan} />}
      {status}
      <div className="button-row dialog-actions">
        {failed ? (
          <IconButton
            className="button secondary"
            withLabel
            icon="refresh"
            label="Preview again"
            disabled={held}
            onClick={() => void run(preview)}
          />
        ) : (
          <IconButton
            className="button danger"
            withLabel
            icon="trash"
            label="Confirm delete"
            disabled={!plan || busy || held}
            onClick={() => {
              if (!plan || removing.current) return;
              removing.current = true;
              void run(() => remove(plan), true);
            }}
          />
        )}
      </div>
    </ModelDialog>
  );
}

/** The Worker's code for a belief of the Seed. A persona made again can have
 *  one under the ID of a learned belief that is still on screen. */
const seedRejection = "INVALID_ARGUMENT";
function explained(error: unknown) {
  return error instanceof DashboardApiError && error.code === seedRejection
    ? new Error("This belief is part of the Seed and cannot be deleted.", {
        cause: error,
      })
    : error;
}

function target({ beliefId, deletedBeliefs }: Deletion) {
  return deletedBeliefs.find((belief) => belief.beliefId === beliefId);
}

function DeletionPreview({ plan }: { plan: Deletion }) {
  const belief = target(plan);
  const dependents = plan.deletedBeliefs.filter((item) => item !== belief);
  const heading = `Also deleted (${dependents.length})`;
  const counts = [
    counted(plan.links, "link"),
    counted(plan.replacements, "replacement"),
    counted(plan.exceptions, "exception"),
  ].filter(Boolean);
  return (
    <>
      <p className="persona-text">
        <strong>{belief?.statement}</strong>
      </p>
      {dependents.length > 0 && (
        <section>
          <h3>{heading}</h3>
          <ul className="persona-dependents" aria-label={heading}>
            {dependents.map((item) => (
              <li className="persona-entry persona-text" key={item.beliefId}>
                {item.statement}
              </li>
            ))}
          </ul>
        </section>
      )}
      {counts.length > 0 && (
        <p className="summary-note">{counts.join(" · ")}</p>
      )}
      <p className="summary-note">
        Conversations are kept.
        {plan.replacements > 0 && " Replaced beliefs may return."}
      </p>
    </>
  );
}

function counted(count: number, noun: string) {
  return count > 0 && `${count} ${noun}${count === 1 ? "" : "s"}`;
}
