import {
  adminOperationSchemas,
  type AdminOperationOutput,
} from "@memnive/contracts";
import {
  useEffect,
  useEffectEvent,
  useRef,
  useState,
  type ReactNode,
} from "react";
import { invokeValue, type DashboardApi, type JsonRecord } from "./api.js";
import { IconButton } from "./icon-button.js";
import { dashboardErrorMessage } from "./read-messages.js";
import { ErrorState, LoadingState } from "./view-shared.js";

type Method = Extract<
  keyof typeof adminOperationSchemas,
  `admin.persona.${string}`
>;
export type Persona =
  AdminOperationOutput<"admin.persona.inventory">["personas"][number];
export interface Target {
  api: DashboardApi;
  personaId: string;
}

export function readPersona<M extends Method>(
  api: DashboardApi,
  method: M,
  input: ReturnType<(typeof adminOperationSchemas)[M]["input"]["parse"]>,
  signal: AbortSignal,
): Promise<AdminOperationOutput<M>>;
export async function readPersona(
  api: DashboardApi,
  method: Method,
  input: JsonRecord,
  signal: AbortSignal,
) {
  const value = await invokeValue(api, method, input, { signal });
  signal.throwIfAborted();
  const result = adminOperationSchemas[method].output.safeParse(value);
  if (
    !result.success ||
    // Usage rows do not name the persona they were asked for.
    (input.personaId !== undefined &&
      method !== "admin.persona.usage.show" &&
      (!("personaId" in result.data) ||
        result.data.personaId !== input.personaId)) ||
    (input.beliefId !== undefined &&
      (!("beliefId" in result.data) ||
        result.data.beliefId !== input.beliefId)) ||
    (input.inputId !== undefined &&
      (!("item" in result.data) ||
        (result.data.item !== null &&
          result.data.item.inputId !== input.inputId)))
  ) {
    throw new Error("Invalid persona response.");
  }
  return result.data;
}

// The owner is keyed by persona and tab. Unmounting also cancels reads started by a click.
export function usePersonaRequest<T>(
  initial?: (signal: AbortSignal) => Promise<T>,
) {
  const active = useRef<AbortController | undefined>(undefined);
  const [data, setData] = useState<T>();
  const [error, setError] = useState<string>();
  const [busy, setBusy] = useState(!!initial);
  async function run(read: (signal: AbortSignal) => Promise<T>, keep = false) {
    active.current?.abort();
    const controller = new AbortController();
    active.current = controller;
    setBusy(true);
    setError(undefined);
    if (!keep) setData(undefined);
    try {
      const result = await read(controller.signal);
      if (!controller.signal.aborted) setData(result);
    } catch (failure) {
      if (!controller.signal.aborted) setError(dashboardErrorMessage(failure));
    } finally {
      if (!controller.signal.aborted) setBusy(false);
    }
  }
  const start = useEffectEvent(() => {
    if (initial) void run(initial);
  });
  useEffect(() => {
    start();
    return () => active.current?.abort();
  }, []);
  const status = error ? (
    <ErrorState message={error} />
  ) : busy ? (
    <LoadingState message="Loading…" />
  ) : null;
  return { data, busy, run, status };
}

interface PageProps<T, C extends string | number> {
  read: (
    signal: AbortSignal,
    cursor?: C,
  ) => Promise<{ items: T[]; nextCursor: C | null }>;
  children: (items: T[]) => ReactNode;
}

export function DisclosurePages<T, C extends string | number>({
  label,
  summary,
  epoch,
  ...pages
}: PageProps<T, C> & {
  label: string;
  summary: ReactNode;
  /** Another value reads the pages of an open disclosure again. */
  epoch: number;
}) {
  const [open, setOpen] = useState(false);
  return (
    <details
      className="disclosure persona-entry"
      aria-label={label}
      onToggle={(event) => setOpen(event.currentTarget.open)}
    >
      <summary>{summary}</summary>
      {open && <Pages key={epoch} {...pages} />}
    </details>
  );
}

export function Pages<T, C extends string | number>({
  read,
  children,
}: PageProps<T, C>) {
  const { data, status, run, busy } = usePersonaRequest((signal) =>
    read(signal),
  );
  const cursor = data?.nextCursor;
  return (
    <>
      {data && children(data.items)}
      {status}
      {data && cursor != null && (
        <div className="button-row">
          <IconButton
            icon="more"
            className="button secondary"
            label="Load more"
            disabled={busy}
            onClick={() =>
              void run(async (signal) => {
                const page = await read(signal, cursor);
                return { ...page, items: [...data.items, ...page.items] };
              }, true)
            }
          />
        </div>
      )}
    </>
  );
}

export function Choices<T extends string>({
  label,
  options,
  value,
  onChange,
}: {
  label: string;
  options: readonly T[];
  value: T;
  onChange: (value: T) => void;
}) {
  return (
    <div className="seg" role="group" aria-label={label}>
      {options.map((option) => (
        <button
          className="button"
          type="button"
          key={option}
          aria-pressed={value === option}
          onClick={() => onChange(option)}
        >
          {option}
        </button>
      ))}
    </div>
  );
}
