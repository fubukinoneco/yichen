import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { runInNewContext } from "node:vm";
import * as ts from "typescript";
import type {
  ComponentViewBinding,
  DesktopLayoutSnapshot,
} from "../../../.tmp/yichen-contracts/index.js";
import { ComponentBindingCompensationQueue } from "../src/components/component-binding-compensation.js";
import {
  type ComponentCatalogOpenResult,
  resolveComponentWindowViewportStyle,
} from "../src/components/component-catalog-model.js";
import { WorkspaceProjectionRefreshGuard } from "../src/platform/workspace-projection-refresh-guard.js";
import { createWorkspaceRuntime } from "../src/platform/workspace-runtime.js";
import { RemoteWorkspaceConnectionState } from "../src/platform/remote-capability-runtime.js";
import { switchWorkspaceProjection, WorkspaceProjectionExpiredError, WorkspaceSwitchRecoveryError } from "../src/app/private-system-startup.js";
import { WindowLifecycleOperationCoordinator } from "../src/windows/window-lifecycle-operation-coordinator.js";
import {
  createLayoutSnapshot,
  initialWindowManagerState,
  pendingComponentProjections,
  type WindowAction,
  type WindowManagerState,
  windowReducer,
} from "../src/windows/window-state.js";

function functionSources(path: string, names: string[]): string[] {
  const source = ts.createSourceFile(path, readFileSync(path, "utf8"), ts.ScriptTarget.Latest, true);
  const functions = new Map<string, string>();
  const visit = (node: ts.Node) => {
    if (ts.isFunctionDeclaration(node) && node.name && names.includes(node.name.text)) {
      assert.equal(functions.has(node.name.text), false);
      functions.set(node.name.text, node.getText(source));
    }
    if (ts.isVariableDeclaration(node) && ts.isIdentifier(node.name) &&
        names.includes(node.name.text) && node.initializer) {
      functions.set(node.name.text, `const ${node.getText(source)};`);
    }
    ts.forEachChild(node, visit);
  };
  visit(source);
  return names.map((name) => {
    const fn = functions.get(name);
    assert.ok(fn, `Missing production function: ${name}`);
    return fn;
  });
}

// Exercise the real UI handlers with isolated ports, not a duplicate open flow.
const handlers = ts.transpileModule([
  ...functionSources("apps/yichen-desktop-ui/src/app/use-app-controller.ts", [
    "openCatalogComponent", "openCatalogComponentNow", "compensateUnmaterializedBinding",
    "selectWorkspace", "cancelWorkspaceConnection",
  ]),
  ...functionSources("apps/yichen-desktop-ui/src/ui/desktop-shell.tsx", ["requestWindowOpen"]),
  "export { openCatalogComponent, requestWindowOpen, selectWorkspace };",
].join("\n"), {
  compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 },
}).outputText;

function deferred() {
  let resolve!: () => void;
  const promise = new Promise<void>((done) => { resolve = done; });
  return { promise, resolve };
}

const componentId = "fixture.remote";
const workspaceId = "fixture-server";
const binding: ComponentViewBinding = {
  binding_id: "network-view-binding-fixture",
  instance_id: "network-instance-fixture",
  component_id: componentId,
  component_version: "1.0.0",
  title: "Remote A",
  view_id: "main",
  view_kind: "window",
  trust_level: "system",
  render_target: { kind: "host_builtin", renderer_id: "fixture.remote" },
  geometry: {
    min_width: 280, min_height: 240, default_width: 400, default_height: 300,
    max_width: null, max_height: null, resizable: true,
  },
  desktop_session_id: "fixture-session",
  logical_desktop_id: "desktop.main",
  viewport_style_id: "standard",
  style_profile_ref: "fixture.remote.standard",
  background_policy: "none",
  effect_ids: [],
  state: "active",
  revision: 3,
};
const localWindow = {
  id: "workspace-summary:local",
  kind: "workspace_summary",
  contextRef: "personal-workspace",
  title: "Local B",
  rect: { x: 72, y: 56, width: 560, height: 340 },
  minWidth: 360,
  minHeight: 240,
} as const;

function fixture(held: "catalog" | "create" | "activate", local = false) {
  const wireEntered = deferred();
  const response = deferred();
  const lifecycle = new WindowLifecycleOperationCoordinator();
  const guard = new WorkspaceProjectionRefreshGuard();
  const compensations = new ComponentBindingCompensationQueue();
  const exitPlanActive = { current: false };
  const latestWindowManager = { current: initialWindowManagerState };
  const latestState = { current: {
    busy: { component: false },
    privateSystems: { status: "ready", value: { workspacePage: {
      kind: local ? "local_personal" : "server", workspace_id: workspaceId,
      components: [{ component_id: componentId, availability: "available", service_mode: "workspace_service" }],
    } } },
    windowManager: latestWindowManager.current,
  } };
  const calls: string[] = [];
  const releases: Array<[string, number]> = [];
  const layouts: DesktopLayoutSnapshot[] = [];
  const diagnostics: unknown[] = [];
  const waitFor = async <T>(step: string, result: T) => {
    calls.push(step);
    if (step === held) {
      wireEntered.resolve();
      await response.promise;
    }
    return result;
  };
  const dispatchWindow = (action: WindowAction) => {
    latestState.current.windowManager = windowReducer(latestState.current.windowManager, action);
    latestWindowManager.current = latestState.current.windowManager;
  };
  const exports = {} as {
    openCatalogComponent(id: string): Promise<ComponentCatalogOpenResult>;
    requestWindowOpen(window: typeof localWindow): void;
  };
  runInNewContext(handlers, {
    exports,
    useCallback: (fn: unknown) => fn,
    windowLifecycleOperations: lifecycle,
    workspaceProjectionRefreshGuard: { current: guard },
    workspaceSwitchInFlight: { current: null },
    identityLogoutInFlight: { current: false },
    exitPlanActive,
    exitRecovery: { current: { terminalPending: false } },
    latestState,
    latestWindowManager,
    dispatchWindow,
    windowReducer,
    pendingComponentProjections,
    resolveComponentWindowViewportStyle,
    dispatch: (action: { type: string }) => {
      latestState.current.busy.component = action.type === "command.started";
    },
    recordYichenDiagnostic: (diagnostic: unknown) => diagnostics.push(diagnostic),
    componentBindingCompensations: compensations,
    componentRuntime: {
      catalog: () => waitFor("catalog", {
        catalog: { generation: 1, catalog_hash: "b".repeat(64) },
        components: [{
          component_id: componentId, enabled: true, default_view_id: binding.view_id,
          default_viewport_style_id: binding.viewport_style_id,
          viewport_styles: [{ viewport_style_id: binding.viewport_style_id, supported_view_ids: [binding.view_id] }],
        }],
      }),
      list: () => waitFor("list", { instances: [] }),
      create: () => waitFor("create", { status: "created", instance: {
        instance_id: binding.instance_id, state: "active", revision: 1,
      } }),
      activate: () => waitFor("activate", binding),
      release: (id: string, revision: number) => {
        releases.push([id, revision]);
        return Promise.resolve({ ...binding, state: "released", revision: revision + 1 });
      },
    },
    saveLayout: (manager: WindowManagerState) => {
      layouts.push(createLayoutSnapshot(manager));
      return Promise.resolve(manager.layoutRevision + 1);
    },
  });
  return {
    ...exports, lifecycle, guard, exitPlanActive, latestWindowManager, layouts, calls, releases,
    wireEntered: wireEntered.promise, finish: response.resolve, diagnostics,
  };
}

test("a slow A can be abandoned or replaced by B before A returns; selection stays on B", async () => {
  const state = new RemoteWorkspaceConnectionState();
  const slow = [deferred(), deferred()];
  const requested: string[] = [];
  const shown: string[] = [];
  const pending = { current: null as null | { name: string; cancel(): void } };
  const latestState = { current: {
    busy: { workspace: false }, windowManager: initialWindowManagerState,
    privateSystems: { status: "ready", value: {
      workspacePage: { workspace_id: "home", kind: "local_personal" },
      workspaces: { entries: [
        { workspace_id: "a", kind: "server", display_name: "Slow A", connection_state: "disconnected" },
        { workspace_id: "b", kind: "server", display_name: "Ready B", connection_state: "connected" },
      ] },
    } },
  } };
  const exports = {} as { selectWorkspace(id: string, state: RemoteWorkspaceConnectionState): Promise<void> };
  let call = 0;
  const runtime = createWorkspaceRuntime(async <TRequest, TResponse>(command: string, _name: string, payload: TRequest) => {
    const id = (payload as { workspace_id: string }).workspace_id;
    requested.push(`${command}:${id}`);
    if (command === "workspace_interconnect_reconnect") await slow[call++]!.promise;
    return { active_workspace_id: id, entries: [] } as TResponse;
  });
  runInNewContext(handlers, {
    exports, latestState, switchWorkspaceProjection, WorkspaceProjectionExpiredError,
    WorkspaceSwitchRecoveryError, createLayoutSnapshot, workspaceRuntime: runtime,
    workspaceProjectionRefreshGuard: { current: new WorkspaceProjectionRefreshGuard() },
    workspaceSwitchInFlight: { current: null }, exitPlanActive: { current: false },
    useCallback: (fn: unknown) => fn, setPendingWorkspace: (p: typeof pending.current) => { pending.current = p; },
    workspacePageRuntime: { get: async (id: string) => ({ workspace_id: id, kind: "server" }) },
    desktopLayout: { load: async () => ({}), remember() {} }, desktopLayoutIdForWorkspace: (id: string) => id,
    disposeAllComponentInstanceResources() {}, appReducer: (current: unknown) => current,
    dispatch(action: { type: string; workspacePage?: { workspace_id: string } }) {
      if (action.type === "workspace.changed") shown.push(action.workspacePage!.workspace_id);
      latestState.current.busy.workspace = action.type === "command.started";
    },
  });
  const first = exports.selectWorkspace("a", state);
  const staleCancel = pending.current!.cancel;
  staleCancel();
  const second = exports.selectWorkspace("a", state);
  staleCancel();
  assert.equal(pending.current?.name, "Slow A");
  await exports.selectWorkspace("b", state);
  assert.deepEqual(shown, ["b"]);
  slow.forEach((response) => response.resolve());
  await Promise.all([first, second]);
  assert.deepEqual(requested, ["workspace_interconnect_reconnect:a", "workspace_interconnect_reconnect:a", "workspace_switch:b"]);
  assert.deepEqual(shown, ["b"]);
  assert.equal(latestState.current.busy.workspace, false);
  assert.equal(pending.current, null);
});

for (const stage of ["catalog", "create", "activate"] as const) {
  test(`an independent local open finishes while remote component ${stage} waits`, async () => {
    const desktop = fixture(stage);
    const remoteOpen = desktop.openCatalogComponent(componentId);
    await desktop.wireEntered;
    desktop.requestWindowOpen(localWindow);
    assert.ok(desktop.latestWindowManager.current.windows.some((window) => window.id === localWindow.id));
    assert.equal(desktop.layouts.length, 0);

    desktop.finish();
    assert.equal((await remoteOpen).status, "opened");
    assert.deepEqual(desktop.calls, ["catalog", "list", "create", "activate"]);
    assert.equal(desktop.layouts.length, 1);
    const saved = desktop.layouts[0]?.desktops[0]?.windows ?? [];
    assert.ok(saved.some((window) => window.window_id === localWindow.id));
    assert.ok(saved.some((window) => window.target_id === binding.instance_id));
    assert.equal(desktop.releases.length, 0);
    assert.equal(desktop.diagnostics.length, 0);
  });
}

test("workspace selection invalidates a held catalog before component mutations", async () => {
  const desktop = fixture("catalog");
  const pending = desktop.openCatalogComponent(componentId);
  await desktop.wireEntered;
  desktop.requestWindowOpen(localWindow);
  desktop.guard.invalidateAll();
  desktop.finish();
  assert.equal((await pending).status, "failed");
  assert.deepEqual(desktop.calls, ["catalog"]);
  assert.equal(desktop.layouts.length, 0);
});

test("a late confirmed binding is released once and never projected after exit begins", async () => {
  const desktop = fixture("activate");
  const pending = desktop.openCatalogComponent(componentId);
  await desktop.wireEntered;
  desktop.requestWindowOpen(localWindow);
  desktop.exitPlanActive.current = true;
  desktop.finish();
  assert.equal((await pending).status, "failed");
  assert.ok(desktop.latestWindowManager.current.windows.some((window) => window.id === localWindow.id));
  assert.ok(!desktop.latestWindowManager.current.windows.some((window) => window.kind === "component_view"));
  assert.deepEqual(desktop.releases, [[binding.binding_id, binding.revision]]);
  assert.equal(desktop.layouts.length, 0);
});

test("an ordinary open does not pass a local component lifecycle transition", async () => {
  const desktop = fixture("activate", true);
  const pending = desktop.openCatalogComponent(componentId);
  await desktop.wireEntered;
  desktop.requestWindowOpen(localWindow);
  assert.ok(!desktop.latestWindowManager.current.windows.some((window) => window.id === localWindow.id));
  desktop.finish();
  assert.equal((await pending).status, "opened");
  await desktop.lifecycle.synchronize();
  assert.ok(desktop.latestWindowManager.current.windows.some((window) => window.id === localWindow.id));
});
