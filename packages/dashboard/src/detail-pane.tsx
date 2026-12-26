import {
  useEffect,
  useRef,
  useState,
  type CSSProperties,
  type ReactElement,
  type RefObject,
} from "react";
import { IconButton } from "./icon-button.js";

/** Folds a details pane to a strip at the edge, and opens it again. */
export function DetailsFoldButton({
  folded,
  onToggle,
}: {
  readonly folded: boolean;
  readonly onToggle: () => void;
}): ReactElement {
  return (
    <IconButton
      className="button ghost details-fold"
      icon={folded ? "panelShow" : "panelHide"}
      label={folded ? "Show details" : "Hide details"}
      aria-expanded={!folded}
      onClick={onToggle}
    />
  );
}

function stored(key: string): number | undefined {
  try {
    const value = Number(window.localStorage.getItem(key));
    return value > 0 ? value : undefined;
  } catch {
    return undefined;
  }
}

/**
 * The width of one of two panes that share a row, set by dragging the divider
 * between them and kept across visits.
 *
 * `side` is the pane the width belongs to: the one at the start of the row or
 * the one at its end. `least` is its smallest width and `rest` the smallest
 * width left to the other pane.
 */
export function usePaneSize({
  name,
  side,
  initial,
  least,
  rest,
}: {
  readonly name: string;
  readonly side: "start" | "end";
  readonly initial: number;
  readonly least: number;
  readonly rest: number;
}): {
  readonly ref: RefObject<HTMLDivElement | null>;
  readonly style: CSSProperties;
  readonly resizer: ReactElement;
} {
  const key = `memnive-pane-${name}`;
  const ref = useRef<HTMLDivElement>(null);
  const [size, setSize] = useState(() => stored(key) ?? initial);
  const [dragging, setDragging] = useState(false);
  // The row's width bounds the pane; a row that is not laid out has none.
  const [row, setRow] = useState(0);
  useEffect(() => {
    const element = ref.current;
    if (!element || !("ResizeObserver" in window)) return;
    const observer = new ResizeObserver(([entry]) => {
      if (entry) setRow(entry.contentRect.width);
    });
    observer.observe(element);
    return () => observer.disconnect();
  }, []);
  const most = row ? Math.max(least, Math.floor(row - rest)) : Infinity;
  const shown = Math.max(least, Math.min(size, most));
  function keep(next: number) {
    const value = Math.round(Math.min(Math.max(next, least), most));
    setSize(value);
    try {
      if (value === initial) window.localStorage.removeItem(key);
      else window.localStorage.setItem(key, String(value));
    } catch {
      // The width still applies to this visit when storage is unavailable.
    }
  }
  function drag(x: number) {
    const row = ref.current?.getBoundingClientRect();
    if (row) keep(side === "end" ? row.right - x : x - row.left);
  }
  // An arrow key moves the divider the way the arrow points.
  const step = side === "end" ? -16 : 16;
  return {
    ref,
    style: { "--pane-size": `${shown}px` } as CSSProperties,
    resizer: (
      <div
        className="pane-resizer"
        role="separator"
        aria-orientation="vertical"
        aria-label="Resize details"
        aria-valuenow={shown}
        aria-valuemin={least}
        aria-valuemax={Number.isFinite(most) ? most : shown}
        tabIndex={0}
        data-dragging={dragging}
        onPointerDown={(event) => {
          event.preventDefault();
          event.currentTarget.setPointerCapture?.(event.pointerId);
          setDragging(true);
        }}
        onPointerMove={(event) => {
          if (dragging) drag(event.clientX);
        }}
        onPointerUp={() => setDragging(false)}
        onPointerCancel={() => setDragging(false)}
        onDoubleClick={() => keep(initial)}
        onKeyDown={(event) => {
          if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") return;
          event.preventDefault();
          keep(shown + (event.key === "ArrowRight" ? step : -step));
        }}
      />
    ),
  };
}
