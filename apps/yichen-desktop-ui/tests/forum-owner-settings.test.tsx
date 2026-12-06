import assert from "node:assert/strict";
import test from "node:test";

import { renderToStaticMarkup } from "react-dom/server";
import { ForumOwnerSettings } from "../src/components/forum/forum-owner-settings.js";
import {
  createForumOwnerRuntime,
  type ForumOwnerCommandInvoker,
  type ForumOwnerSnapshot,
} from "../src/platform/forum-owner-runtime.js";

type RuntimeCall = Readonly<{
  tauri: string;
  protocol: string;
  payload: unknown;
}>;

const snapshot: ForumOwnerSnapshot = {
  schema_version: 1,
  workspace_id: "a".repeat(32),
  enabled: true,
  service_enabled: true,
  content_enabled: true,
  roles: [
    {
      role_id: "administrator",
      display_name: "管理员",
      kind: "administrator",
      rank: 200,
      system_role: true,
    },
    {
      role_id: "member",
      display_name: "普通用户",
      kind: "member",
      rank: 100,
      system_role: true,
    },
  ],
  boards: [
    {
      board_id: "1".repeat(32),
      display_name: "公告",
      description: "服务器公告与规则",
      state: "visible",
      sort_order: 10,
      allowed_role_ids: ["administrator", "member"],
    },
    {
      board_id: "2".repeat(32),
      display_name: "经验交流",
      description: "分享实践经验",
      state: "visible",
      sort_order: 20,
      allowed_role_ids: ["administrator"],
    },
  ],
  tags: [
    {
      tag_id: "3".repeat(32),
      label: "规划",
    },
  ],
  refreshed_at_unix_ms: 1_700_000_300_000,
};

test("forum owner controls live in the forum settings surface", () => {
  const html = renderToStaticMarkup(
    <ForumOwnerSettings
      workspaceId={snapshot.workspace_id}
      initialSnapshot={snapshot}
    />,
  );

  assert.match(html, /论坛所有者设置/);
  assert.match(html, /版块与访问范围/);
  assert.match(html, /总开关与入口角色统一在服务器管理的内容页面控制/);
  assert.match(html, /公告/);
  assert.match(html, /经验交流/);
  assert.match(html, /新建版块/);
  assert.match(html, /合并版块/);
  assert.match(html, /可见角色/);
  assert.match(html, /主题标签/);
  assert.match(html, /#规划/);
  assert.doesNotMatch(html, /向服务器工作区开放论坛/);
});

test("forum owner runtime is isolated from the general server runtime", async () => {
  const calls: RuntimeCall[] = [];
  const invoker: ForumOwnerCommandInvoker = async (
    tauri,
    protocol,
    payload,
  ) => {
    calls.push({ tauri, protocol, payload });
    return snapshot as never;
  };
  const runtime = createForumOwnerRuntime(invoker);

  await runtime.snapshot();
  await runtime.createBoard("经验交流", "分享实践经验", 30);
  await runtime.createTag("规划");
  await runtime.mergeBoard("1".repeat(32), "2".repeat(32));
  await runtime.setBoardRoles("2".repeat(32), ["member", "administrator"]);

  assert.deepEqual(calls, [
    {
      tauri: "server_control_forum_snapshot",
      protocol: "server.control.forum_snapshot",
      payload: {},
    },
    {
      tauri: "server_control_create_forum_board",
      protocol: "server.control.forum_board_create",
      payload: {
        display_name: "经验交流",
        description: "分享实践经验",
        sort_order: 30,
      },
    },
    {
      tauri: "server_control_create_forum_tag",
      protocol: "server.control.forum_tag_create",
      payload: { label: "规划" },
    },
    {
      tauri: "server_control_merge_forum_board",
      protocol: "server.control.forum_board_merge",
      payload: {
        source_board_id: "1".repeat(32),
        target_board_id: "2".repeat(32),
      },
    },
    {
      tauri: "server_control_set_forum_board_roles",
      protocol: "server.control.forum_board_roles_set",
      payload: {
        board_id: "2".repeat(32),
        allowed_role_ids: ["administrator", "member"],
      },
    },
  ]);
});
