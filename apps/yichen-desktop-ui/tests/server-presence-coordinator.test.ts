import assert from "node:assert/strict";
import test from "node:test";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";
import { RemoteWorkspaceConnectionState } from "../src/platform/remote-capability-runtime.js";
import { serverConversationRuntime } from "../src/platform/server-conversation-runtime.js";
import {
  createServerPresenceCoordinator,
  serverPresenceCoordinator,
} from "../src/platform/server-presence-coordinator.js";

const settle = () => new Promise<void>((resolve) => setTimeout(resolve, 0));

test("remote presence stops heartbeats and cleanup requests after disconnection until explicit recovery", {
  concurrency: false,
}, async (context) => {
  context.mock.timers.enable({ apis: ["setInterval"] });
  const connectionState = new RemoteWorkspaceConnectionState();
  let disconnected = true;
  let calls = 0;
  const coordinator = createServerPresenceCoordinator({
    ...serverConversationRuntime,
    connectionState,
    updatePresence: (workspaceId) =>
      connectionState.run(workspaceId, async () => {
        calls += 1;
        if (disconnected)
          throw new DesktopRuntimeError(
            "remote.response_receive_failed",
            "trace",
          );
        return { member_id: "e".repeat(32), presence: null };
      }),
  });
  const release = coordinator.acquireOnline("remote");
  await settle();
  assert.equal(calls, 1);
  context.mock.timers.tick(180_000);
  await settle();
  assert.equal(calls, 1);
  disconnected = false;
  connectionState.resume("remote");
  await settle();
  assert.equal(calls, 2);
  context.mock.timers.tick(45_000);
  await settle();
  assert.equal(calls, 3);
  disconnected = true;
  context.mock.timers.tick(45_000);
  await settle();
  assert.equal(calls, 4);
  release();
  await settle();
  assert.equal(calls, 4);
  connectionState.resume("remote");
  await settle();
  assert.equal(calls, 4);
});

test("clearing room activity immediately restores online presence and releases its timer", {
  concurrency: false,
}, async () => {
  const workspaceId = "f".repeat(32);
  const originalUpdate = serverConversationRuntime.updatePresence;
  const updates: Array<unknown> = [];
  serverConversationRuntime.updatePresence = async (_workspaceId, presence) => {
    updates.push(presence);
    return {
      member_id: "e".repeat(32),
      presence:
        presence === null
          ? null
          : {
              state: presence.state,
              status_text: presence.status_text,
              pixel_room: presence.pixel_room,
              updated_at_unix_ms: 1_800_000_000_000,
              expires_at_unix_ms: 1_800_000_060_000,
            },
    };
  };

  try {
    const releaseOnline = serverPresenceCoordinator.acquireOnline(workspaceId);
    await settle();
    serverPresenceCoordinator.publishActivity(workspaceId, {
      state: "focusing",
      status_text: "正在书桌前",
      pixel_room: null,
      ttl_ms: 120_000,
    });
    await settle();
    serverPresenceCoordinator.clearActivity(workspaceId);
    await settle();
    releaseOnline();
    await settle();

    assert.deepEqual(updates, [
      {
        state: "available",
        status_text: "在线",
        pixel_room: null,
        ttl_ms: 60_000,
      },
      {
        state: "focusing",
        status_text: "正在书桌前",
        pixel_room: null,
        ttl_ms: 120_000,
      },
      {
        state: "available",
        status_text: "在线",
        pixel_room: null,
        ttl_ms: 60_000,
      },
      null,
    ]);
  } finally {
    serverPresenceCoordinator.clearActivity(workspaceId);
    serverConversationRuntime.updatePresence = originalUpdate;
  }
});

test("two mounted room owners keep one workspace online until both release", {
  concurrency: false,
}, async () => {
  const workspaceId = "d".repeat(32);
  const originalUpdate = serverConversationRuntime.updatePresence;
  const updates: Array<unknown> = [];
  serverConversationRuntime.updatePresence = async (_workspaceId, presence) => {
    updates.push(presence);
    return {
      member_id: "c".repeat(32),
      presence:
        presence === null
          ? null
          : {
              state: presence.state,
              status_text: presence.status_text,
              pixel_room: presence.pixel_room,
              updated_at_unix_ms: 1_800_000_000_000,
              expires_at_unix_ms: 1_800_000_000_000 + presence.ttl_ms,
            },
    };
  };

  try {
    const releaseFirst = serverPresenceCoordinator.acquireOnline(workspaceId);
    await settle();
    const releaseSecond = serverPresenceCoordinator.acquireOnline(workspaceId);
    await settle();
    serverPresenceCoordinator.publishActivity(workspaceId, {
      state: "focusing",
      status_text: "正在茶桌旁",
      pixel_room: {
        x_per_mille: 580,
        y_per_mille: 790,
        activity: "furniture",
        furniture_id: "tea_table",
      },
      ttl_ms: 120_000,
    });
    await settle();
    releaseFirst();
    await settle();

    assert.notEqual(updates.at(-1), null);
    assert.deepEqual((updates.at(-1) as { pixel_room?: unknown }).pixel_room, {
      x_per_mille: 580,
      y_per_mille: 790,
      activity: "furniture",
      furniture_id: "tea_table",
    });

    serverPresenceCoordinator.clearActivity(workspaceId);
    await settle();
    assert.notEqual(updates.at(-1), null);
    releaseSecond();
    await settle();
    assert.equal(updates.at(-1), null);
  } finally {
    serverPresenceCoordinator.clearActivity(workspaceId);
    serverConversationRuntime.updatePresence = originalUpdate;
  }
});

test("releasing one room activity lease preserves the other mounted projection", {
  concurrency: false,
}, async () => {
  const workspaceId = "a".repeat(32);
  const originalUpdate = serverConversationRuntime.updatePresence;
  const updates: Array<unknown> = [];
  serverConversationRuntime.updatePresence = async (_workspaceId, presence) => {
    updates.push(presence);
    return {
      member_id: "b".repeat(32),
      presence:
        presence === null
          ? null
          : {
              state: presence.state,
              status_text: presence.status_text,
              pixel_room: presence.pixel_room,
              updated_at_unix_ms: 1_800_000_000_000,
              expires_at_unix_ms: 1_800_000_000_000 + presence.ttl_ms,
            },
    };
  };

  try {
    const releaseOnline = serverPresenceCoordinator.acquireOnline(workspaceId);
    const sidebar = serverPresenceCoordinator.acquireActivity(workspaceId);
    const full = serverPresenceCoordinator.acquireActivity(workspaceId);
    sidebar.publish({
      state: "focusing",
      status_text: "侧栏状态",
      pixel_room: null,
      ttl_ms: 120_000,
    });
    full.publish({
      state: "focusing",
      status_text: "完整页面状态",
      pixel_room: null,
      ttl_ms: 120_000,
    });
    await settle();
    full.release();
    await settle();

    assert.equal(
      (updates.at(-1) as { status_text?: string }).status_text,
      "侧栏状态",
    );
    assert.notEqual(updates.at(-1), null);
    sidebar.release();
    releaseOnline();
    await settle();
    assert.equal(updates.at(-1), null);
  } finally {
    serverPresenceCoordinator.clearActivity(workspaceId);
    serverConversationRuntime.updatePresence = originalUpdate;
  }
});
