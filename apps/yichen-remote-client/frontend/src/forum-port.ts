import type { RemoteMutationKeyLease } from "../../../yichen-desktop-ui/src/platform/remote-mutation-key-lease.js";
import { native, type Boards, type ForumMutation, type Posts, type PostCursor, type ReplyCreated, type Selection,
  type ThreadCreated, type ThreadCursor, type Threads } from "./native.js";
import type { WorkspaceRemoteCapabilityInvokeResult } from "../../../../.tmp/yichen-contracts/index.js";
import { nativeResultField } from "./native-result.js";

export interface ThreadInput { readonly board_id: string; readonly title: string; readonly body_text: string; readonly tag_ids: readonly string[] }
export interface ReplyInput { readonly thread_id: string; readonly parent_post_id: string | null; readonly quote_post_id: string | null; readonly body_text: string }
export interface ForumPort {
  boards(): Promise<Boards>;
  threads(boardId: string, cursor: ThreadCursor | null): Promise<Threads>;
  posts(threadId: string, cursor: PostCursor | null): Promise<Posts>;
  createThread(input: ThreadInput, lease: RemoteMutationKeyLease): Promise<ThreadCreated>;
  reply(input: ReplyInput, lease: RemoteMutationKeyLease): Promise<ReplyCreated>;
}
export interface ForumNativePort extends Pick<typeof native, "boards" | "threads" | "posts"> {
  forumMutate(selection: Selection, mutation: ForumMutation): Promise<WorkspaceRemoteCapabilityInvokeResult>;
}

export function createForumPort(selected: Selection, broker: ForumNativePort = native): ForumPort {
  const selection = Object.freeze({ ...selected });
  return Object.freeze({
    boards: () => broker.boards(selection),
    threads: (boardId, cursor) => broker.threads(selection, boardId, cursor),
    posts: (threadId, cursor) => broker.posts(selection, threadId, cursor),
    async createThread(input, lease) {
      const arguments_ = { board_id: input.board_id, title: input.title, body_text: input.body_text, tag_ids: [...input.tag_ids] };
      const mutationId = lease.keyFor(JSON.stringify({ workspaceId: selection.workspace_id, action: "forum.thread_create", ...arguments_ }));
      const result = await broker.forumMutate(selection, { kind: "create_thread", mutation_id: mutationId, ...arguments_ });
      const thread = nativeResultField<ThreadCreated["thread"]>(result, "server.forum", "forum.thread_create", "thread");
      const first_post = nativeResultField<ThreadCreated["first_post"]>(result, "server.forum", "forum.thread_create", "first_post");
      lease.clear(); return { thread, first_post };
    },
    async reply(input, lease) {
      const mutationId = lease.keyFor(JSON.stringify({ workspaceId: selection.workspace_id, action: "forum.reply_create", ...input }));
      const result = await broker.forumMutate(selection, { kind: "reply", mutation_id: mutationId, ...input });
      const post = nativeResultField<ReplyCreated["post"]>(result, "server.forum", "forum.reply_create", "post");
      lease.clear(); return { post };
    },
  } satisfies ForumPort);
}
