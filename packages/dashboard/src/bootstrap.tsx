import React from "react";
import { createRoot, type Root } from "react-dom/client";

import { App } from "./app.js";

type CreateRoot = (
  container: Element | DocumentFragment,
) => Pick<Root, "render">;

export function mountDashboard(
  root: Element | null,
  createRootImpl: CreateRoot = createRoot,
): void {
  if (root === null) {
    throw new Error("Dashboard root is missing");
  }
  createRootImpl(root).render(<App />);
}
