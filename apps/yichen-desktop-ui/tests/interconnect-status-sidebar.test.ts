import assert from "node:assert/strict";
import test from "node:test";

import { observeInterconnectSidebar } from "../src/components/server/interconnect-status-sidebar.js";
import type { PersonalDeviceControlSnapshot } from "../src/platform/personal-device-control-runtime.js";
import type {
  ServerControlListener,
  ServerControlSnapshot,
} from "../src/platform/server-control-runtime.js";

test("sidebar observer reads only host snapshots once and stays passive without events", async (context) => {
  context.mock.timers.enable({ apis: ["setInterval", "setTimeout"] });
  const reads: string[] = [];
  const observed: string[] = [];
  let recovery: (() => void) | null = null;
  const server = {
    async snapshot() {
      reads.push("server");
      return serverSnapshot;
    },
    async subscribeListenerRecoveryChanged(listener: () => void) {
      recovery = listener;
      return () => undefined;
    },
    async refreshHealth() {
      assert.fail("sidebar must not inspect database health");
    },
    async readiness() {
      assert.fail("sidebar must not inspect server initialization");
    },
    async status() {
      assert.fail("sidebar must not load network settings");
    },
  };
  const personal = {
    async snapshot() {
      reads.push("personal");
      return personalSnapshot;
    },
    async trustSnapshot() {
      assert.fail("sidebar must not load the trust management list");
    },
  };
  const observer = observeInterconnectSidebar(
    server,
    personal,
    callbacks(observed),
  );
  await flush();
  assert.deepEqual([...reads].sort(), ["personal", "server"]);
  assert.deepEqual([...observed].sort(), ["personal", "server"]);
  context.mock.timers.tick(600_000);
  await flush();
  assert.equal(reads.length, 2);
  assert.ok(recovery);
  (recovery as () => void)();
  await flush();
  assert.deepEqual(reads, ["personal", "server", "server"]);
  observer.dispose();
});

test("sidebar reuses mutation and listener receipts without new reads", async () => {
  let serverObserver: ((value: ServerControlSnapshot) => void) | null = null;
  let personalObserver:
    | ((value: PersonalDeviceControlSnapshot) => void)
    | null = null;
  let listenerObserver: ((value: ServerControlListener) => void) | null = null;
  const observed: string[] = [];
  let reads = 0;
  let stopped = 0;
  const observer = observeInterconnectSidebar(
    {
      async snapshot() {
        reads += 1;
        return serverSnapshot;
      },
      async subscribeListenerRecoveryChanged() {
        return () => {
          stopped += 1;
        };
      },
      subscribeSnapshot(listener) {
        serverObserver = listener;
        return () => {
          stopped += 1;
        };
      },
      subscribeListenerStatus(listener) {
        listenerObserver = listener;
        return () => {
          stopped += 1;
        };
      },
    },
    {
      async snapshot() {
        reads += 1;
        return personalSnapshot;
      },
      subscribeSnapshot(listener) {
        personalObserver = listener;
        return () => {
          stopped += 1;
        };
      },
    },
    callbacks(observed),
    false,
    false,
  );
  await flush();
  assert.ok(serverObserver && personalObserver && listenerObserver);
  (serverObserver as (value: ServerControlSnapshot) => void)(serverSnapshot);
  (personalObserver as (value: PersonalDeviceControlSnapshot) => void)(
    personalSnapshot,
  );
  (listenerObserver as (value: ServerControlListener) => void)(
    serverSnapshot.listener,
  );
  assert.equal(reads, 0);
  assert.deepEqual(observed, ["server", "personal", "listener"]);
  observer.dispose();
  observer.dispose();
  assert.equal(stopped, 4);
  (serverObserver as (value: ServerControlSnapshot) => void)(serverSnapshot);
  (personalObserver as (value: PersonalDeviceControlSnapshot) => void)(
    personalSnapshot,
  );
  (listenerObserver as (value: ServerControlListener) => void)(
    serverSnapshot.listener,
  );
  assert.deepEqual(observed, ["server", "personal", "listener"]);
});

test("manual sidebar refresh coalesces and unmount fences delayed results", async () => {
  const serverPending = deferred<ServerControlSnapshot>();
  const personalPending = deferred<PersonalDeviceControlSnapshot>();
  const observed: string[] = [];
  let reads = 0;
  const observer = observeInterconnectSidebar(
    {
      snapshot() {
        reads += 1;
        return serverPending.promise;
      },
      async subscribeListenerRecoveryChanged() {
        return () => undefined;
      },
    },
    {
      snapshot() {
        reads += 1;
        return personalPending.promise;
      },
    },
    callbacks(observed),
    false,
    false,
  );
  const first = observer.refresh();
  assert.strictEqual(observer.refresh(), first);
  assert.equal(reads, 2);
  assert.deepEqual(observed, ["refreshing"]);
  observer.dispose();
  serverPending.resolve(serverSnapshot);
  personalPending.resolve(personalSnapshot);
  await first;
  assert.deepEqual(observed, ["refreshing"]);
  await observer.refresh();
  assert.equal(reads, 2);
});

test("sidebar read failures remain distinct for each host and finish refresh state", async () => {
  const observed: string[] = [];
  const observer = observeInterconnectSidebar(
    {
      async snapshot() {
        throw new Error("server read failed");
      },
      async subscribeListenerRecoveryChanged() {
        throw new Error("event subscription failed");
      },
    },
    {
      async snapshot() {
        throw new Error("personal read failed");
      },
    },
    callbacks(observed),
    false,
    false,
  );
  await flush();
  assert.deepEqual(observed, ["subscription-error"]);
  await observer.refresh();
  assert.deepEqual(observed, [
    "subscription-error",
    "refreshing",
    "server-error",
    "personal-error",
    "refreshed",
  ]);
  observer.dispose();
});

function callbacks(observed: string[]) {
  return {
    onServerSnapshot() {
      observed.push("server");
    },
    onPersonalSnapshot() {
      observed.push("personal");
    },
    onListenerStatus() {
      observed.push("listener");
    },
    onServerError() {
      observed.push("server-error");
    },
    onPersonalError() {
      observed.push("personal-error");
    },
    onSubscriptionError() {
      observed.push("subscription-error");
    },
    onRefreshing(value: boolean) {
      observed.push(value ? "refreshing" : "refreshed");
    },
  };
}

const serverSnapshot: ServerControlSnapshot = {
  schema_version: 1,
  initialized: true,
  server_supported: true,
  workspace_id: "workspace",
  join_password_configured: false,
  policy_generation: 1,
  roles: [],
  pending_applications: [],
  members: [],
  content: [],
  stale: false,
  refreshed_at_unix_ms: 1,
  listener: {
    desired_enabled: true,
    enabled: true,
    state: "listening",
    recovery_state: "succeeded",
    connection_capacity: 32,
    active_connections: 0,
    rejected_connections: 0,
    worker_spawn_failures: 0,
    listen_addresses: [],
  },
};
const personalSnapshot: PersonalDeviceControlSnapshot = {
  schema_version: 1,
  workspaces: {
    schema_version: 1,
    active_workspace_id: "workspace",
    entries: [],
  },
  hosting_mode: "personal_device",
  personal_hosting: {
    supported: true,
    enabled: true,
    beichen_enabled: false,
    join_password_configured: false,
    listener_state: "listening",
    listen_addresses: [],
  },
};

async function flush(): Promise<void> {
  await Promise.resolve();
  await Promise.resolve();
  await Promise.resolve();
}
function deferred<T>(): Readonly<{
  promise: Promise<T>;
  resolve: (value: T) => void;
}> {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((accept) => {
    resolve = accept;
  });
  return { promise, resolve };
}
