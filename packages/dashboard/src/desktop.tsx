import { App } from "./app.js";
import { DashboardApi, type DashboardTransferV1, isRecord } from "./api.js";

declare global {
  interface Window {
    __TAURI__: {
      core: {
        invoke: (
          command:
            "dashboard_request" | "dashboard_cancel" | "dashboard_save_export",
          args?: Record<string, unknown>,
        ) => Promise<unknown>;
      };
    };
  }
}

const desktopRequest: typeof fetch = async (input, init) => {
  if (
    typeof input !== "string" ||
    (init?.body != null && typeof init.body !== "string")
  ) {
    throw new TypeError("Invalid native Dashboard request");
  }
  const signal = init?.signal;
  signal?.throwIfAborted();
  // A native request outlives an abort unless it is told to stop.
  const cancelId = signal ? crypto.randomUUID() : undefined;
  const request = window.__TAURI__.core.invoke("dashboard_request", {
    path: input,
    method: init?.method ?? "GET",
    body: init?.body ? JSON.parse(init.body) : null,
    destination: new Headers(init?.headers).get("x-memnive-destination"),
    cancelId,
  });
  const response = await (signal && cancelId
    ? new Promise<unknown>((resolve, reject) => {
        const abort = () => {
          void window.__TAURI__.core
            .invoke("dashboard_cancel", { cancelId })
            .catch(() => undefined);
          reject(signal.reason);
        };
        signal.addEventListener("abort", abort, { once: true });
        request.then(resolve, reject).finally(() => {
          signal.removeEventListener("abort", abort);
        });
      })
    : request);
  signal?.throwIfAborted();
  if (!isRecord(response) || typeof response.status !== "number") {
    throw new TypeError("Invalid native Dashboard response");
  }
  return new Response(
    response.status === 204 ? null : JSON.stringify(response.body),
    {
      status: response.status,
      headers: { "content-type": "application/json" },
    },
  );
};

// There is no address to open and no page to reload here.
const api = new DashboardApi(desktopRequest, {
  session: "The Dashboard could not start. Quit and reopen the Memnive app.",
  invalidResponse:
    "The response is invalid. Quit and reopen the Memnive app after updating the runtime.",
});

async function saveExport(transfer: DashboardTransferV1) {
  try {
    await window.__TAURI__.core.invoke("dashboard_save_export", { transfer });
  } catch {
    throw new Error(
      "Export could not be saved. Prepare the export again and retry.",
    );
  }
}

export function DesktopDashboard() {
  return <App dashboardApi={api} onExportDownload={saveExport} />;
}
