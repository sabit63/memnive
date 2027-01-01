import assert from "node:assert/strict";
import test, { afterEach, beforeEach, mock } from "node:test";
import type {
  DashboardRemoteRequestV1,
  DashboardRemoteStateV1,
} from "@memnive/contracts";
import { App } from "../../packages/dashboard/src/app.js";
import { ConnectionPanel } from "../../packages/dashboard/src/remote-view.js";
import { entityId, scopeId } from "./knowledge-fixtures.js";
import {
  act,
  baseSummary,
  cleanup,
  destination,
  fireEvent,
  render,
  screen,
  stub,
  userEvent,
  waitFor,
  within,
  type Call,
} from "./ui-fixture.js";

/** The page's own timeouts, held until a test lets them pass. Testing Library
 *  and user-event wait on Node's timers, which stay real. */
const timers = new Map<number, { delay?: number; run: () => void }>();
let lastTimer = 0;
const delays = () => [...timers.values()].map(({ delay }) => delay);

beforeEach(() => {
  mock.method(window, "setTimeout", (run: () => void, delay?: number) => {
    timers.set(++lastTimer, { delay, run });
    return lastTimer;
  });
  mock.method(window, "clearTimeout", (id?: number) => {
    timers.delete(id ?? 0);
  });
});

afterEach(() => {
  let left: Array<number | undefined> = [];
  try {
    cleanup();
    left.push(...delays());
  } finally {
    timers.clear();
    mock.restoreAll();
  }
  assert.deepEqual(left, [], "An unmounted page leaves no window.setTimeout");
});

type State = Omit<DashboardRemoteStateV1, "schemaVersion" | "destination">;
type Job = NonNullable<State["job"]>;
const server = { host: "studio.local", port: 47321 };
const none = { captures: 0, forgets: 0 };
const unsent = { captures: 3, forgets: 1 };
const slow = { timeout: 4000 };

/** Lets the page's next check of the switch come due, once it is scheduled. */
async function poll(delay = 500) {
  await waitFor(() => assert.ok(delays().includes(delay)), slow);
  const due = [...timers].find(([, timer]) => timer.delay === delay);
  assert.ok(due, `No check is due in ${delay} ms`);
  const [id, { run }] = due;
  timers.delete(id);
  await act(async () => run());
}

/** A Dashboard server that answers `plans` in turn, a failure in place of one
 *  it cannot make, and ends each run with `end`. */
function device(
  initial: State,
  plans: (Job["plan"] | Job["failure"])[],
  end: () => Partial<DashboardRemoteStateV1>,
  answer: (call: Call) => unknown = () => undefined,
) {
  let state: DashboardRemoteStateV1 = {
    schemaVersion: 1,
    destination,
    ...initial,
  };
  const requests: DashboardRemoteRequestV1[] = [];
  let refused: DashboardRemoteRequestV1["action"] | undefined;
  let failStatus = false;
  let held: [DashboardRemoteRequestV1["action"], Promise<void>] | undefined;
  const worker = stub(
    (call) => {
      const { operation } = call;
      if (operation === "system.status" && failStatus)
        return new Response(null, { status: 503 });
      return operation === "system.status" && state.mode === "online"
        ? {
            ...baseSummary,
            upstream: { state: "unreachable", clientVersion: "0.1.2" },
          }
        : answer(call);
    },
    async (path, _method, body) => {
      if (path !== "/api/dashboard/remote") return undefined;
      const request = body as unknown as DashboardRemoteRequestV1;
      if (request.action === held?.[0]) await held[1];
      if (request.action === refused)
        return new Response(null, { status: 409 });
      if (
        request.action === "plan" &&
        state.job &&
        ["planning", "running"].includes(state.job.state)
      )
        return new Response(null, { status: 409 });
      if (request.action !== "status") requests.push(request);
      if (request.action === "plan")
        state = {
          ...state,
          job: {
            id: `plan-${requests.length}`,
            operation: request.operation,
            ...("transfer" in request && { transfer: request.transfer }),
            state: "planning",
          },
        };
      else if (request.action === "join")
        state = {
          ...state,
          job: {
            id: `join-${requests.length}`,
            operation: "join",
            state: "running",
          },
        };
      else if (request.action === "run")
        state = { ...state, job: { ...state.job!, state: "running" } };
      else if (request.action === "cancel")
        state = { ...state, job: undefined };
      else if (state.job?.state === "planning" && plans.length > 0) {
        const plan = plans.shift();
        state = {
          ...state,
          job:
            typeof plan === "string"
              ? { ...state.job, state: "failed", failure: plan }
              : { ...state.job, state: "planned", plan },
        };
      } else if (state.job?.state === "running") state = { ...state, ...end() };
      return Response.json(state);
    },
  );
  const refuse = (action: typeof refused) => {
    refused = action;
  };
  /** Keeps an action from reaching the server until the returned call. */
  const hold = (action: DashboardRemoteRequestV1["action"]) => {
    let release = () => {};
    held = [action, new Promise((resolve) => (release = resolve))];
    return () => release();
  };
  const failSystemStatus = () => {
    failStatus = true;
  };
  return { worker, requests, refuse, hold, failSystemStatus };
}

function launch(
  { worker }: Pick<ReturnType<typeof device>, "worker">,
  hash = "/overview",
  reloaded = false,
): { readonly reloads: () => number } {
  window.localStorage.clear();
  if (!reloaded) window.sessionStorage.clear();
  window.location.hash = `#${hash}`;
  let count = 0;
  render(<App dashboardApi={worker.api} onReload={() => (count += 1)} />);
  return { reloads: () => count };
}

void test("A page checks every 500 ms during a switch, every 30 s otherwise, and never once closed", async () => {
  const home = device(
    { mode: "offline", ...server, pending: none },
    [{ pending: none }],
    () => ({}),
  );
  const next = (delay: number) =>
    waitFor(() => assert.deepEqual(delays(), [delay]), slow);
  launch(home);
  const leave = await screen.findByRole("button", { name: "Leave server" });
  await next(30_000);
  await poll(30_000);
  await next(30_000);
  await userEvent.click(leave);
  await next(500); // planning
  await poll();
  await next(30_000); // planned
  const dialog = within(screen.getByRole("dialog"));
  await userEvent.click(dialog.getByRole("button", { name: "Leave server" }));
  await next(500); // running
  await poll();
  await next(500); // still running
  cleanup();
  assert.deepEqual(delays(), []);
});

void test("An unreachable server leaves the device online and lets it go offline", async () => {
  const home = device(
    { mode: "online", ...server, pending: unsent },
    [{ pending: unsent }],
    () => ({ mode: "offline", destination: "b".repeat(64), job: undefined }),
  );
  const page = launch(home);
  const panel = within(
    await screen.findByRole("region", { name: "Connection" }),
  );
  panel.getByText("studio.local:47321");
  await panel.findByText("unreachable");
  await userEvent.click(panel.getByRole("button", { name: "Go offline" }));
  const dialog = within(await screen.findByRole("dialog"));
  await poll();
  await dialog.findByText("3 captures, 1 forget", {}, slow);
  assert.equal(page.reloads(), 0);
  await userEvent.click(dialog.getByRole("button", { name: "Go offline" }));
  await dialog.findByRole("button", { name: "Stop" });
  await poll();
  await screen.findByText("Offline", { selector: "h2" }, slow);
  assert.equal(page.reloads(), 1);
  assert.deepEqual(
    home.requests.map(({ action }) => action),
    ["plan", "run"],
  );
});

void test("Captures waiting on this device keep it from going online", async () => {
  const home = device(
    { mode: "offline", ...server, pending: unsent },
    [
      { pending: { captures: 2, forgets: 0 }, kept: unsent },
      { pending: none, kept: unsent },
    ],
    () => ({}),
  );
  launch(home);
  await userEvent.click(
    await screen.findByRole("button", { name: "Go online" }),
  );
  const dialog = within(await screen.findByRole("dialog"));
  await poll();
  await dialog.findByText("2 captures", {}, slow);
  dialog.getByText("3 captures, 1 forget");
  const confirm = dialog.getByRole("button", { name: "Go online" });
  assert.ok(confirm.matches(":disabled"));
  await userEvent.click(dialog.getByRole("button", { name: "Check again" }));
  await poll();
  await dialog.findByRole(
    "button",
    {
      name: (name, element) =>
        name === "Go online" && !element.matches(":disabled"),
    },
    slow,
  );
});

void test("Leaving shows the unsent records again when they changed", async () => {
  const home = device(
    { mode: "offline", ...server, pending: unsent },
    [{ pending: unsent }, { pending: { captures: 4, forgets: 1 } }],
    () => ({
      job: {
        id: "plan-1",
        operation: "leave",
        state: "failed",
        failure: "PLAN_CHANGED",
      },
    }),
  );
  launch(home);
  await userEvent.click(
    await screen.findByRole("button", { name: "Leave server" }),
  );
  const dialog = within(await screen.findByRole("dialog"));
  await poll();
  await dialog.findByText("3 captures, 1 forget", {}, slow);
  await userEvent.click(dialog.getByRole("button", { name: "Leave server" }));
  await poll();
  await poll();
  await dialog.findByText("4 captures, 1 forget", {}, slow);
  dialog.getByText(/changed before confirmation/u);
  assert.deepEqual(
    home.requests.map(({ action }) => action),
    ["plan", "run", "plan"],
  );
});

void test("A check answered ahead of the plan does not hide it", async () => {
  const home = device(
    { mode: "offline", ...server, pending: none },
    [{ pending: none }],
    () => ({}),
  );
  launch(home);
  const leave = await screen.findByRole("button", { name: "Leave server" });
  const release = home.hold("plan");
  await userEvent.click(leave);
  window.dispatchEvent(new window.Event("focus"));
  await new Promise((resolve) => setTimeout(resolve, 20));
  release();
  await screen.findByRole("dialog");
});

void test("A second plan click keeps the first plan and opens its confirmation", async () => {
  const home = device(
    { mode: "offline", ...server, pending: none },
    [{ pending: none }],
    () => ({}),
  );
  launch(home);
  const online = await screen.findByRole("button", { name: "Go online" });
  const release = home.hold("plan");
  await userEvent.click(online);
  await userEvent.click(online);
  release();
  await screen.findByRole("dialog");
  assert.equal(
    home.requests.filter(({ action }) => action === "plan").length,
    1,
  );
});

void test("A connection check during a switch keeps the Worker status request idle", async () => {
  const home = device(
    { mode: "online", ...server, pending: none },
    [{ pending: none }],
    () => ({}),
  );
  home.failSystemStatus();
  const callbacks = new Map<number, () => void>();
  const originalSetInterval = window.setInterval;
  const originalClearInterval = window.clearInterval;
  window.setInterval = ((handler: TimerHandler, timeout?: number) => {
    const id = originalSetInterval.call(window, handler, timeout);
    if (timeout === 30_000 && typeof handler === "function")
      callbacks.set(id, handler as () => void);
    return id;
  }) as typeof window.setInterval;
  window.clearInterval = ((id?: number) => {
    callbacks.delete(id ?? -1);
    originalClearInterval.call(window, id);
  }) as typeof window.clearInterval;
  try {
    launch(home);
    await screen.findByRole("button", { name: "Go offline" });
    await waitFor(() =>
      assert.equal(
        document.querySelector("#connection")?.getAttribute("data-state"),
        "error",
      ),
    );
    await userEvent.click(
      await screen.findByRole("button", { name: "Go offline" }),
    );
    const dialog = within(await screen.findByRole("dialog"));
    await poll();
    const confirm = await dialog.findByRole(
      "button",
      {
        name: (name, element) =>
          name === "Go offline" && !element.matches(":disabled"),
      },
      slow,
    );
    await userEvent.click(confirm);
    await dialog.findByRole("button", { name: "Stop" });
    const statusCalls = home.worker.calls.filter(
      ({ operation }) => operation === "system.status",
    ).length;
    for (const callback of callbacks.values()) callback();
    await new Promise((resolve) => setTimeout(resolve, 20));
    assert.equal(
      home.worker.calls.filter(({ operation }) => operation === "system.status")
        .length,
      statusCalls,
    );
  } finally {
    window.setInterval = originalSetInterval;
    window.clearInterval = originalClearInterval;
  }
});

void test("Overview reads nothing while the switch runs", async () => {
  const home = device(
    { mode: "offline", ...server, pending: none },
    [{ pending: none }],
    () => ({}),
  );
  launch(home);
  await userEvent.click(
    await screen.findByRole("button", { name: "Leave server" }),
  );
  const dialog = within(await screen.findByRole("dialog"));
  await poll();
  await userEvent.click(
    await dialog.findByRole(
      "button",
      {
        name: (name, element) =>
          name === "Leave server" && !element.matches(":disabled"),
      },
      slow,
    ),
  );
  await dialog.findByRole("button", { name: "Stop" });
  const before = home.worker.calls.length;
  window.dispatchEvent(new window.Event("focus"));
  await new Promise((resolve) => setTimeout(resolve, 20));
  assert.equal(home.worker.calls.length, before);
});

void test("Overview pauses reads while another page plans an upload", async () => {
  for (const transfer of ["memories", "database"] as const) {
    const home = device(
      {
        mode: "offline",
        ...server,
        job: { id: "other", operation: "online", state: "planning", transfer },
      },
      [],
      () => ({}),
    );
    launch(home);
    await screen.findByRole("region", { name: "Connection" });
    await screen.findByText("~/core.db");
    await waitFor(() => {
      assert.equal(screen.queryByText("Loading Worker data…"), null);
    });
    const before = home.worker.calls.length;
    window.dispatchEvent(new window.Event("focus"));
    await new Promise((resolve) => setTimeout(resolve, 20));
    assert.equal(home.worker.calls.length, before);
    cleanup();
  }
});

void test("A refused confirmation is reported where it was given", async () => {
  const home = device(
    { mode: "offline", ...server, pending: none },
    [{ pending: none }],
    () => ({}),
  );
  home.refuse("run");
  launch(home);
  await userEvent.click(
    await screen.findByRole("button", { name: "Leave server" }),
  );
  const dialog = within(await screen.findByRole("dialog"));
  await poll();
  const confirm = await dialog.findByRole(
    "button",
    {
      name: (name, element) =>
        name === "Leave server" && !element.matches(":disabled"),
    },
    slow,
  );
  await userEvent.click(confirm);
  await dialog.findByRole("alert");
});

void test("Reloading while planning still lets the page cancel the same job", async () => {
  const home = device({ mode: "offline", ...server }, [], () => ({}));
  launch(home);
  await userEvent.click(
    await screen.findByRole("button", { name: "Go online" }),
  );
  await screen.findByRole("dialog", { name: "Go online" });
  cleanup();
  launch(home, "/overview", true);
  const dialog = within(
    await screen.findByRole("dialog", { name: "Go online" }),
  );
  await userEvent.click(dialog.getByRole("button", { name: "Close dialog" }));
  await waitFor(() =>
    assert.ok(!screen.queryByRole("dialog", { name: "Go online" })),
  );
  assert.deepEqual(home.requests, [
    { schemaVersion: 1, action: "plan", operation: "online" },
    { schemaVersion: 1, action: "cancel", jobId: "plan-1" },
  ]);
});

void test("A reloaded page can confirm its plan when it becomes ready", async () => {
  const plans: Job["plan"][] = [];
  const home = device({ mode: "offline", ...server }, plans, () => ({}));
  launch(home);
  await userEvent.click(
    await screen.findByRole("button", { name: "Go online" }),
  );
  await screen.findByRole("dialog", { name: "Go online" });
  cleanup();
  launch(home, "/overview", true);
  await screen.findByRole("dialog", { name: "Go online" });
  plans.push({ pending: none });
  window.dispatchEvent(new window.Event("focus"));
  const confirm = await waitFor(() => {
    const dialog = within(screen.getByRole("dialog", { name: "Go online" }));
    const button = dialog.getByRole("button", { name: "Go online" });
    assert.ok(!button.matches(":disabled"));
    return button;
  });
  await userEvent.click(confirm);
  assert.deepEqual(home.requests.at(-1), {
    schemaVersion: 1,
    action: "run",
    jobId: "plan-1",
  });
});

void test("Only the page that started a plan shows it before confirmation", async () => {
  for (const state of ["planning", "planned"] as const) {
    const home = device(
      {
        mode: "offline",
        ...server,
        job: {
          id: "other",
          operation: "online",
          state,
          plan: state === "planned" ? { pending: none } : undefined,
        },
      },
      [],
      () => ({}),
    );
    launch(home);
    await screen.findByRole("region", { name: "Connection" });
    assert.ok(!screen.queryByRole("dialog", { name: "Go online" }));
    assert.deepEqual(home.requests, []);
    cleanup();
  }
});

void test("A switch that failed before the page loaded is shown until it is closed", async () => {
  const home = device(
    {
      mode: "offline",
      ...server,
      pending: none,
      job: {
        id: "earlier",
        operation: "offline",
        state: "failed",
        failure: "WORKER_NOT_STARTED",
      },
    },
    [],
    () => ({}),
  );
  launch(home);
  const dialog = within(await screen.findByRole("dialog"));
  dialog.getByText(/the Worker did not start/u);
  await userEvent.click(dialog.getByRole("button", { name: "Close dialog" }));
  await screen.findByRole("button", { name: "Go online" });
  assert.ok(!screen.queryByRole("dialog"));
  assert.deepEqual(home.requests, [
    { schemaVersion: 1, action: "cancel", jobId: "earlier" },
  ]);
});

void test("A page that outlived a switch reloads without its Graph record", async () => {
  const worker = stub(({ operation }) =>
    operation === "admin.scope.list"
      ? new Response(null, { status: 412 })
      : undefined,
  );
  const page = launch({ worker }, `/graph?scope=${scopeId}&entity=${entityId}`);
  await waitFor(() => assert.ok(page.reloads() > 0));
  assert.equal(window.location.hash, `#/graph?scope=${scopeId}`);
});

const devices = [
  {
    registrationId: "first",
    environmentId: "e1",
    name: "laptop.local",
    registeredAt: "2026-12-01T00:00:00.000Z",
  },
  {
    registrationId: "second",
    environmentId: "e2",
    name: "workstation",
    registeredAt: "2026-12-02T00:00:00.000Z",
  },
];

void test("A machine becomes a server on another port when the first is taken", async () => {
  const home = device(
    { mode: "standalone" },
    ["PORT_UNAVAILABLE", { port: 47321, devices: 2 }],
    () => ({
      mode: "server",
      port: 47321,
      destination: "b".repeat(64),
      job: undefined,
    }),
  );
  const page = launch(home);
  await userEvent.click(
    await screen.findByRole("button", { name: "Start server" }),
  );
  const dialog = within(await screen.findByRole("dialog"));
  assert.deepEqual(home.requests, []);
  const port = dialog.getByLabelText("Port");
  await userEvent.type(port, "80{Enter}");
  await poll();
  await dialog.findByText(/cannot be used/u, {}, slow);
  await userEvent.clear(dialog.getByLabelText("Port"));
  await userEvent.type(dialog.getByLabelText("Port"), "47321{Enter}");
  await poll();
  await dialog.findByText("Encryption", {}, slow);
  dialog.getByText("47321");
  dialog.getByText("2");
  await userEvent.click(dialog.getByRole("button", { name: "Start server" }));
  await poll();
  await screen.findByText("Server", { selector: "h2" }, slow);
  assert.equal(page.reloads(), 1);
  assert.deepEqual(
    home.requests.map((request) =>
      "port" in request ? [request.action, request.port] : [request.action],
    ),
    [["plan", 80], ["plan", 47321], ["run"]],
  );
});

void test("Starting a server confirms the same port again when the details changed", async () => {
  const home = device(
    { mode: "standalone" },
    [
      { port: 47321, devices: 0 },
      { port: 47321, devices: 1 },
    ],
    () => ({
      job: {
        id: "plan-1",
        operation: "serve",
        state: "failed",
        plan: { port: 47321, devices: 0 },
        failure: "PLAN_CHANGED",
      },
    }),
  );
  launch(home);
  await userEvent.click(
    await screen.findByRole("button", { name: "Start server" }),
  );
  const dialog = within(await screen.findByRole("dialog"));
  await userEvent.type(dialog.getByLabelText("Port"), "47321{Enter}");
  await poll();
  await dialog.findByText("0", {}, slow);
  await userEvent.click(dialog.getByRole("button", { name: "Start server" }));
  await poll();
  await poll();
  await dialog.findByText("1", {}, slow);
  dialog.getByText(/changed before confirmation/u);
  assert.deepEqual(
    home.requests.map((request) => ("port" in request ? request.port : "run")),
    [47321, "run", 47321],
  );
});

void test("Closing the port form leaves the machine as it is", async () => {
  const home = device({ mode: "standalone" }, [], () => ({}));
  launch(home);
  await userEvent.click(
    await screen.findByRole("button", { name: "Start server" }),
  );
  await userEvent.click(
    within(await screen.findByRole("dialog")).getByRole("button", {
      name: "Close dialog",
    }),
  );
  assert.ok(!screen.queryByRole("dialog"));
  assert.deepEqual(home.requests, []);
});

void test("Planning a server disables its controls until the plan returns", async () => {
  const home = device(
    { mode: "standalone" },
    [{ port: 47321, devices: 0 }],
    () => ({}),
  );
  const release = home.hold("plan");
  launch(home);
  await userEvent.click(
    await screen.findByRole("button", { name: "Start server" }),
  );
  const dialog = within(await screen.findByRole("dialog"));
  const port = dialog.getByLabelText("Port");
  await userEvent.type(port, "47321");
  await userEvent.click(dialog.getByRole("button", { name: "Continue" }));
  const close = dialog.getByRole("button", { name: "Close dialog" });
  try {
    assert.ok(port.matches(":disabled") && close.matches(":disabled"));
  } finally {
    release();
  }
  await poll();
  await dialog.findByText("0", {}, slow);
  assert.equal(
    home.requests.filter(({ action }) => action === "plan").length,
    1,
  );
});

void test("A server stops after showing how many devices it has", async () => {
  const home = device(
    { mode: "server", port: 47321 },
    [{ port: 47321, devices: 2 }],
    () => ({
      mode: "standalone",
      port: undefined,
      destination: "b".repeat(64),
      job: undefined,
    }),
    ({ operation }) =>
      operation === "admin.remote.devices" ? { items: devices } : undefined,
  );
  launch(home);
  await userEvent.click(
    await screen.findByRole("button", { name: "Stop server" }),
  );
  const dialog = within(await screen.findByRole("dialog"));
  await poll();
  await dialog.findByText("2", {}, slow);
  await userEvent.click(dialog.getByRole("button", { name: "Stop server" }));
  await poll();
  await screen.findByText("Standalone", { selector: "h2" }, slow);
});

void test("Only a click makes a registration code, and a failure makes no other", async () => {
  const codes = () =>
    home.worker.calls.filter(
      ({ operation }) => operation === "admin.remote.code",
    ).length;
  let available = false;
  const code = "0123456789abcdef0123456789abcdef";
  const home = device(
    { mode: "server", host: "studio.local", port: 47321 },
    [],
    () => ({}),
    ({ operation }) => {
      if (operation === "admin.remote.devices") return { items: [] };
      if (operation !== "admin.remote.code") return undefined;
      return available
        ? { code, expiresAt: "2026-12-20T00:10:00.000Z" }
        : new Response(null, { status: 503 });
    },
  );
  launch(home);
  const add = await screen.findByRole("button", { name: "Add device" });
  assert.equal(codes(), 0);
  await userEvent.click(add);
  const dialog = within(await screen.findByRole("dialog"));
  await dialog.findByRole("alert");
  window.dispatchEvent(new window.Event("focus"));
  await new Promise((resolve) => setTimeout(resolve, 20));
  assert.equal(codes(), 1);
  available = true;
  await userEvent.click(dialog.getByRole("button", { name: "Retry" }));
  await dialog.findByText(code);
  dialog.getByText("studio.local");
  dialog.getByText("47321");
  assert.equal(codes(), 2);
  await userEvent.click(dialog.getByRole("button", { name: "Close dialog" }));
  assert.ok(!screen.queryByText(code));
});

void test("Adding a device twice while waiting creates one code", async () => {
  const code = "0123456789abcdef0123456789abcdef";
  let release = () => {};
  const waiting = new Promise<void>((resolve) => (release = resolve));
  const home = device(
    { mode: "server", ...server },
    [],
    () => ({}),
    async ({ operation }) => {
      if (operation === "admin.remote.devices") return { items: [] };
      if (operation === "admin.remote.code") {
        await waiting;
        return { code, expiresAt: "2026-12-20T00:10:00.000Z" };
      }
      return undefined;
    },
  );
  launch(home);
  const add = await screen.findByRole("button", { name: "Add device" });
  fireEvent.click(add);
  fireEvent.click(add);
  try {
    await waitFor(() =>
      assert.ok(
        home.worker.calls.some(
          ({ operation }) => operation === "admin.remote.code",
        ),
      ),
    );
    assert.equal(
      home.worker.calls.filter(
        ({ operation }) => operation === "admin.remote.code",
      ).length,
      1,
    );
  } finally {
    release();
  }
  await screen.findByText(code);
});

void test("A removed device leaves the list", async () => {
  let items = devices;
  const home = device(
    { mode: "server", port: 47321 },
    [],
    () => ({}),
    ({ operation, input }) => {
      if (operation === "admin.remote.devices") return { items };
      if (operation !== "admin.remote.revoke") return undefined;
      items = items.filter(
        (item) => item.registrationId !== input.registrationId,
      );
      return input;
    },
  );
  launch(home);
  const row = (await screen.findByText("laptop.local")).closest("tr")!;
  await userEvent.click(
    within(row).getByRole("button", { name: "Remove device" }),
  );
  const dialog = within(await screen.findByRole("dialog"));
  dialog.getByText("laptop.local");
  assert.equal(items.length, 2);
  await userEvent.click(dialog.getByRole("button", { name: "Remove device" }));
  await waitFor(() =>
    assert.equal(screen.queryAllByText("laptop.local").length, 0),
  );
  screen.getByText("workstation");
  assert.ok(!screen.queryByRole("dialog"));
});

const local = {
  id: "00000000-0000-4000-8000-000000000001",
  name: "dotfiles",
};
const known = {
  id: "00000000-0000-4000-8000-000000000002",
  name: "memnive",
};
const notes = {
  scopeId: "00000000-0000-4000-8000-000000000003",
  name: "notes",
  hasLog: true,
};
const upload = {
  pending: none,
  kept: none,
  databaseAllowed: false,
  memories: {
    resend: true,
    scopes: [
      { scopeId: local.id, name: local.name, count: 9 },
      {
        scopeId: known.id,
        name: known.name,
        count: 128,
        target: { scopeId: known.id, name: known.name },
      },
    ],
    targets: [{ scopeId: known.id, name: known.name, hasLog: true }, notes],
    created: [],
    existing: [],
  },
};

async function openOnline() {
  await userEvent.click(
    await screen.findByRole("button", { name: "Go online" }),
  );
  return within(await screen.findByRole("dialog"));
}
const choose = async (
  dialog: Awaited<ReturnType<typeof openOnline>>,
  name: string,
) => {
  const choice = dialog.getByRole("radio", { name });
  await waitFor(() => assert.ok(!choice.matches(":disabled")), slow);
  await userEvent.click(choice);
};

void test("New memories are sent once every Scope has a place on the server", async () => {
  const home = device(
    { mode: "offline", ...server, pending: none },
    [{ pending: none, kept: none, databaseAllowed: false }, upload],
    () => ({ mode: "online", destination: "b".repeat(64), job: undefined }),
  );
  const page = launch(home);
  const dialog = await openOnline();
  await poll();
  await choose(dialog, "New memories");
  await poll();
  await dialog.findByText("137 memories", {}, slow);
  dialog.getByText("May return");
  assert.ok(
    dialog.getByRole("radio", { name: "Whole database" }).matches(":disabled"),
  );
  const run = dialog.getByRole("button", { name: "Go online" });
  assert.ok(run.matches(":disabled"));
  await userEvent.selectOptions(
    dialog.getByRole("combobox", { name: /dotfiles/u }),
    "notes",
  );
  assert.ok(!run.matches(":disabled"));
  await userEvent.click(run);
  await poll();
  await screen.findByText("Online", { selector: "h2" }, slow);
  assert.equal(page.reloads(), 1);
  assert.deepEqual(
    home.requests.map(({ action, ...request }) => [
      action,
      "transfer" in request ? request.transfer : undefined,
      "destinations" in request ? request.destinations : undefined,
    ]),
    [
      ["plan", undefined, undefined],
      ["plan", "memories", undefined],
      ["run", undefined, { [local.id]: notes.scopeId }],
    ],
  );
});

void test("Upload choices show new and existing server permissions", async () => {
  const bare = {
    scopeId: "00000000-0000-4000-8000-000000000004",
    name: "bare",
    hasLog: false,
  };
  const log = {
    scopeId: "00000000-0000-4000-8000-000000000005",
    name: "archive",
    logOf: local.id,
    allowCapture: true,
    allowGeneration: false,
    allowEmbedding: false,
  };
  const main = {
    scopeId: local.id,
    name: local.name,
    allowCapture: false,
    allowGeneration: true,
    allowEmbedding: true,
  };
  const knownLog = { ...log, scopeId: notes.scopeId, logOf: known.id };
  const home = device(
    { mode: "offline", ...server, pending: none },
    [
      { pending: none, kept: none, databaseAllowed: false },
      {
        ...upload,
        memories: {
          ...upload.memories,
          targets: [notes, bare],
          created: [main, log, knownLog],
          existing: [
            { ...main, scopeId: notes.scopeId, name: notes.name },
            { ...log, logOf: notes.scopeId },
          ],
        },
      },
    ],
    () => ({}),
  );
  launch(home);
  const dialog = await openOnline();
  await poll();
  await choose(dialog, "New memories");
  await poll();
  const select = await dialog.findByRole(
    "combobox",
    { name: /dotfiles/u },
    slow,
  );
  const rows = () =>
    dialog
      .getAllByRole("row")
      .map((row) =>
        [...row.querySelectorAll("td")].map((cell) => cell.textContent),
      )
      .filter((cells) => cells.length === 4);
  const always = [`${known.name} · Log`, "On", "Off", "Off"];
  const created = (main: string) => [`${main} · Log`, "On", "Off", "Off"];
  assert.deepEqual(rows(), [always]);
  await userEvent.selectOptions(select, "New Scope");
  assert.deepEqual(rows(), [
    [local.name, "Off", "On", "On"],
    created(local.name),
    always,
  ]);
  await userEvent.selectOptions(select, "bare");
  assert.deepEqual(rows(), [created("bare"), always]);
  await userEvent.selectOptions(select, "notes");
  assert.deepEqual(rows(), [
    [notes.name, "Off", "On", "On"],
    created(notes.name),
    always,
  ]);
});

void test("A place that left the server has to be chosen again", async () => {
  const home = device(
    { mode: "offline", ...server, pending: none },
    [
      { pending: none, kept: none, databaseAllowed: false },
      upload,
      { ...upload, memories: { ...upload.memories, targets: [] } },
    ],
    () => ({
      job: {
        id: "plan-2",
        operation: "online",
        transfer: "memories",
        state: "failed",
        failure: "PLAN_CHANGED",
      },
    }),
  );
  launch(home);
  const dialog = await openOnline();
  await poll();
  await choose(dialog, "New memories");
  await poll();
  await userEvent.selectOptions(
    await dialog.findByRole("combobox", { name: /dotfiles/u }, slow),
    "notes",
  );
  await userEvent.click(dialog.getByRole("button", { name: "Go online" }));
  await poll();
  await poll();
  await dialog.findByText(/changed before confirmation/u, {}, slow);
  await dialog.findByRole("combobox", { name: /dotfiles/u }, slow);
  assert.ok(
    dialog.getByRole("button", { name: "Go online" }).matches(":disabled"),
  );
  assert.deepEqual(
    home.requests.map((request) =>
      "transfer" in request ? request.transfer : request.action,
    ),
    ["plan", "memories", "run", "memories"],
  );
});

void test("The whole database is sent again only when the server has none of it", async () => {
  for (const [database, shown] of [
    [
      {
        memories: 2178,
        vectors: "rebuilt",
        scopes: [
          {
            scopeId: local.id,
            name: local.name,
            allowCapture: false,
            allowGeneration: true,
            allowEmbedding: false,
          },
        ],
      },
      ["2,178 memories", "Rebuilt on the server", "dotfiles", "May return"],
    ],
    [{ restored: true, added: 5 }, ["Already on the server", "5 memories"]],
  ] as const) {
    const ready = { pending: none, kept: none, databaseAllowed: true };
    const home = device(
      { mode: "offline", ...server, pending: none },
      [ready, { ...ready, database } as Job["plan"]],
      () => ({}),
    );
    launch(home);
    const dialog = await openOnline();
    await poll();
    await choose(dialog, "Whole database");
    await poll();
    for (const text of shown) await dialog.findByText(text, {}, slow);
    assert.ok(
      !dialog.getByRole("button", { name: "Go online" }).matches(":disabled"),
    );
    cleanup();
  }
});

void test("A download shows what it replaces, and stops only before it switches", async () => {
  const stages: NonNullable<Job["progress"]>[] = [
    { stage: "transferring", done: 1024, total: 4096 },
    { stage: "switching" },
  ];
  const running = {
    id: "plan-2",
    operation: "offline",
    transfer: "download",
    state: "running",
  } as const;
  const home = device(
    { mode: "online", ...server, pending: none },
    [{ pending: none }, { pending: none, unuploaded: 12 }],
    () => ({
      job: { ...running, progress: stages.shift() ?? { stage: "switching" } },
    }),
  );
  launch(home);
  await userEvent.click(
    await screen.findByRole("button", { name: "Go offline" }),
  );
  const dialog = within(await screen.findByRole("dialog"));
  await poll();
  await choose(dialog, "Server database");
  await poll();
  await dialog.findByText("12 memories", {}, slow);
  await userEvent.click(dialog.getByRole("button", { name: "Go offline" }));
  await poll();
  await dialog.findByText("1.0 KiB / 4.0 KiB", {}, slow);
  dialog.getByRole("button", { name: "Stop" });
  await poll();
  await dialog.findByText("Switching", {}, slow);
  assert.ok(!dialog.queryByRole("button", { name: "Stop" }));
});

void test("A download waits for what the server has not received", async () => {
  const home = device(
    { mode: "online", ...server, pending: unsent },
    [{ pending: unsent }, { pending: unsent, unuploaded: 0 }],
    () => ({}),
  );
  launch(home);
  await userEvent.click(
    await screen.findByRole("button", { name: "Go offline" }),
  );
  const dialog = within(await screen.findByRole("dialog"));
  await poll();
  await choose(dialog, "Server database");
  await poll();
  await dialog.findByText("0 memories", {}, slow);
  dialog.getByRole("button", { name: "Check again" });
  assert.ok(
    dialog.getByRole("button", { name: "Go offline" }).matches(":disabled"),
  );
});

void test("A download blocked by personas explains the local restrictions", async () => {
  const home = device(
    { mode: "online", ...server, pending: none },
    [{ pending: none }, "PERSONAS_PRESENT"],
    () => ({}),
  );
  launch(home);
  await userEvent.click(
    await screen.findByRole("button", { name: "Go offline" }),
  );
  const dialog = within(await screen.findByRole("dialog"));
  await poll();
  await choose(dialog, "Server database");
  await poll();
  await dialog.findByText(
    "This device has personas. Its database cannot be replaced.",
    {},
    slow,
  );
});

void test("An unreachable server still lets the device go offline without a download", async () => {
  const home = device(
    { mode: "online", ...server, pending: none },
    [{ pending: none }, "UPSTREAM_UNREACHABLE", { pending: none }],
    () => ({ mode: "offline", destination: "b".repeat(64), job: undefined }),
  );
  launch(home);
  await userEvent.click(
    await screen.findByRole("button", { name: "Go offline" }),
  );
  const dialog = within(await screen.findByRole("dialog"));
  await poll();
  await choose(dialog, "Server database");
  await poll();
  await dialog.findByText(/could not be reached/u, {}, slow);
  await choose(dialog, "None");
  const run = await dialog.findByRole("button", { name: "Go offline" }, slow);
  await poll();
  await waitFor(() => assert.ok(!run.matches(":disabled")), slow);
  await userEvent.click(run);
  await poll();
  await screen.findByText("Offline", { selector: "h2" }, slow);
});

void test("Memories the server refused are shown until they are closed", async () => {
  const home = device(
    {
      mode: "online",
      ...server,
      pending: none,
      job: {
        id: "plan-9",
        operation: "online",
        transfer: "memories",
        state: "finished",
        rejected: [{ reason: "Conflicting content", count: 3 }],
      },
    },
    [],
    () => ({}),
  );
  launch(home);
  const dialog = within(await screen.findByRole("dialog"));
  dialog.getByText("Conflicting content");
  dialog.getByText("3");
  await userEvent.click(dialog.getByRole("button", { name: "Close dialog" }));
  await waitFor(() => assert.ok(!screen.queryByRole("dialog")));
  assert.deepEqual(home.requests.at(-1), {
    schemaVersion: 1,
    action: "cancel",
    jobId: "plan-9",
  });
});

void test("A registration can be stopped, and a later one opens nothing by itself", async () => {
  const home = device({ mode: "standalone" }, [], () => ({}));
  launch(home);
  await userEvent.click(
    await screen.findByRole("button", { name: "Join server" }),
  );
  const dialog = within(await screen.findByRole("dialog"));
  await userEvent.type(dialog.getByLabelText("Host"), server.host);
  await userEvent.type(dialog.getByLabelText("Port"), String(server.port));
  await userEvent.type(dialog.getByLabelText("Code"), "code{Enter}");
  await userEvent.click(await dialog.findByRole("button", { name: "Stop" }));
  await waitFor(() => assert.ok(!screen.queryByRole("dialog")), slow);
  assert.deepEqual(
    home.requests.map(({ action }) => action),
    ["join", "cancel"],
  );
  cleanup();
  launch(
    device({ mode: "offline", ...server, pending: none }, [], () => ({})),
    "/overview",
    true,
  );
  await screen.findByRole("button", { name: "Go online" });
  assert.ok(!screen.queryByRole("dialog"));
});

void test("Registering goes on to the way online, and a refused code can be replaced", async () => {
  const ends: Partial<DashboardRemoteStateV1>[] = [
    {
      job: {
        id: "join-1",
        operation: "join",
        state: "failed",
        failure: "CODE_REJECTED",
      },
    },
    {
      mode: "offline",
      ...server,
      pending: none,
      destination: "b".repeat(64),
      job: undefined,
    },
  ];
  const home = device({ mode: "standalone" }, [], () => ends.shift() ?? {});
  const page = launch(home);
  await userEvent.click(
    await screen.findByRole("button", { name: "Join server" }),
  );
  const dialog = within(await screen.findByRole("dialog"));
  await userEvent.type(dialog.getByLabelText("Host"), server.host);
  await userEvent.type(dialog.getByLabelText("Port"), String(server.port));
  await userEvent.type(dialog.getByLabelText("Code"), "old{Enter}");
  await poll();
  await dialog.findByText(/did not accept this code/u, {}, slow);
  await userEvent.clear(dialog.getByLabelText("Code"));
  await userEvent.type(dialog.getByLabelText("Code"), "new{Enter}");
  await poll();
  await waitFor(() => assert.equal(page.reloads(), 1), slow);
  assert.deepEqual(
    home.requests.map((request) =>
      request.action === "join"
        ? [request.host, request.port, request.code]
        : request.action,
    ),
    [
      [server.host, server.port, "old"],
      [server.host, server.port, "new"],
    ],
  );
  cleanup();
  const registered = device(
    { mode: "offline", ...server, pending: none },
    [{ pending: none, kept: none, databaseAllowed: true }],
    () => ({}),
  );
  launch(registered, "/overview", true);
  await screen.findByRole("dialog", { name: "Go online" }, slow);
  cleanup();
  launch(
    device({ mode: "offline", ...server, pending: none }, [], () => ({})),
    "/overview",
    true,
  );
  await screen.findByRole("button", { name: "Go online" });
  assert.ok(!screen.queryByRole("dialog"));
});

void test("The mark beside the mode is green only for a link known to be ready", async () => {
  const nothing = () => {};
  for (const [state, upstream, link] of [
    [{ mode: "standalone" }, undefined, "ready"],
    [{ mode: "server", port: 47321 }, undefined, "ready"],
    [{ mode: "offline", ...server }, undefined, "idle"],
    [{ mode: "online", ...server }, "connected", "ready"],
    [{ mode: "online", ...server }, "unchecked", "idle"],
    [{ mode: "online", ...server }, "unreachable", "error"],
    [{ mode: "online", ...server }, "rejected", "error"],
    [{ mode: "online", ...server }, "incompatible", "error"],
  ] as const) {
    const worker = stub(({ operation }) =>
      operation === "system.status"
        ? {
            ...baseSummary,
            upstream: { state: upstream, clientVersion: "0.1.2" },
          }
        : undefined,
    );
    render(
      <ConnectionPanel
        api={worker.api}
        remote={{
          state: { schemaVersion: 1, destination, ...state },
          changed: false,
          sending: false,
          check: nothing,
          start: nothing,
          join: nothing,
          dismiss: nothing,
          run: nothing,
          cancel: nothing,
        }}
        refresh={0}
      />,
    );
    const panel = screen.getByRole("region", { name: "Connection" });
    if (upstream) {
      // Until the server's answer is read, an online device claims nothing.
      assert.equal(panel.dataset.link, "idle");
      await within(panel).findByText(upstream);
    }
    assert.equal(panel.dataset.link, link);
    cleanup();
  }
});
