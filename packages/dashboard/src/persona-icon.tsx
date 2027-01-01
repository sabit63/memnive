import { adminOperationSchemas } from "@memnive/contracts";
import { useRef } from "react";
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
  "Use a still PNG, JPEG or WebP up to 3 MiB, 4096 pixels per side and 8,000,000 pixels total.";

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

/** The picture in the heading of a persona: choosing a file replaces it at
 *  once, and the corner button takes it away. */
export function PersonaIconEditor({
  api,
  item,
  disabled,
  onSaving,
  reload,
}: {
  readonly api: DashboardApi;
  readonly item: Persona;
  readonly disabled: boolean;
  readonly onSaving: (saving: boolean) => void;
  readonly reload: (message?: string) => void;
}) {
  const input = useRef<HTMLInputElement>(null);
  const { personaId, icon } = item;
  async function save(read: () => Promise<string | null>) {
    onSaving(true);
    try {
      const next = await read();
      const method = "admin.persona.icon.update";
      const { result } = await api.invokeWriteAtLatestRevision(method, {
        personaId,
        icon: next,
      });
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
  const locked = disabled || !item.available;
  return (
    <span className="persona-icon-editor">
      <button
        type="button"
        className="persona-icon-pick"
        aria-label={icon ? "Change icon" : "Set icon"}
        title={icon ? "Change icon" : "Set icon"}
        disabled={locked}
        onClick={() => input.current?.click()}
      >
        <PersonaIcon icon={icon} size="large" />
      </button>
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
      {icon && (
        <IconButton
          className="button ghost persona-icon-clear"
          icon="close"
          label="Remove icon"
          disabled={locked}
          onClick={() => void save(async () => null)}
        />
      )}
    </span>
  );
}
