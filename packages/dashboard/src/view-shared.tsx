import type { MemoryCodeValue } from "@memnive/contracts";
import { isValidElement, type ReactNode, type ReactElement } from "react";
import { isRecord, stringValue, type JsonRecord } from "./api.js";
import { IconButton } from "./icon-button.js";
import { readMessage } from "./read-messages.js";

export interface DataActionResult {
  readonly value: unknown;
  readonly configRevision: number;
}

const FOCUSABLE_SELECTOR =
  'button, [href], input, select, textarea, summary, [tabindex]:not([tabindex="-1"])';

export function focusableElements(
  container: ParentNode | null | undefined,
): HTMLElement[] {
  if (container === null || container === undefined) return [];
  return [
    ...container.querySelectorAll<HTMLElement>(FOCUSABLE_SELECTOR),
  ].filter(
    (element) =>
      // Also what a disabled fieldset turns off.
      !element.matches(":disabled") &&
      !element.hasAttribute("hidden") &&
      element.getAttribute("aria-hidden") !== "true",
  );
}

export function scopeName(item: JsonRecord): string {
  return stringValue(item.name, "").trim();
}

/** What confirms a deletion when typed: the Scope's exact name, or its ID when
 *  the name is blank or has a character that a one-line field cannot take. */
export function deletionPhrase(name: string, scopeId: string) {
  return !name.trim() || /[\p{Cc}\u2028\u2029]/u.test(name)
    ? { text: scopeId, prompt: `the Scope ID ${scopeId}` }
    : { text: name, prompt: name };
}

export interface ScopePath {
  readonly path: string;
  /** The device the path is on, unless it is this one. */
  readonly device?: string;
}

/** The project paths of a Scope, this device's first. init registers them on
 *  the paired log Scope. */
export function scopePaths(item: JsonRecord, log?: JsonRecord): ScopePath[] {
  return [item, log]
    .flatMap((scope) => itemsValue(scope?.paths))
    .map(({ path, environment }) => ({
      path: stringValue(path),
      device: isRecord(environment) ? stringValue(environment.name) : undefined,
    }))
    .sort((a, b) => Number(!!a.device) - Number(!!b.device));
}

/** Names a Scope with its path on this device. */
export function scopeOptionValue(item: JsonRecord, log?: JsonRecord): string {
  const path = scopePaths(item, log)[0];
  return path && !path.device
    ? `${scopeName(item)} (${path.path})`
    : scopeName(item);
}

export function scopePairs(scopes: readonly JsonRecord[]) {
  const logs = new Map(
    scopes.filter((scope) => scope.logOf).map((scope) => [scope.logOf, scope]),
  );
  return scopes
    .filter((scope) => !scope.logOf)
    .map((main) => ({
      main,
      log: logs.get(main.scopeId),
    }));
}

export type DataWrite = (
  method: string,
  input: JsonRecord,
  message: string,
  /** The revision the write is based on. "latest" takes whatever is current,
   *  for a write that does not depend on the configuration on screen. */
  expectedConfigRevision: number | "latest",
) => Promise<DataActionResult | undefined>;

export function LoadingState({
  message,
  label,
}: {
  message: string;
  label?: string;
}) {
  return (
    <div className="loading-state" role="status" aria-label={label}>
      <span className="spinner" aria-hidden="true" />
      <span className="visually-hidden">{message}</span>
    </div>
  );
}

export function ErrorState({
  message,
  onRetry,
}: {
  message: string;
  onRetry?: () => void;
}) {
  return (
    <div className="error-state">
      <p className="error-text" role="alert">
        {message}
      </p>
      {onRetry && (
        <IconButton
          icon="refresh"
          className="button ghost"
          label="Retry"
          onClick={onRetry}
        />
      )}
    </div>
  );
}

export function InfoItem({
  label,
  value,
}: {
  readonly label: string;
  readonly value: unknown;
}): ReactElement {
  return (
    <div className="info-item">
      <span>{label}</span>
      <strong>
        {isValidElement(value) ? (
          value
        ) : typeof value === "object" && value !== null ? (
          <StatusBadge value={value} />
        ) : (
          displayValue(value)
        )}
      </strong>
    </div>
  );
}

export function StatusBadge({
  value,
}: {
  readonly value: unknown;
}): ReactElement {
  const label =
    typeof value === "string"
      ? value
      : isRecord(value) && typeof value.state === "string"
        ? value.state
        : "unknown";
  return (
    <span
      className={`status-badge status-${label.toLowerCase().replaceAll("_", "-")}`}
    >
      {label}
    </span>
  );
}

export function ReadDiagnostics({
  diagnostics,
}: {
  diagnostics: MemoryCodeValue[];
}) {
  if (!diagnostics.length) return null;
  return (
    <ul className="knowledge-notice">
      {diagnostics.map((item, index) => (
        <li key={index}>{readMessage(item)}</li>
      ))}
    </ul>
  );
}

export function EmptyState({
  title,
}: {
  readonly title: string;
}): ReactElement {
  return <p className="empty-state">{title}</p>;
}

export function itemsValue(value: unknown): JsonRecord[] {
  if (Array.isArray(value)) return value.filter(isRecord);
  if (!isRecord(value)) return [];
  const list = Array.isArray(value.items)
    ? value.items
    : Array.isArray(value.values)
      ? value.values
      : [];
  return list.filter(isRecord);
}

export function displayValue(value: unknown): string | number {
  if (typeof value === "string" || typeof value === "number") return value;
  if (typeof value === "boolean") return value ? "true" : "false";
  if (value === null || value === undefined) return "—";
  return "—";
}

export function numberValue(value: unknown, fallback: number): number {
  return typeof value === "number" && Number.isFinite(value) ? value : fallback;
}

export function formatBytes(value: unknown): string {
  const bytes = numberValue(value, 0);
  if (bytes < 1024) return `${bytes} B`;
  const units = ["KiB", "MiB", "GiB", "TiB"];
  let current = bytes;
  let unit = "B";
  for (const next of units) {
    if (current < 1024) break;
    current /= 1024;
    unit = next;
  }
  return `${current.toFixed(current >= 10 || unit === "B" ? 0 : 1)} ${unit}`;
}

export function formatDate(value: unknown): string {
  if (typeof value !== "string" && typeof value !== "number") return "—";
  if (typeof value === "string" && /^\d{4}-\d{2}-\d{2}$/.test(value))
    return value;
  const date = new Date(value);
  return Number.isNaN(date.getTime())
    ? typeof value === "string"
      ? value
      : "—"
    : date.toLocaleString();
}

export function isoDateValue(value: string): string | undefined {
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? undefined : date.toISOString();
}

export function shortId(value: string): string {
  return value.length > 18 ? `${value.slice(0, 8)}…${value.slice(-6)}` : value;
}

export function capitalize(value: string): string {
  return value.length === 0
    ? value
    : `${value[0]!.toUpperCase()}${value.slice(1)}`;
}

/** The start of a long text, for one row of a list. Counts characters, not
 *  UTF-16 units, so a cut never splits one. */
export function clip(text: string, max = 200): string {
  const characters = Array.from(text);
  return characters.length > max
    ? characters.slice(0, max).join("") + "…"
    : text;
}

export function PageHeader({
  title,
  hidden = false,
  children,
}: {
  title: string;
  hidden?: boolean;
  children?: ReactNode;
}) {
  return (
    <header className={hidden ? "visually-hidden" : "page-header"}>
      <h1 id="page-title">{title}</h1>
      {children}
    </header>
  );
}
