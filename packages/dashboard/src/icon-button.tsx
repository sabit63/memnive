import type { ComponentPropsWithRef } from "react";

const paths = {
  close: "m6 6 12 12M6 18 18 6",
  overview: "M3 3h7v7H3zM14 3h7v7h-7zM3 14h7v7H3zM14 14h7v7h-7z",
  search: "M10.5 3a7.5 7.5 0 1 0 0 15 7.5 7.5 0 0 0 0-15M16 16l5 5",
  usage: "M4 20h17M6 16v-5m6 5V4m6 12V8",
  layers: "M12 3 3 8l9 5 9-5zM3 13l9 5 9-5M3 18l9 5 9-5",
  persona:
    "M12 3a4 4 0 1 0 0 8 4 4 0 0 0 0-8M4 21v-2a5 5 0 0 1 5-5h6a5 5 0 0 1 5 5v2",
  settings:
    "m10 3-.5 3-2 1.2L5 6l-2 3 2.5 2v2L3 15l2 3 2.5-1.2 2 1.2.5 3h4l.5-3 2-1.2L19 18l2-3-2.5-2v-2L21 9l-2-3-2.5 1.2-2-1.2L14 3zM12 9a3 3 0 1 0 0 6 3 3 0 0 0 0-6",
  database:
    "M3 6a9 3 0 1 0 18 0 9 3 0 1 0-18 0M3 6v12a9 3 0 0 0 18 0V6M3 12a9 3 0 0 0 18 0",
  databasePlus:
    "M3 6a8 3 0 1 0 16 0a8 3 0 1 0-16 0M3 6v12c0 1.5 3 2.7 7 3M3 12c0 1.5 3 2.7 7 3M19 6v5M18 15v6M15 18h6",
  refresh:
    "M20 11a8 8 0 0 0-14-5L3 9M3 4v5h5M4 13a8 8 0 0 0 14 5l3-3M16 15h5v5",
  check: "m5 12 4 4L19 6",
  save: "M3 3h14l4 4v14H3zM7 3v6h10V3M7 21v-8h10v8",
  trash: "M3 6h18M9 6V3h6v3M6 6l1 15h10l1-15M10 10v7M14 10v7",
  download: "M12 3v12m-5-5 5 5 5-5M4 16v5h16v-5",
  upload: "M12 15V3m-5 5 5-5 5 5M4 16v5h16v-5",
  edit: "M4 20h4L19 9l-4-4L4 16zM13.5 6.5l4 4",
  plus: "M12 4v16M4 12h16",
  play: "m6 3 15 9-15 9z",
  compare: "M4 8h15m-4-4 4 4-4 4M20 16H5m4-4-4 4 4 4",
  restore: "M3 12a9 9 0 1 0 3-6.7L3 8M3 3v5h5",
  previous: "m15 6-6 6 6 6",
  next: "m9 6 6 6-6 6",
  first: "m17 6-6 6 6 6M7 6v12",
  last: "m7 6 6 6-6 6M17 6v12",
  loadEarlier: "M12 7v5l3 2M21 12.5A9 9 0 1 0 12.5 21M16 19h6M19 16v6",
  more: "m6 6 6 6 6-6M6 13l6 6 6-6",
  link: "M10 14a4 4 0 0 0 5.7 0l3-3a4 4 0 0 0-5.7-5.7l-1 1M14 10a4 4 0 0 0-5.7 0l-3 3a4 4 0 0 0 5.7 5.7l1-1",
  online:
    "M7 18.5a4.3 4.3 0 0 1-.4-8.6 5.8 5.8 0 0 1 11.2 1.2 3.7 3.7 0 0 1-.3 7.4z",
  offline:
    "M9.2 6.3a5.8 5.8 0 0 1 8.6 4.8 3.7 3.7 0 0 1 2.5 5.9M15.8 18.5H7a4.3 4.3 0 0 1-.4-8.6M3 3l18 18",
  leave: "M13 4H5v16h8M10 12h11m-4-4 4 4-4 4",
  join: "M11 4h8v16h-8M3 12h11m-4-4 4 4-4 4",
  serve: "M3 4h18v7H3zM3 13h18v7H3zM7 7.5h.01M7 16.5h.01",
  unserve: "M9 4h12v7h-5M12 11H3V4h1M14 13H3v7h17M7 16.5h.01M3 3l18 18",
  stop: "M6 6h12v12H6z",
  graph:
    "M3 12a2.5 2.5 0 1 0 5 0 2.5 2.5 0 1 0-5 0M16 6a2.5 2.5 0 1 0 5 0 2.5 2.5 0 1 0-5 0M16 18a2.5 2.5 0 1 0 5 0 2.5 2.5 0 1 0-5 0M7.8 11l8.4-4M7.8 13l8.4 4",
  panelHide: "M3 4h18v16H3zM15 4v16M7 9l3 3-3 3",
  panelShow: "M3 4h18v16H3zM15 4v16M10 9l-3 3 3 3",
  conversation:
    "M5 4h14a2 2 0 0 1 2 2v9a2 2 0 0 1-2 2H9l-6 4V6a2 2 0 0 1 2-2ZM7 9h10M7 13h6",
  rows: "M4 6h16M4 12h16M4 18h16",
  rowsCompact: "M4 5h16M4 9.7h16M4 14.3h16M4 19h16",
} as const;

/** One of the icons, drawn at the size of the surrounding text box. */
export function Glyph({ icon }: { readonly icon: keyof typeof paths }) {
  return (
    <svg
      width="20"
      height="20"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.5"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
      focusable="false"
    >
      <path d={paths[icon]} />
    </svg>
  );
}

export function IconButton({
  icon,
  label,
  className = "button",
  type = "button",
  withLabel = false,
  text,
  ...props
}: Omit<
  ComponentPropsWithRef<"button">,
  "children" | "aria-label" | "title"
> & {
  readonly icon: keyof typeof paths;
  readonly label: string;
  /** Show the label beside the icon as well as in its tooltip. */
  readonly withLabel?: boolean;
  /** A value beside the action, also announced as its description. */
  readonly text?: string;
}) {
  const button = (
    <button
      {...props}
      type={type}
      className={`${className} icon-button${withLabel ? " with-label" : ""}`}
      aria-description={props["aria-description"] ?? text}
      aria-label={label}
      title={label}
    >
      <Glyph icon={icon} />
      {withLabel && <span aria-hidden="true">{label}</span>}
    </button>
  );
  if (text === undefined) return button;
  // The value describes the action and is separate from its visible name.
  return (
    <span className="count-action">
      <span aria-hidden="true">{text}</span>
      {button}
    </span>
  );
}
