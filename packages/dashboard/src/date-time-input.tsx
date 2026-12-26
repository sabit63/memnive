import type { ReactElement } from "react";

/**
 * A local date and time input. The browser's own empty text depends on its
 * locale, so an empty, unfocused input shows a fixed placeholder instead.
 */
export function DateTimeInput({
  value,
  onChange,
  required,
}: {
  readonly value: string;
  readonly onChange: (value: string) => void;
  readonly required?: boolean;
}): ReactElement {
  return (
    <span className="date-time-input" data-empty={value === "" || undefined}>
      <input
        type="datetime-local"
        required={required}
        value={value}
        onChange={(event) => onChange(event.target.value)}
      />
    </span>
  );
}
