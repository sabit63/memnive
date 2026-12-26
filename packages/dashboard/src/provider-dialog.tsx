import {
  useEffect,
  useId,
  useRef,
  useState,
  type ComponentPropsWithoutRef,
  type ReactNode,
} from "react";
import { asRecord, stringValue, type JsonRecord } from "./api.js";
import { IconButton } from "./icon-button.js";
import { ModelDialog } from "./model-dialog.js";
import { PanelHeading } from "./panel-heading.js";
import {
  endpointPattern,
  changes,
  changesOrigin,
  hasSavedKey,
  isVector,
  needsKeyDecision,
  numbers,
  shown,
  trial,
  type Edit,
  type Entry,
  type FieldName,
  type NumberName,
} from "./provider-edit.js";

/** Stands in the field for the saved key, which the Worker never sends. */
const SAVED_KEY = "•".repeat(12);

/** Says what stands out about a Provider, beside its name. */
export function Mark({ children }: { readonly children: string }) {
  return <span className="provider-mark">{children}</span>;
}

/** A required number with a mark that explains it when pointed at or focused. */
function ExplainedField({
  label,
  help,
  ...input
}: ComponentPropsWithoutRef<"input"> & {
  readonly label: string;
  readonly help: string;
}) {
  const id = useId();
  return (
    <div className="field explained-field">
      <span>
        <label htmlFor={id}>{label}</label>
        <button
          type="button"
          className="help-mark"
          aria-label={`About ${label}`}
          aria-describedby={`${id}-help`}
        >
          ?
        </button>
        <span className="help-text" role="tooltip" id={`${id}-help`}>
          {help}
        </span>
      </span>
      <input {...input} id={id} type="number" required />
    </div>
  );
}

/** The settings of one Vector Provider or AI model. Both get the same dialog;
 *  what only a Vector Provider has is left out for a model. What is typed is
 *  handed on at once and stays when the dialog closes. */
export function ProviderDialog({
  entry,
  endpoint,
  inUse,
  report,
  busy,
  waiting,
  tested,
  onEdit,
  onLeave,
  onDiscard,
  onTest,
  onRemove,
  onClose,
  children,
}: {
  readonly entry: Entry;
  /** Where an AI model is, which is not a setting. */
  readonly endpoint?: unknown;
  readonly inUse: boolean;
  /** Opened because a field does not hold what the Worker can take. */
  readonly report: boolean;
  readonly busy: boolean;
  /** Nothing can be sent: a request or a read of its result is under way. */
  readonly waiting: boolean;
  /** What the last test found. */
  readonly tested?: string;
  readonly onEdit: (edit: Edit) => void;
  /** A field is left. */
  readonly onLeave: () => void;
  readonly onDiscard: () => void;
  readonly onTest: (input: JsonRecord) => void;
  readonly onRemove: () => void;
  readonly onClose: () => void;
  /** What went wrong. */
  readonly children?: ReactNode;
}) {
  const { settings, registered, holder, edit } = entry;
  const vector = isVector(entry);
  const name = vector && !registered ? "Add Vector Provider" : entry.name;
  const changed = changes(entry).length > 0;
  const [confirm, setConfirm] = useState(false);
  const question = useId();
  const form = useRef<HTMLFormElement>(null);
  useEffect(() => {
    if (report) form.current?.reportValidity();
  }, [report]);

  const field = (name: FieldName) => ({
    name,
    value: shown(entry, name),
    onChange: (event: { readonly target: { readonly value: string } }) =>
      onEdit({ [name]: event.target.value }),
  });
  const number = (name: NumberName) => {
    const { min, max } = numbers[name];
    return { ...field(name), min, max };
  };

  return (
    <ModelDialog label={name} busy={busy} onClose={onClose}>
      <form
        ref={form}
        className="detail-stack provider-form"
        onSubmit={(event) => event.preventDefault()}
      >
        <PanelHeading
          title={
            <h2>
              {name}
              {inUse && <Mark>In use</Mark>}
            </h2>
          }
        />
        {children}
        <fieldset
          className="detail-stack"
          disabled={waiting || confirm}
          onBlur={onLeave}
        >
          {vector && (
            <label className="field">
              Provider ID
              <input
                {...field("providerId")}
                placeholder="Same as the model ID"
                // The ID names the Provider for good.
                disabled={registered}
              />
            </label>
          )}
          <label className="field">
            Model ID
            <input
              {...(vector
                ? field("modelId")
                : { value: stringValue(settings.model, "") })}
              maxLength={256}
              required
              disabled={!vector}
            />
          </label>
          <label className="field">
            Endpoint
            <input
              {...(vector
                ? field("endpoint")
                : { value: stringValue(endpoint, "") })}
              type="url"
              pattern={endpointPattern}
              required
              disabled={!vector}
            />
          </label>
          {vector && (
            <label className="field">
              Timeout (seconds)
              <input {...number("timeoutSeconds")} type="number" required />
            </label>
          )}
          <label className="field">
            API key
            <input
              type="password"
              autoComplete="off"
              maxLength={16384}
              pattern={edit.apiKey ? "[!-~]+" : undefined}
              placeholder={
                changesOrigin(entry)
                  ? "None"
                  : stringValue(
                      asRecord(holder?.credential)?.variableName,
                      "None",
                    )
              }
              value={edit.apiKey ?? (hasSavedKey(entry) ? SAVED_KEY : "")}
              onChange={(event) =>
                onEdit({ apiKey: event.target.value.replace(/[•\s]/gu, "") })
              }
            />
          </label>
          {needsKeyDecision(entry) && (
            <p role="alert">
              Replace or clear the saved API key for the new endpoint.
            </p>
          )}
          {changesOrigin(entry) && holder?.credential !== undefined && (
            <p>
              The new endpoint will not use the previous environment variable.
            </p>
          )}
          {vector && (
            <details
              className="disclosure"
              // A field out of sight cannot say what is wrong with it.
              onInvalidCapture={(event) => {
                event.currentTarget.open = true;
              }}
            >
              <summary>Details</summary>
              <div className="form-grid">
                <ExplainedField
                  label="Maximum characters"
                  help="The most characters one Vector covers. Longer text is split. Keep it within what the model accepts."
                  {...number("maxChars")}
                />
                <ExplainedField
                  label="Minimum similarity"
                  help="How close in meaning a record must be for a search to find it, from 0 to 1. Higher finds fewer. Records that contain the words are found either way."
                  {...number("minSimilarity")}
                  step="any"
                />
                <ExplainedField
                  label="Minimum Entity similarity"
                  help="How close the names or descriptions of two Entities must be for the AI to check whether they are the same, from 0 to 1. Higher checks fewer."
                  {...number("entityMinSimilarity")}
                  step="any"
                />
              </div>
            </details>
          )}
        </fieldset>
        {confirm ? (
          <>
            <p id={question}>Remove {name}? The ID cannot be used again.</p>
            <div className="button-row dialog-actions">
              <IconButton
                className="button secondary"
                icon="previous"
                label="Back"
                aria-describedby={question}
                autoFocus
                onClick={() => setConfirm(false)}
              />
              <IconButton
                className="button danger"
                icon="trash"
                label="Remove"
                disabled={waiting}
                onClick={() => {
                  // A failure leaves the fields open to be corrected.
                  setConfirm(false);
                  onRemove();
                }}
              />
            </div>
          </>
        ) : (
          <div className="button-row dialog-actions">
            {vector && registered && (
              <IconButton
                className="button ghost destructive"
                icon="trash"
                label={inUse ? `${name} is in use` : "Remove"}
                disabled={waiting || inUse}
                onClick={() => setConfirm(true)}
              />
            )}
            {tested && (
              <p className="test-result" role="status">
                {tested}
              </p>
            )}
            <IconButton
              className="button secondary"
              icon="restore"
              label="Discard changes"
              disabled={waiting || !changed}
              onClick={onDiscard}
            />
            <IconButton
              className="button secondary"
              icon="play"
              label="Test"
              disabled={waiting || needsKeyDecision(entry)}
              onClick={() => {
                if (!form.current?.reportValidity()) return;
                // As registered, the result is also recorded on the Provider.
                onTest(
                  changed || !registered
                    ? trial(entry)
                    : { providerId: settings.providerId },
                );
              }}
            />
          </div>
        )}
      </form>
    </ModelDialog>
  );
}
