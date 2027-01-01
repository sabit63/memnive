import { adminOperationSchemas } from "@memnive/contracts";
import { useEffect, useRef, useState } from "react";
import {
  adminResultValue,
  DashboardApiError,
  type DashboardApi,
} from "./api.js";
import { Glyph, IconButton } from "./icon-button.js";
import type { Persona } from "./persona-read.js";
import { dashboardErrorMessage } from "./read-messages.js";

type Size = "small" | "medium" | "large";

/** What the Worker accepts before it converts the picture. */
const MAX_ICON_BYTES = 3 * 1024 * 1024;
const invalidIcon =
  "Use a still PNG, JPEG or WebP up to 3 MiB and 4096 pixels per side.";

/** The persona whose edit button takes focus back once a change it started
 *  is saved. The list is read again by then and the heading drawn anew, so the
 *  wish outlives the button that had focus. */
let returnFocus: string | undefined;

/** A persona's picture, or the persona glyph in its place. The name beside it
 *  says whose it is, so the picture itself has no text. */
export function PersonaIcon({
  icon,
  size = "small",
}: {
  readonly icon: string | null;
  readonly size?: Size;
}) {
  return icon ? (
    <img
      className="persona-icon"
      data-size={size}
      src={`data:image/png;base64,${icon}`}
      alt=""
      draggable={false}
    />
  ) : (
    <span className="persona-icon" data-size={size} data-empty="">
      <Glyph icon="persona" />
    </span>
  );
}

async function readBase64(file: File) {
  const bytes = new Uint8Array(await file.arrayBuffer());
  let binary = "";
  // In pieces, so that a large file does not pass too many arguments at once.
  for (let start = 0; start < bytes.length; start += 0x8000)
    binary += String.fromCharCode(...bytes.subarray(start, start + 0x8000));
  return btoa(binary);
}

/** The picture in the heading of a persona. Its corner button opens a menu:
 *  a chosen file replaces the picture at once, and Remove takes it away. */
export function PersonaIconEditor({
  api,
  item,
  configRevision,
  disabled,
  onSaving,
  reload,
}: {
  readonly api: DashboardApi;
  readonly item: Persona;
  /** The revision the list was read at: a persona deleted and made again
   *  under the same ID since then refuses the change. */
  readonly configRevision: number;
  readonly disabled: boolean;
  readonly onSaving: (saving: boolean) => void;
  readonly reload: (message?: string) => void;
}) {
  const input = useRef<HTMLInputElement>(null);
  const edit = useRef<HTMLButtonElement>(null);
  const menu = useRef<HTMLDivElement>(null);
  const [open, setOpen] = useState(false);
  const { personaId, icon } = item;
  const locked = disabled || !item.available;
  const shown = open && !locked;
  useEffect(() => {
    if (locked || returnFocus !== personaId) return;
    returnFocus = undefined;
    edit.current?.focus();
  }, [locked, personaId]);
  useEffect(() => {
    if (!shown) return;
    menu.current?.querySelector<HTMLButtonElement>("button")?.focus();
    // A press anywhere else closes the menu, as a native menu would.
    const away = (event: PointerEvent) => {
      const target = event.target as Node;
      if (!menu.current?.contains(target) && !edit.current?.contains(target))
        setOpen(false);
    };
    document.addEventListener("pointerdown", away);
    return () => document.removeEventListener("pointerdown", away);
  }, [shown]);
  function close(focus = false) {
    setOpen(false);
    if (focus) edit.current?.focus();
  }
  async function save(read: () => Promise<string | null>) {
    returnFocus = personaId;
    onSaving(true);
    try {
      const next = await read();
      const method = "admin.persona.icon.update";
      const result = await api.invokeWrite(
        method,
        { personaId, icon: next },
        { expectedConfigRevision: configRevision },
      );
      const saved = adminOperationSchemas[method].output.safeParse(
        adminResultValue(result),
      );
      if (
        !saved.success ||
        saved.data.personaId !== personaId ||
        (saved.data.icon === null) !== (next === null)
      )
        throw new Error("Invalid persona response.");
      reload();
    } catch (error) {
      // The request names a persona from the list and a file's bytes, so a
      // refused argument is the picture.
      reload(
        error instanceof DashboardApiError && error.code === "INVALID_ARGUMENT"
          ? invalidIcon
          : dashboardErrorMessage(error),
      );
    } finally {
      onSaving(false);
    }
  }
  return (
    <span
      className="persona-icon-editor"
      onKeyDown={(event) => {
        if (event.key !== "Escape" || !shown) return;
        event.stopPropagation();
        close(true);
      }}
    >
      <PersonaIcon icon={icon} size="large" />
      <IconButton
        ref={edit}
        className="button secondary persona-icon-edit"
        icon="edit"
        label="Edit icon"
        aria-haspopup="menu"
        aria-expanded={shown}
        disabled={locked}
        onClick={() => setOpen(!open)}
      />
      {shown && (
        <div
          ref={menu}
          className="persona-icon-menu"
          role="menu"
          aria-label="Icon"
          // Leaving it with Tab closes it, as a press elsewhere does.
          onBlur={(event) => {
            const next = event.relatedTarget as Node | null;
            if (!event.currentTarget.contains(next) && next !== edit.current)
              setOpen(false);
          }}
          onKeyDown={(event) => {
            const items = [
              ...event.currentTarget.querySelectorAll<HTMLButtonElement>(
                "button",
              ),
            ];
            const at = items.indexOf(document.activeElement as never);
            const target = {
              ArrowDown: (at + 1) % items.length,
              ArrowUp: (at - 1 + items.length) % items.length,
              Home: 0,
              End: items.length - 1,
            }[event.key];
            if (target === undefined) return;
            event.preventDefault();
            items[target]?.focus();
          }}
        >
          <IconButton
            role="menuitem"
            className="button ghost"
            icon="upload"
            label="Choose image"
            withLabel
            onClick={() => {
              // The file dialog gives focus back to the button when it closes.
              close(true);
              input.current?.click();
            }}
          />
          {icon && (
            <IconButton
              role="menuitem"
              className="button ghost"
              icon="close"
              label="Remove"
              withLabel
              onClick={() => {
                close(true);
                void save(async () => null);
              }}
            />
          )}
        </div>
      )}
      <input
        ref={input}
        type="file"
        accept="image/png,image/jpeg,image/webp"
        hidden
        tabIndex={-1}
        onChange={(event) => {
          const file = event.target.files?.[0];
          // The same file can be chosen again after a failure.
          event.target.value = "";
          if (!file) return;
          if (file.size === 0 || file.size > MAX_ICON_BYTES) {
            reload(invalidIcon);
            return;
          }
          void save(() => readBase64(file));
        }}
      />
    </span>
  );
}
