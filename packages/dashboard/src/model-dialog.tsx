import {
  useEffect,
  useLayoutEffect,
  useRef,
  type ReactElement,
  type ReactNode,
  type RefObject,
} from "react";
import { IconButton } from "./icon-button.js";
import { focusableElements } from "./view-shared.js";

/**
 * Focus management for the model dialog.
 *
 * The form inside carries its own visible heading, so the dialog is named
 * by `label` instead of repeating it.
 */
export function ModelDialog({
  label,
  busy,
  onClose,
  returnFocusRef,
  children,
}: {
  readonly label: string;
  /** While a request is in flight the dialog cannot be dismissed. */
  readonly busy: boolean;
  readonly onClose: () => void;
  /**
   * Where focus goes when the dialog closes. The button that opens the dialog
   * is usually replaced while it is open, so the element focused at opening
   * is gone by then.
   */
  readonly returnFocusRef?: RefObject<HTMLElement | null>;
  readonly children: ReactNode;
}): ReactElement {
  const returnRef = useRef(returnFocusRef);
  returnRef.current = returnFocusRef;
  // Read before the dialog mounts: a field inside may take the focus at once.
  const openerRef = useRef<Element | null | undefined>(undefined);
  if (openerRef.current === undefined)
    openerRef.current = document.activeElement;
  const dialogRef = useRef<HTMLElement>(null);
  const closeRef = useRef(onClose);
  const busyRef = useRef(busy);
  closeRef.current = onClose;
  busyRef.current = busy;
  useLayoutEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        if (!busyRef.current) closeRef.current();
        return;
      }
      if (event.key !== "Tab") return;
      const dialog = dialogRef.current;
      if (!dialog) return;
      const focusable = focusableElements(dialog);
      const active = document.activeElement;
      // Where Tab would leave the dialog: from its edge, and from where a
      // request leaves the focus when it disables the focused button, which
      // is that button or the page behind the dialog.
      const leaving =
        !dialog.contains(active) ||
        active?.matches(":disabled") ||
        active === (event.shiftKey ? focusable[0] : focusable.at(-1)) ||
        (event.shiftKey && active === dialog);
      // Nothing takes focus while a request disables every control.
      const next = (event.shiftKey ? focusable.at(-1) : focusable[0]) ?? dialog;
      if (!leaving && next !== dialog) return;
      event.preventDefault();
      // A control far down a long dialog scrolls into view.
      next.focus({ preventScroll: next === dialog });
    };
    document.addEventListener("keydown", onKeyDown);
    return () => {
      document.removeEventListener("keydown", onKeyDown);
    };
  }, []);
  useEffect(() => {
    const returnFocus =
      openerRef.current instanceof HTMLElement ? openerRef.current : null;
    if (!dialogRef.current?.contains(document.activeElement))
      dialogRef.current?.focus({ preventScroll: true });
    return () => {
      // Refs of what replaced the dialog are attached before this runs.
      const target = returnRef.current?.current?.isConnected
        ? returnRef.current.current
        : returnFocus;
      if (target?.isConnected) target.focus({ preventScroll: true });
    };
  }, []);
  return (
    <div
      className="model-dialog-backdrop"
      role="presentation"
      onMouseDown={(event) => {
        if (event.target === event.currentTarget && !busy) onClose();
      }}
    >
      <section
        className="model-dialog"
        ref={dialogRef}
        role="dialog"
        aria-modal="true"
        aria-label={label}
        tabIndex={-1}
      >
        <div className="model-dialog-close">
          <IconButton
            className="button ghost close"
            type="button"
            disabled={busy}
            onClick={onClose}
            icon="close"
            label="Close dialog"
          />
        </div>
        <div className="model-dialog-body">{children}</div>
      </section>
    </div>
  );
}
