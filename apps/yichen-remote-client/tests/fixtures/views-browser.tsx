import { createRoot } from "react-dom/client";
import type { ServerConversationMessagePage, ServerConversationThreadSummary, ServerForumPost,
  ServerForumThreadSummary } from "../../../../.tmp/yichen-contracts/index.js";
import { ConversationView } from "../../frontend/src/conversation-view.js";
import type { ConversationPort } from "../../frontend/src/conversation-port.js";
import { ForumView } from "../../frontend/src/forum-view.js";
import type { ForumPort, ReplyInput } from "../../frontend/src/forum-port.js";
import { SessionMutationIntents } from "../../frontend/src/session-mutations.js";
import "../../frontend/src/styles.css";

// All business results are injected UI contracts, not native sessions/permissions or Host evidence.
const selected = { scope_epoch: "synthetic-view", workspace_id: "1".repeat(32), source_revision: "synthetic-source" };
const owner = new SessionMutationIntents(); owner.select([selected]);
const publicId = "2".repeat(32), groupId = "3".repeat(32);
const thread = (threadId: string, kind: "public_room" | "group", name: string): ServerConversationThreadSummary => ({
  thread_id: threadId, kind, display_name: name, peer_member_id: null, peer_role_id: null, peer_role_label: null,
  latest_thread_sequence: 1, latest_workspace_event_sequence: 1, last_read_thread_sequence: 0, unread_count: 1,
  last_message_preview: "Synthetic", updated_at_unix_ms: 1_800_000_000_000,
});
const messageRequests: string[] = [];
const pending = new Map<string, (page: ServerConversationMessagePage) => void>();
const conversation: ConversationPort = {
  async directory() { return { members: [], next_after_member_id: null, public_history_visibility: "all_active_members" }; },
  async threads() { return { snapshot_workspace_event_sequence: 1, next_before_thread_id: null,
    next_before_workspace_event_sequence: null, threads: [thread(publicId, "public_room", "公屏"), thread(groupId, "group", "Synthetic group")] }; },
  async messages(_workspace, threadId) { messageRequests.push(threadId); return new Promise((resolve) => pending.set(threadId, resolve)); },
  async sendMessage() { throw "synthetic.unused"; }, async markRead() { throw "synthetic.unused"; },
};
const forumThread: ServerForumThreadSummary = { thread_id: "4".repeat(32), board_id: "5".repeat(32),
  title: "Synthetic topic", author_member_id: "6".repeat(32), author_display_name: "Synthetic member",
  author_role_id: "member", author_role_label: "Member", state: "visible", created_at_unix_ms: 1_800_000_000_000,
  updated_at_unix_ms: 1_800_000_000_000, reply_count: 0, tag_ids: [], tag_labels: [] };
const post: ServerForumPost = { post_id: "7".repeat(32), thread_id: forumThread.thread_id, parent_post_id: null,
  quote_post_id: null, author_member_id: "6".repeat(32), author_display_name: "Synthetic member", author_role_id: "member",
  author_role_label: "Member", body_text: "Synthetic initial post", resource_quotes: [], state: "visible", revision: 1,
  created_at_unix_ms: 1_800_000_000_000, edited_at_unix_ms: null };
let postReads = 0, resolvePosts: (() => void) | undefined;
const writes: ReplyInput[] = [];
const postPage = () => ({ thread: forumThread, posts: [post], has_more_posts: false, next_cursor: null });
const forum: ForumPort = {
  async boards() { return { boards: [{ board_id: forumThread.board_id, display_name: "Synthetic board", description: "Synthetic",
    sort_order: 1, state: "visible" }], tags: [] }; },
  async threads() { return { threads: [forumThread], has_more_threads: false, next_cursor: null }; },
  async posts() {
    postReads += 1;
    if (postReads === 2) return new Promise((resolve) => { resolvePosts = () => resolve(postPage()); });
    return postPage();
  },
  async createThread() { throw "synthetic.wrong_mutation_kind"; },
  async reply(input) { writes.push(structuredClone(input)); return { post: { ...post, post_id: "8".repeat(32), body_text: input.body_text } }; },
};
declare global {
  interface Window { thinViewTest: { messageRequests: string[]; postReads: () => number; writes: ReplyInput[];
    finishMessage(threadId: string, body: string): void; finishPosts(): void } }
}
window.thinViewTest = {
  messageRequests, postReads: () => postReads, writes,
  finishMessage(threadId, body) {
    const finish = pending.get(threadId); if (!finish) throw new Error("No owned synthetic pending read");
    pending.delete(threadId); finish({ thread_id: threadId, next_before_thread_sequence: null, messages: [{
      message_id: "9".repeat(32), thread_id: threadId, author_member_id: "6".repeat(32), author_display_name: "Synthetic member",
      author_role_id: "member", author_role_label: "Member", author_role_kind: "member", reply_to_message_id: null,
      body_text: body, thread_sequence: 1, workspace_event_sequence: 1, created_at_unix_ms: 1_800_000_000_000,
    }] });
  },
  finishPosts() { if (!resolvePosts) throw new Error("No owned synthetic forum read"); const finish = resolvePosts; resolvePosts = undefined; finish(); },
};
createRoot(document.getElementById("root")!).render(location.pathname === "/forum"
  ? <ForumView selection={selected} owner={owner} runtime={forum} />
  : <ConversationView selection={selected} owner={owner} runtime={conversation} />);
