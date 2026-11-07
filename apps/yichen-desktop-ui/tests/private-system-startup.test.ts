import assert from "node:assert/strict";
import test from "node:test";

import {
  loadWorkspaceScopedLayout,
  PrivateSystemReadError,
  privateSystemReadErrorMessage,
  readPrivateSystemStage,
  switchWorkspaceProjection,
  WorkspaceProjectionExpiredError,
  WorkspaceSwitchRecoveryError,
} from "../src/app/private-system-startup.js";
import { createWorkspaceInterconnectRuntime } from "../src/platform/workspace-interconnect-runtime.js";

test("private reads identify their actual stage without exposing raw failure data", async () => {
  for (const stage of [
    "mode",
    "visual_preferences",
    "workspace_snapshot",
    "workspace_page",
    "layout",
  ] as const) {
    for (const read of [
      () => {
        throw new Error("private user path and credential material");
      },
      () => Promise.reject("private user path and credential material"),
    ]) {
      await assert.rejects(readPrivateSystemStage(stage, read), (cause) => {
        assert.ok(cause instanceof PrivateSystemReadError);
        assert.equal(cause.stage, stage);
        const message = privateSystemReadErrorMessage(cause);
        assert.match(message, /身份已验证/);
        assert.match(message, new RegExp(cause.code));
        assert.doesNotMatch(
          message,
          /private user path|credential material|密码错误/,
        );
        return true;
      });
    }
  }
});

test("nested private reads preserve a precise failure and an expired identity scope", async () => {
  const original = new Error("private diagnostic remains an internal cause");
  await assert.rejects(
    readPrivateSystemStage("workspace_page", () => {
      throw original;
    }),
    (cause) => {
      assert.ok(cause instanceof PrivateSystemReadError);
      assert.equal(cause.cause, original);
      assert.doesNotMatch(String(cause), /private diagnostic/);
      return true;
    },
  );
  await assert.rejects(
    readPrivateSystemStage("workspace_snapshot", () =>
      readPrivateSystemStage("layout", () => {
        throw new Error("layout unreadable");
      }),
    ),
    (cause) =>
      cause instanceof PrivateSystemReadError && cause.stage === "layout",
  );
  const expired = new WorkspaceProjectionExpiredError();
  await assert.rejects(
    readPrivateSystemStage("workspace_snapshot", () => {
      throw expired;
    }),
    (cause) => cause === expired,
  );
  assert.equal(
    await readPrivateSystemStage("mode", () => "personal"),
    "personal",
  );
});

test("an expired workspace projection never loads a layout or rolls back the new selection", async () => {
  let current = true;
  let layouts = 0;
  let switches = 0;
  await assert.rejects(
    switchWorkspaceProjection({
      currentWorkspaceId: "local",
      targetWorkspaceId: "remote",
      switchWorkspace: async () => {
        switches += 1;
        current = false;
        return { entries: [] };
      },
      listWorkspaces: async () => ({ entries: [] }),
      loadWorkspacePage: async (workspaceId) => ({
        workspace_id: workspaceId,
        kind: "server",
      }),
      layoutIdForWorkspace: (workspaceId) => workspaceId,
      loadLayout: async () => {
        layouts += 1;
        return null;
      },
      isCurrent: () => current,
    }),
    WorkspaceProjectionExpiredError,
  );
  assert.equal(layouts, 0);
  assert.equal(switches, 1);
});

test("same-server account refresh reloads its page and layout instead of treating the ID as unchanged", async () => {
  const order: string[] = [];
  const result = await switchWorkspaceProjection({
    currentWorkspaceId: "server",
    targetWorkspaceId: "server",
    switchWorkspace: async (id) => {
      order.push("activate");
      return { active_workspace_id: id, entries: [] };
    },
    listWorkspaces: async () => ({ entries: [] }),
    loadWorkspacePage: async (id) => {
      order.push("new-account-page");
      return { workspace_id: id, kind: "server", role: "member" };
    },
    layoutIdForWorkspace: (id) => id,
    loadLayout: async () => {
      order.push("new-account-layout");
      return { windows: [] };
    },
  });
  assert.equal(result.status, "switched");
  assert.equal(result.workspacePage.role, "member");
  assert.deepEqual(order, [
    "activate",
    "new-account-page",
    "new-account-layout",
  ]);
});

test("startup restores saved offline entries with only the local snapshot command", async () => {
  const commands: string[] = [];
  const workspaces = {
    active_workspace_id: "local",
    entries: [
      { workspace_id: "local", is_current: true },
      { workspace_id: "saved-offline", is_current: false },
    ],
  };
  const runtime = createWorkspaceInterconnectRuntime(
    async <TRequest, TResponse>(
      command: string,
      _protocol: string,
      _payload: TRequest,
    ) => {
      commands.push(command);
      return { workspaces } as TResponse;
    },
  );
  const result = await loadWorkspaceScopedLayout({
    listWorkspaces: async () => (await runtime.snapshot()).workspaces,
    loadWorkspacePage: async (workspaceId) => ({
      workspace_id: workspaceId,
      kind: "local_personal",
    }),
    layoutIdForWorkspace: (workspaceId) => workspaceId,
    loadLayout: async (layoutId) => layoutId,
  });
  assert.equal(result.workspaces.entries[1]?.workspace_id, "saved-offline");
  assert.deepEqual(commands, ["workspace_interconnect_snapshot"]);
  assert.equal(result.layout, "local");
});

test("workspace startup resolves page before selecting and loading its layout", async () => {
  const order: string[] = [];
  const result = await loadWorkspaceScopedLayout({
    listWorkspaces: async () => {
      order.push("workspace:list");
      return {
        entries: [
          { workspace_id: "workspace.personal", is_current: false },
          { workspace_id: "server.family", is_current: true },
        ],
        active_workspace_id: "server.family",
      };
    },
    loadWorkspacePage: async (workspaceId) => {
      order.push(`workspace:page:${workspaceId}`);
      return { workspace_id: workspaceId, kind: "remote_server" };
    },
    layoutIdForWorkspace: (workspaceId, localPersonal) => {
      order.push(`layout:id:${workspaceId}:${localPersonal}`);
      return "desktop.workspace_family";
    },
    loadLayout: async (layoutId) => {
      order.push(`layout:load:${layoutId}`);
      return { desktop_id: layoutId };
    },
  });

  assert.equal(result.layout.desktop_id, "desktop.workspace_family");
  assert.deepEqual(order, [
    "workspace:list",
    "workspace:page:server.family",
    "layout:id:server.family:false",
    "layout:load:desktop.workspace_family",
  ]);
});

test("workspace switch rolls the backend back and reloads the old projection when target layout fails", async () => {
  const switched: string[] = [];
  const result = await switchWorkspaceProjection({
    currentWorkspaceId: "workspace.personal",
    targetWorkspaceId: "server.family",
    switchWorkspace: async (workspaceId) => {
      switched.push(workspaceId);
      return {
        active_workspace_id: workspaceId,
        entries: [
          {
            workspace_id: workspaceId,
            is_current: true,
          },
        ],
      };
    },
    listWorkspaces: async () => {
      throw new Error(
        "reconciliation must not run after a successful rollback",
      );
    },
    loadWorkspacePage: async (workspaceId) => ({
      workspace_id: workspaceId,
      kind: workspaceId === "workspace.personal" ? "local_personal" : "server",
    }),
    layoutIdForWorkspace: (workspaceId) => `layout:${workspaceId}`,
    loadLayout: async (layoutId) => {
      if (layoutId === "layout:server.family") {
        throw new Error("target layout unavailable");
      }
      return { desktop_id: layoutId };
    },
  });

  assert.equal(result.status, "rolled_back");
  assert.equal(result.workspacePage.workspace_id, "workspace.personal");
  assert.equal(result.layout.desktop_id, "layout:workspace.personal");
  assert.deepEqual(switched, ["server.family", "workspace.personal"]);
});

test("workspace switch reconciles the actual backend projection when rollback fails", async () => {
  let targetLayoutAttempts = 0;
  const result = await switchWorkspaceProjection({
    currentWorkspaceId: "workspace.personal",
    targetWorkspaceId: "server.family",
    switchWorkspace: async (workspaceId) => {
      if (workspaceId === "workspace.personal") {
        throw new Error("rollback rejected");
      }
      return {
        active_workspace_id: workspaceId,
        entries: [{ workspace_id: workspaceId, is_current: true }],
      };
    },
    listWorkspaces: async () => ({
      active_workspace_id: "server.family",
      entries: [{ workspace_id: "server.family", is_current: true }],
    }),
    loadWorkspacePage: async (workspaceId) => ({
      workspace_id: workspaceId,
      kind: "server",
    }),
    layoutIdForWorkspace: (workspaceId) => `layout:${workspaceId}`,
    loadLayout: async (layoutId) => {
      if (layoutId === "layout:server.family") {
        targetLayoutAttempts += 1;
        if (targetLayoutAttempts === 1) {
          throw new Error("first target layout load failed");
        }
        return { desktop_id: layoutId };
      }
      throw new Error("unexpected layout");
    },
  });

  assert.equal(result.status, "reconciled");
  assert.equal(result.workspacePage.workspace_id, "server.family");
});

test("workspace switch exposes a recovery error instead of retaining a stale projection", async () => {
  await assert.rejects(
    switchWorkspaceProjection({
      currentWorkspaceId: "workspace.personal",
      targetWorkspaceId: "server.family",
      switchWorkspace: async (workspaceId) => ({
        active_workspace_id: workspaceId,
        entries: [{ workspace_id: workspaceId, is_current: true }],
      }),
      listWorkspaces: async () => {
        throw new Error("list unavailable");
      },
      loadWorkspacePage: async (workspaceId) => {
        throw new Error(`page unavailable: ${workspaceId}`);
      },
      layoutIdForWorkspace: (workspaceId) => `layout:${workspaceId}`,
      loadLayout: async (layoutId) => ({ desktop_id: layoutId }),
    }),
    WorkspaceSwitchRecoveryError,
  );
});
