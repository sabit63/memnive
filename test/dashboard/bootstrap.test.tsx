import assert from "node:assert/strict";
import test from "node:test";

import { JSDOM } from "jsdom";
import type { ReactNode } from "react";

import { mountDashboard } from "../../packages/dashboard/src/bootstrap.js";

void test("mountDashboard renders the application into the supplied root", () => {
  const root = new JSDOM().window.document.createElement("div");
  let rendered: ReactNode;
  let receivedRoot: Element | DocumentFragment | undefined;

  mountDashboard(root, (container) => {
    receivedRoot = container;
    return {
      render(value) {
        rendered = value;
      },
    };
  });

  assert.equal(receivedRoot, root);
  assert.equal(typeof rendered, "object");
});

void test("mountDashboard rejects a missing root before creating a React root", () => {
  assert.throws(
    () =>
      mountDashboard(null, () => {
        throw new Error("createRoot must not run");
      }),
    /Dashboard root is missing/u,
  );
});
