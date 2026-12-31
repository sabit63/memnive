import React from "react";
import { createRoot, type Root } from "react-dom/client";

import { DashboardApi } from "./api.js";
import { App } from "./app.js";

type CreateRoot = (
  container: Element | DocumentFragment,
) => Pick<Root, "render">;

const secretKey = "memnive-csrf";

function readStoredSecret(): string {
  try {
    return window.sessionStorage.getItem(secretKey) ?? "";
  } catch {
    return "";
  }
}

function storeSecret(secret: string): void {
  try {
    if (secret === "") window.sessionStorage.removeItem(secretKey);
    else window.sessionStorage.setItem(secretKey, secret);
  } catch {
    // Without storage the secret lasts until the page is reloaded.
  }
}

/**
 * The launch redirect hands over the secret in the fragment. Unlike the cookie,
 * the fragment and the session storage belong to this port alone.
 */
function takeLaunchSecret(): string {
  const { hash, pathname, search } = window.location;
  const stored = readStoredSecret();
  const launched = /^#k=([\w-]{43})$/u.exec(hash)?.[1];
  if (launched === undefined) return stored;
  window.history.replaceState(null, "", pathname + search);
  // Any link can carry a fragment, so an untried secret replaces no other.
  if (stored === "") storeSecret(launched);
  return launched;
}

/** Keep the secret for a reload once the server accepts it, and drop it once
 *  the server refuses it, unless another one was stored meanwhile. */
function requestWith(secret: string): typeof fetch {
  return async (input, init) => {
    const response = await globalThis.fetch(input, init);
    if (input !== "/api/session") return response;
    if (response.status === 200) storeSecret(secret);
    else if (
      [401, 403].includes(response.status) &&
      readStoredSecret() === secret
    )
      storeSecret("");
    return response;
  };
}

export function mountDashboard(
  root: Element | null,
  createRootImpl: CreateRoot = createRoot,
): void {
  if (root === null) {
    throw new Error("Dashboard root is missing");
  }
  const secret = takeLaunchSecret();
  const api = new DashboardApi(requestWith(secret), undefined, secret);
  createRootImpl(root).render(<App dashboardApi={api} />);
}
