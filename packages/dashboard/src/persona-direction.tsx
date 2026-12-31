import {
  adminOperationSchemas,
  type AdminOperationOutput,
} from "@memnive/contracts";
import { useId, useRef } from "react";
import { adminResultValue, DashboardApiError } from "./api.js";
import { IconButton } from "./icon-button.js";
import { readPersona, usePersonaRequest, type Target } from "./persona-read.js";
import { dashboardErrorMessage } from "./read-messages.js";
import {
  capitalize,
  EmptyState,
  ErrorState,
  formatDate,
  StatusBadge,
} from "./view-shared.js";

const method = "admin.persona.direction.update";
/** In Unicode scalars, as the Worker counts them, not in UTF-16 units. */
const limit = 2000;

type Direction = AdminOperationOutput<"admin.persona.direction.show">;
type Action = "set" | "clear" | "reset";

/** How the last change ended. It goes away with the state it is about. */
interface Outcome {
  message: string;
  failed: boolean;
  /** What was reviewed may be out of date: nothing is saved over it. */
  outdated: boolean;
  /** Reading the direction again can help. */
  reload: boolean;
  /** The text the outcome is about. Another text puts it away. */
  text: string;
}

interface Reviewed {
  direction: Direction;
  /** What a reset returns to. */
  seed: string | null;
  outcome?: Outcome;
}

/** Reads the learning direction, which the changes of it are based on. */
export function useDirection({ api, personaId }: Target) {
  async function read(signal: AbortSignal): Promise<Reviewed> {
    const [direction, { seed }] = await Promise.all([
      readPersona(api, "admin.persona.direction.show", { personaId }, signal),
      readPersona(api, "admin.persona.seed", { personaId }, signal),
    ]);
    return { direction, seed: seed.learning_direction ?? null };
  }
  const request = usePersonaRequest(read);
  return { ...request, reload: () => void request.run(read, true) };
}

/** Shows the direction the persona learns toward, and changes it. */
export function LearningDirection({
  api,
  personaId,
  request: { data, run, busy, status, reload },
  draft,
  setDraft,
  busy: held,
  onSaving,
  onChanged,
  onReload,
}: Target & {
  request: ReturnType<typeof useDirection>;
  /** Text that is not saved, kept while another tab shows. */
  draft: string | undefined;
  setDraft: (draft: string | undefined) => void;
  /** Another change is being saved or previewed. */
  busy: boolean;
  /** Told while a change is being saved. */
  onSaving: (saving: boolean) => void;
  /** Told when a change added to the history. */
  onChanged: () => void;
  /** Told when the direction is read again on request. */
  onReload: () => void;
}) {
  const feedbackId = useId();
  const problemId = useId();
  const countId = useId();
  // Set at once, unlike the disabled buttons of the next render.
  const saving = useRef(false);

  const direction = data?.direction;
  const override =
    direction?.source === "override" ? direction.statement : null;
  const text = draft ?? override ?? "";
  const count = Array.from(text).length;
  const input = (
    action: Action,
    { stateVersion, personaGeneration }: Direction,
  ) => ({
    personaId,
    action,
    ...(action === "set" && { statement: text }),
    expectedStateVersion: stateVersion,
    expectedPersonaGeneration: personaGeneration,
  });
  const problem = !text
    ? undefined
    : !text.trim()
      ? "Enter more than spaces."
      : count > limit
        ? `Shorten the text to ${limit.toLocaleString()} characters.`
        : direction &&
            !adminOperationSchemas[method].input.safeParse(
              input("set", direction),
            ).success
          ? "The text has characters that cannot be saved."
          : undefined;

  // After a failed read, what was read before may be out of date.
  const unread = !busy && status !== null;
  const outcome =
    data?.outcome && (data.outcome.outdated || data.outcome.text === text)
      ? data.outcome
      : undefined;
  const locked = busy || held || unread || !!outcome?.outdated;

  function update(action: Action) {
    if (!data || saving.current) return;
    saving.current = true;
    const { direction: reviewed, seed } = data;
    void run(async (signal) => {
      onSaving(true);
      try {
        // The state version and the generation guard what was reviewed, so the
        // envelope takes the current configuration revision.
        const { result } = await api.invokeWriteAtLatestRevision(
          method,
          input(action, reviewed),
        );
        const saved = adminOperationSchemas[method].output.safeParse(
          adminResultValue(result),
        );
        if (
          !saved.success ||
          saved.data.personaId !== personaId ||
          saved.data.personaGeneration !== reviewed.personaGeneration ||
          saved.data.source !== sources[action] ||
          (saved.data.changed
            ? saved.data.stateVersion <= reviewed.stateVersion
            : saved.data.stateVersion !== reviewed.stateVersion)
        )
          throw new Error("Invalid persona response.");
        const { changed, ...next } = saved.data;
        // The text of a removed override stays, so that it can be saved again.
        const kept = action !== "set" && text.trim() ? text : undefined;
        setDraft(kept);
        if (changed && !signal.aborted) onChanged();
        return {
          direction: next,
          seed,
          outcome: {
            message: [
              changed ? done[action] : "Nothing changed.",
              kept !== undefined && "Your text is kept as a draft.",
            ]
              .filter(Boolean)
              .join(" "),
            failed: false,
            outdated: false,
            reload: false,
            text:
              kept ??
              (next.source === "override" ? (next.statement ?? "") : ""),
          },
        };
      } catch (error) {
        return {
          direction: reviewed,
          seed,
          outcome: { ...explained(error, action), failed: true, text },
        };
      } finally {
        saving.current = false;
        onSaving(false);
      }
    }, true);
  }

  const reloadButton = (
    <IconButton
      className="button secondary"
      withLabel
      icon="refresh"
      label="Reload direction"
      disabled={busy || held}
      onClick={() => {
        reload();
        onReload();
      }}
    />
  );
  return (
    <section
      className="detail-stack persona-direction"
      aria-label="Learning direction"
    >
      <h3>Learning direction</h3>
      {!data || !direction ? (
        <>
          {status}
          {unread && reloadButton}
        </>
      ) : (
        <>
          <div className="button-row">
            <StatusBadge value={capitalize(direction.source)} />
            <small className="muted">
              {[
                direction.revision > 0 && `Revision ${direction.revision}`,
                direction.updatedAt && formatDate(direction.updatedAt),
              ]
                .filter(Boolean)
                .join(" · ")}
            </small>
          </div>
          {direction.statement === null ? (
            <EmptyState title="No learning direction" />
          ) : (
            <p className="persona-text">{direction.statement}</p>
          )}
          {direction.source !== "seed" && (
            <div>
              <span className="persona-meta">Seed direction</span>
              <p className="persona-text">{data.seed ?? "None"}</p>
            </div>
          )}
          <label className="field">
            Override
            <textarea
              rows={4}
              value={text}
              readOnly={busy || held}
              aria-invalid={!!problem}
              aria-describedby={`${countId} ${problemId} ${feedbackId}`}
              onChange={(event) => setDraft(event.target.value)}
            />
          </label>
          {/* Keeps its height, so that the buttons stay where they are. */}
          <div className="persona-direction-feedback">
            <div>
              <div id={feedbackId}>
                {status ??
                  (outcome?.failed ? (
                    <ErrorState message={outcome.message} />
                  ) : (
                    <p className="muted" role="status">
                      {outcome?.message}
                    </p>
                  ))}
              </div>
              {/* The text can be wrong however the last change ended. */}
              <p id={problemId} className="error-text" role="status">
                {problem}
              </p>
            </div>
            <small
              id={countId}
              className={count > limit ? "error-text" : "muted"}
            >
              {count.toLocaleString()} / {limit.toLocaleString()}
              <span className="visually-hidden"> characters</span>
            </small>
          </div>
          <div className="button-row">
            <IconButton
              withLabel
              icon="save"
              label="Save override"
              disabled={
                locked || !text.trim() || !!problem || text === override
              }
              onClick={() => update("set")}
            />
            <IconButton
              className="button secondary"
              withLabel
              icon="close"
              label="Clear"
              disabled={locked || direction.source === "cleared"}
              onClick={() => update("clear")}
            />
            <IconButton
              className="button secondary"
              withLabel
              icon="restore"
              label="Reset to seed"
              disabled={locked || direction.source === "seed"}
              onClick={() => update("reset")}
            />
            {(unread || outcome?.reload) && reloadButton}
          </div>
        </>
      )}
    </section>
  );
}

/** Where the direction comes from after each action. */
const sources: Record<Action, Direction["source"]> = {
  set: "override",
  clear: "cleared",
  reset: "seed",
};

const done: Record<Action, string> = {
  set: "Override saved.",
  clear: "Direction cleared.",
  reset: "Following the Seed.",
};

function explained(error: unknown, action: Action) {
  const failure = error instanceof DashboardApiError ? error : undefined;
  // Nothing was saved. The same change can be asked for once learning ends.
  if (failure?.reason === "PERSONA_BUSY")
    return {
      message: dashboardErrorMessage(error),
      outdated: false,
      reload: true,
    };
  // The Dashboard does not pass on why the Worker refused the values. What is
  // sent is already checked here, which leaves the room in the context.
  if (failure?.code === "INVALID_ARGUMENT")
    return {
      message:
        action === "set"
          ? "This does not fit in the persona's context. Shorten the text and save again."
          : "The Seed direction does not fit in the persona's context.",
      outdated: false,
      reload: false,
    };
  return {
    message:
      failure?.code === "CONFLICT"
        ? "The persona changed since this was loaded. Reload and review its direction."
        : dashboardErrorMessage(error),
    // It can have been saved even so, for example when the answer is lost.
    outdated: true,
    reload: true,
  };
}
