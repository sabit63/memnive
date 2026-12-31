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

interface LaunchSecrets {
  /** The secret to send. */
  readonly secret: string;
  /** The one stored before a launch brought another, or none. */
  readonly stored: string;
}

/**
 * The launch redirect hands over the secret in the fragment. Unlike the cookie,
 * the fragment and the session storage belong to this port alone.
 */
function takeLaunchSecrets(): LaunchSecrets {
  const { hash, pathname, search } = window.location;
  const stored = readStoredSecret();
  const launched = /^#k=([\w-]{43})$/u.exec(hash)?.[1];
  if (launched === undefined) return { secret: stored, stored: "" };
  window.history.replaceState(null, "", pathname + search);
  // Any link can carry a fragment, so an untried secret replaces no other.
  if (stored === "") storeSecret(launched);
  return { secret: launched, stored: stored === launched ? "" : stored };
}

/**
 * Keep the secret for a reload once the server accepts it, and drop it once
 * the server refuses it, unless another one was stored meanwhile. When the
 * server refuses the secret of a link, the session is asked once more with
 * the one stored before it: the page then goes on with the secret that the
 * session names.
 */
function requestWith({ secret, stored }: LaunchSecrets): typeof fetch {
  const readSession = async (init: RequestInit | undefined, sent: string) => {
    const response = await globalThis.fetch("/api/session", init);
    const refused = [401, 403].includes(response.status);
    if (response.status === 200) storeSecret(sent);
    else if (refused && readStoredSecret() === sent) storeSecret("");
    return { response, refused };
  };
  return async (input, init) => {
    if (input !== "/api/session") return globalThis.fetch(input, init);
    const { response, refused } = await readSession(init, secret);
    // A refused stored secret is forgotten, which leaves nothing to try again.
    if (!refused || stored === "" || readStoredSecret() !== stored)
      return response;
    const headers = { "x-memnive-csrf": stored };
    return (await readSession({ ...init, headers }, stored)).response;
  };
}

export function mountDashboard(
  root: Element | null,
  createRootImpl: CreateRoot = createRoot,
): void {
  if (root === null) {
    throw new Error("Dashboard root is missing");
  }
  const secrets = takeLaunchSecrets();
  const api = new DashboardApi(requestWith(secrets), undefined, secrets.secret);
  createRootImpl(root).render(<App dashboardApi={api} />);
}
