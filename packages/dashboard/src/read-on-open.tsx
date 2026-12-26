import {
  useEffect,
  useEffectEvent,
  useState,
  type ReactElement,
  type ReactNode,
} from "react";
import { dashboardErrorMessage } from "./read-messages.js";
import { ErrorState, LoadingState } from "./view-shared.js";

/** A disclosure that reads its items when it is opened, and keeps them.
 *  Opening it again after a failure reads them again. */
export function ReadOnOpen<T>({
  className = "",
  label,
  summary,
  read,
  children,
}: {
  readonly className?: string;
  readonly label?: string;
  /** Its line of text; the items are there once they are read. */
  readonly summary: (items?: readonly T[]) => ReactNode;
  readonly read: (signal: AbortSignal) => Promise<readonly T[]>;
  readonly children: (items: readonly T[]) => ReactNode;
}): ReactElement {
  const [open, setOpen] = useState(false);
  const [items, setItems] = useState<readonly T[]>();
  const [error, setError] = useState<string>();
  const load = useEffectEvent(async (signal: AbortSignal) => {
    if (items) return;
    try {
      const result = await read(signal);
      if (!signal.aborted) setItems(result);
    } catch (failure: unknown) {
      if (!signal.aborted) setError(dashboardErrorMessage(failure));
    }
  });
  useEffect(() => {
    if (!open) return;
    const controller = new AbortController();
    void load(controller.signal);
    return () => {
      controller.abort();
      setError(undefined);
    };
  }, [open]);
  return (
    <details
      className={`disclosure ${className}`}
      aria-label={label}
      onToggle={(event) => setOpen(event.currentTarget.open)}
    >
      <summary>{summary(items)}</summary>
      {items ? (
        children(items)
      ) : error ? (
        <ErrorState message={error} />
      ) : (
        <LoadingState message="Loading…" />
      )}
    </details>
  );
}
