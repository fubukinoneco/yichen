import assert from "node:assert/strict";
import test from "node:test";

import type { DesktopLayoutSaveRequest, DesktopLayoutSnapshot } from "../../../.tmp/yichen-contracts/index.js";
import {
  createDesktopLayoutRuntime,
  desktopLayoutIdForWorkspace,
} from "../src/platform/desktop-layout.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";
import { createLayoutSnapshot, initialWindowManagerState, windowReducer } from "../src/windows/window-state.js";

function personalLayout(): DesktopLayoutSnapshot {
  return {
    contract_version: 2,
    desktop_id: "desktop.personal",
    revision: 2,
    saved_at_unix_ms: 1,
    active_desktop_id: "desktop.main",
    desktops: [
      {
        desktop_id: "desktop.main",
        name: "Personal",
        windows: [],
        active_window_id: null,
      },
    ],
    host_window: { width: 1600, height: 1000 },
    ui_scale: 1.25,
  };
}

test("local and remote workspaces use isolated stable layout identifiers", () => {
  assert.equal(
    desktopLayoutIdForWorkspace("workspace.local", true),
    "desktop.personal",
  );
  const first = desktopLayoutIdForWorkspace("workspace.remote.one", false);
  const repeated = desktopLayoutIdForWorkspace("workspace.remote.one", false);
  const second = desktopLayoutIdForWorkspace("workspace.remote.two", false);
  assert.equal(first, repeated);
  assert.notEqual(first, second);
  assert.match(first, /^desktop\.workspace_[0-9a-f]{16}$/);
});

test("local file layout bridge preserves closed records and revision-bound save requests", async () => {
  let state = initialWindowManagerState;
  for (const id of ["file-one", "file-two"]) {
    state = windowReducer(state, { type: "window.open", window: {
      id, kind: "fixed_module", contextRef: "system.local_file_manager", title: "File",
      rect: { x: 96, y: 64, width: 680, height: 480 }, minWidth: 360, minHeight: 280, locked: false,
    } });
  }
  const requests: DesktopLayoutSaveRequest[] = [];
  let persisted = createLayoutSnapshot(initialWindowManagerState);
  const invoke = async <TRequest, TResponse>(command: string, protocol: string, payload: TRequest) => {
    if (command === "desktop_layout_load") {
      assert.equal(protocol, "desktop.layout_load");
      return structuredClone(persisted) as TResponse;
    }
    assert.equal(command, "desktop_layout_save");
    assert.equal(protocol, "desktop.layout_save");
    const request = payload as DesktopLayoutSaveRequest;
    requests.push(structuredClone(request));
    assert.deepEqual(request.precondition, {
      target_type: "desktop.layout", target_id: request.snapshot.desktop_id,
      expected_revision: request.snapshot.revision,
    });
    persisted = { ...structuredClone(request.snapshot), revision: request.snapshot.revision + 1, saved_at_unix_ms: 10 };
    return structuredClone(persisted) as TResponse;
  };
  const runtime = createDesktopLayoutRuntime(invoke);
  runtime.bindOwner("synthetic-layout-owner");
  const first = await runtime.save(createLayoutSnapshot(state));
  state = windowReducer(state, { type: "layout.projection_save_succeeded", revision: first.revision });
  state = windowReducer(state, { type: "window.close", windowId: "file-one" });
  const second = await runtime.save(createLayoutSnapshot(state));
  assert.equal(first.revision, 1);
  assert.equal(second.revision, 2);
  assert.deepEqual(requests.map(request => request.precondition.expected_revision), [0, 1]);
  const records = requests[1]?.snapshot.desktops[0]?.windows ?? [];
  assert.equal(records.length, 2);
  assert.deepEqual(records.map(window => window.window_id), ["file-one", "file-two"]);
  assert.ok(records.every(window => window.target_id === "system.local_file_manager"));
  assert.equal(records[0]?.presentation, "closed");
  const coldRuntime = createDesktopLayoutRuntime(invoke);
  coldRuntime.bindOwner("synthetic-layout-owner");
  assert.deepEqual(await coldRuntime.load(), second);
});

test("remote layouts are process-local, owner-isolated and inherit only the personal surface", async () => {
  const calls: string[] = [];
  const invoke = async <TRequest, TResponse>(
    command: string,
    _protocol: string,
    _payload: TRequest,
  ) => {
    calls.push(command);
    assert.equal(command, "desktop_layout_load");
    return personalLayout() as TResponse;
  };
  const runtime = createDesktopLayoutRuntime(invoke, () => 123);
  runtime.bindOwner("person-a");
  const id = desktopLayoutIdForWorkspace("remote-one", false);
  const first = await runtime.load(id);
  assert.deepEqual(first.host_window, { width: 1600, height: 1000 });
  assert.equal(first.ui_scale, 1.25);
  assert.deepEqual(first.desktops[0]?.windows, []);
  const saved = await runtime.save({
    ...first,
    desktops: [{ ...first.desktops[0]!, name: "Temporary" }],
  });
  assert.equal(saved.revision, 1);
  assert.equal(saved.saved_at_unix_ms, 123);
  await runtime.load(desktopLayoutIdForWorkspace("remote-two", false));
  assert.equal((await runtime.load(id)).desktops[0]?.name, "Temporary");
  runtime.remember({
    ...personalLayout(),
    host_window: { width: 1800, height: 1100 },
    ui_scale: 1.5,
  });
  const reconnected = await runtime.load(id);
  assert.equal(reconnected.desktops[0]?.name, "Temporary");
  assert.deepEqual(reconnected.host_window, { width: 1800, height: 1100 });
  runtime.bindOwner("person-b");
  assert.notEqual((await runtime.load(id)).desktops[0]?.name, "Temporary");
  runtime.bindOwner("person-a");
  assert.equal((await runtime.load(id)).desktops[0]?.name, "Temporary");
  await runtime.removeInstanceProjection(id, "component_view", "not-present");
  assert.deepEqual(calls, ["desktop_layout_load", "desktop_layout_load"]);
  const restarted = createDesktopLayoutRuntime(invoke);
  restarted.bindOwner("person-a");
  assert.notEqual((await restarted.load(id)).desktops[0]?.name, "Temporary");
});

test("remote logical desktops cannot replace the selected personal desktop host geometry", async () => {
  const personal = personalLayout();
  personal.desktops.push({
    desktop_id: "desktop.2", name: "Large", host_window: { width: 2_000, height: 1_200 },
    windows: [], active_window_id: null,
  });
  personal.active_desktop_id = "desktop.2";
  const calls: string[] = [];
  const runtime = createDesktopLayoutRuntime(async <TRequest, TResponse>(command: string) => {
    calls.push(command);
    return structuredClone(personal) as TResponse;
  });
  runtime.bindOwner("person-a");
  const id = desktopLayoutIdForWorkspace("remote-one", false);
  const remote = await runtime.load(id);
  assert.deepEqual(remote.host_window, personal.desktops[1]?.host_window);
  const unrelated = { width: 960, height: 640 };
  const saved = await runtime.save({ ...remote, host_window: unrelated,
    desktops: remote.desktops.map((desktop) => ({ ...desktop, host_window: unrelated })),
  });
  assert.equal(saved.desktops[0]?.host_window, undefined);
  assert.deepEqual(saved.host_window, remote.host_window);
  assert.deepEqual((await runtime.load(id)).host_window, remote.host_window);
  assert.deepEqual(calls, ["desktop_layout_load"]);
});

test("server account replacement discards only that remote layout and fences late reads", async () => {
  let complete!: (snapshot: DesktopLayoutSnapshot) => void;
  const runtime = createDesktopLayoutRuntime(
    async <TRequest, TResponse>() =>
      (await new Promise<DesktopLayoutSnapshot>((resolve) => {
        complete = resolve;
      })) as TResponse,
  );
  runtime.bindOwner("same-native-person");
  runtime.remember(personalLayout());
  const first = desktopLayoutIdForWorkspace("account-server", false);
  const other = desktopLayoutIdForWorkspace("other-server", false);
  runtime.remember({ ...personalLayout(), desktop_id: first, revision: 10 });
  runtime.remember({ ...personalLayout(), desktop_id: other, revision: 20 });
  const late = runtime.load("desktop.personal");
  runtime.discardRemoteLayout(first);
  complete(personalLayout());
  await assert.rejects(
    late,
    (error: unknown) =>
      error instanceof DesktopRuntimeError &&
      error.code === "desktop.layout_context_changed",
  );
  assert.equal((await runtime.load(first)).revision, 0);
  assert.equal((await runtime.load(other)).revision, 20);
  assert.deepEqual(
    (await runtime.load(first)).host_window,
    personalLayout().host_window,
  );
});

test("late local layout reads cannot populate a renewed login session", async () => {
  let complete!: (snapshot: DesktopLayoutSnapshot) => void;
  const pending = new Promise<DesktopLayoutSnapshot>((resolve) => {
    complete = resolve;
  });
  const runtime = createDesktopLayoutRuntime(
    async <TRequest, TResponse>() => (await pending) as TResponse,
  );
  runtime.bindOwner("person-a");
  const read = runtime.load();
  runtime.bindOwner("person-a", true);
  complete(personalLayout());
  await assert.rejects(
    read,
    (error: unknown) =>
      error instanceof DesktopRuntimeError &&
      error.code === "desktop.layout_context_changed",
  );
});
