import { createRoot } from "react-dom/client";
import type {
  ServerForumPost,
  ServerForumThreadSummary,
  TransferTaskStatus,
} from "../../../../.tmp/yichen-contracts/index.js";
import forumCss from "../../src/components/forum/remote-forum-view.css?inline";
import { RemoteForumView } from "../../src/components/forum/remote-forum-view.js";
import { TransferCenterSource } from "../../src/components/transfers/transfer-center-view.js";
import tokensCss from "../../src/design/tokens.css?inline";
import type { WorkspaceCapabilityRuntimePort } from "../../src/platform/remote-capability-runtime.js";
import type { WorkspaceTransferRuntimePort } from "../../src/platform/workspace-transfer-runtime.js";
import baseCss from "../../src/styles.css?inline";

const params = new URLSearchParams(location.search);
const scene = params.get("surface");
const state = params.get("state");
const workspace = {
  workspace_id: "a".repeat(32),
  display_name: `协作服务器工作区：${"合成测试来源".repeat(7)}`,
  kind: "server" as const,
};
const now = Date.UTC(2026, 11, 20, 8);
const boardId = "b".repeat(32);
const author = {
  author_member_id: "c".repeat(32),
  author_display_name: "测试作者的长名称".repeat(6),
  author_role_id: "member",
  author_role_label: "一个较长的公开角色展示名称".repeat(3),
};
const threads: ServerForumThreadSummary[] = Array.from(
  { length: 6 },
  (_, i) => ({
    ...author,
    thread_id: (10 + i).toString(16).padStart(32, "0"),
    board_id: boardId,
    title:
      i === 0
        ? `研读讨论：${"包含中英文的较长主题名称 ProjectAtlas".repeat(3)}`
        : `第 ${i + 1} 个讨论主题`,
    state: "visible",
    reply_count: 3,
    tag_ids: [],
    tag_labels: [],
    created_at_unix_ms: now - i,
    updated_at_unix_ms: now - i,
  }),
);
const forumRuntime: WorkspaceCapabilityRuntimePort = {
  async invoke({ content_id, action, arguments: args, effect }) {
    if (effect !== "read_only") throw new Error("Unexpected fixture write");
    const result = (data: unknown) => ({ content_id, action, data });
    if (action === "forum.boards_list")
      return result({
        boards: [
          {
            board_id: boardId,
            display_name: "合成研读版块".repeat(8),
            description: "读书笔记",
            state: "visible",
            sort_order: 1,
          },
        ],
      });
    if (action === "forum.tags_list")
      return result({ tags: [{ tag_id: "e".repeat(32), label: "项目研读" }] });
    if (action === "forum.threads_list") {
      const last = threads[4];
      if (!last) throw new Error("Missing fixture page cursor");
      if (state === "empty")
        return result({
          threads: [],
          has_more_threads: false,
          next_cursor: null,
        });
      const first = !("before_thread_id" in args);
      return result({
        threads: first ? threads.slice(0, 5) : threads.slice(5),
        has_more_threads: first,
        next_cursor: first
          ? {
              thread_id: last.thread_id,
              updated_at_unix_ms: last.updated_at_unix_ms,
            }
          : null,
      });
    }
    if (action === "forum.thread_get") {
      const thread = threads.find(
        (entry) => entry.thread_id === args.thread_id,
      );
      if (!thread) throw new Error("Unknown fixture thread");
      const post: ServerForumPost = {
        ...author,
        thread_id: thread.thread_id,
        post_id: "d".repeat(32),
        body_text:
          "这里是合成正文，用于检查长文字和键盘操作。\n" +
          "FixtureAttachment_Name_".repeat(12),
        resource_quotes: [],
        state: "visible",
        revision: 1,
        created_at_unix_ms: now,
      };
      return result({
        thread,
        posts: [post],
        has_more_posts: false,
        next_cursor: null,
      });
    }
    throw new Error(`Unexpected fixture action ${action}`);
  },
};
const rows: TransferTaskStatus[] = Array.from({ length: 4 }, (_, i) => ({
  identity: {
    protocol_version: 1,
    source_id: workspace.workspace_id,
    transfer_id: `task-${i}`,
    idempotency_key: `intent-${i}`,
  },
  category: "file",
  direction: i === 2 ? "upload" : "download",
  state: i >= 2 ? "effect_uncertain" : "transferring",
  total_bytes: 1_643_384_346,
  verified_bytes: 906_399_025,
  sent_bytes: 1_200_000_000,
  accepted_sequence: i + 1,
  revision: 1,
  display_name:
    i === 0
      ? `冬季研究记录-${"ScientificNotebookBackup_".repeat(8)}.zip`
      : `传输文件 ${i + 1}.zip`,
  owner:
    i === 1
      ? null
      : { member_id: "f".repeat(32), display_name: author.author_display_name },
  can_cancel: i === 0,
  error: null,
}));
const transferRuntime: WorkspaceTransferRuntimePort = {
  async queue({ workspace_id, after_sequence }) {
    if (state === "loading") return new Promise(() => {});
    if (state === "error") throw new Error("fixture.queue_offline");
    if (state === "empty")
      return { workspace_id, tasks: [], next_sequence: null };
    return {
      workspace_id,
      tasks: after_sequence === 0 ? rows.slice(0, 3) : rows.slice(3),
      next_sequence: after_sequence === 0 ? 3 : null,
    };
  },
  async query({ workspace_id, identity }) {
    const task = rows.find(
      (row) => row.identity.transfer_id === identity.transfer_id,
    );
    if (!task) throw new Error("Unknown fixture transfer");
    return { workspace_id, task, receipt: null };
  },
  async cancelDownload() {
    throw new Error("Unexpected fixture write");
  },
};
const root = document.getElementById("root");
if (!root) throw new Error("Fixture root missing");
const style = document.createElement("style");
style.textContent = [
  tokensCss,
  baseCss,
  forumCss,
  "#root{width:100%;max-width:1120px;margin-inline:auto;min-width:0}",
  params.has("embedded") ? "#root{width:360px;max-width:100%}" : "",
].join("\n");
document.head.append(style);
const refresh = async () => {};
createRoot(root).render(
  scene === "forum" ? (
    <RemoteForumView
      personId="fixture"
      workspaceId={workspace.workspace_id}
      presentation={params.has("embedded") ? "window" : "full_page"}
      onProjectionRefresh={refresh}
      capabilityRuntime={forumRuntime}
    />
  ) : (
    <TransferCenterSource
      personId="fixture"
      workspace={workspace}
      runtime={transferRuntime}
    />
  ),
);
