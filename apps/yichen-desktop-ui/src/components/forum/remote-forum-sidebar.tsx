import {
  ExternalLink,
  LoaderCircle,
  MessageSquareText,
  RefreshCw,
} from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";

import { effectAttributes } from "../../design/effects.js";
import {
  FORUM_LATEST_POSTS_ACTION,
  remoteCapabilityRuntime,
  SERVER_FORUM_CONTENT_ID,
  type WorkspaceCapabilityRuntimePort,
} from "../../platform/remote-capability-runtime.js";

export type ForumLatestPost = Readonly<{
  post_id: string;
  thread_id: string;
  board_id: string;
  thread_title: string;
  author_member_id: string;
  author_display_name: string;
  author_role_id: string;
  author_role_label: string;
  body_excerpt: string;
  created_at_unix_ms: number;
}>;

export type RemoteForumSidebarProps = Readonly<{
  workspaceId: string;
  onOpenThread: (boardId: string, threadId: string) => void;
  onOpenWindow: () => void;
  onProjectionRefresh: (workspaceId: string) => Promise<void>;
  capabilityRuntime?: WorkspaceCapabilityRuntimePort;
}>;

export type RemoteForumSidebarState = Readonly<{
  posts: ReadonlyArray<ForumLatestPost>;
  phase: "loading" | "ready" | "failed";
}>;

export function remoteForumSidebarScopeKey(workspaceId: string): string {
  return workspaceId;
}

export function remoteForumSidebarLoadingState(): RemoteForumSidebarState {
  return { posts: [], phase: "loading" };
}

const HEX_32 = /^[0-9a-f]{32}$/;
const timeFormatter = new Intl.DateTimeFormat("zh-CN", {
  month: "numeric",
  day: "numeric",
  hour: "2-digit",
  minute: "2-digit",
  hour12: false,
});

export function RemoteForumSidebar(props: RemoteForumSidebarProps) {
  return (
    <RemoteForumSidebarSession
      key={remoteForumSidebarScopeKey(props.workspaceId)}
      {...props}
    />
  );
}

function RemoteForumSidebarSession({
  workspaceId,
  onOpenThread,
  onOpenWindow,
  onProjectionRefresh,
  capabilityRuntime = remoteCapabilityRuntime,
}: RemoteForumSidebarProps) {
  const [state, setState] = useState<RemoteForumSidebarState>(
    remoteForumSidebarLoadingState,
  );
  const { phase, posts } = state;
  const generation = useRef(0);

  const load = useCallback(async () => {
    const requestGeneration = ++generation.current;
    setState(remoteForumSidebarLoadingState());
    try {
      const result = await capabilityRuntime.invoke({
        workspace_id: workspaceId,
        content_id: SERVER_FORUM_CONTENT_ID,
        action: FORUM_LATEST_POSTS_ACTION,
        effect: "read_only",
        arguments: { limit: 8 },
      });
      const next = parseLatestPosts(result, FORUM_LATEST_POSTS_ACTION);
      if (requestGeneration !== generation.current) return;
      setState({ phase: "ready", posts: next });
    } catch {
      if (requestGeneration === generation.current) {
        setState({ phase: "failed", posts: [] });
      }
    } finally {
      await onProjectionRefresh(workspaceId).catch(() => undefined);
    }
  }, [capabilityRuntime, onProjectionRefresh, workspaceId]);

  useEffect(() => {
    void load();
    return () => {
      generation.current += 1;
    };
  }, [load]);

  return (
    <section className="sidebar-surface remote-forum-sidebar">
      <header className="sidebar-heading">
        <MessageSquareText size={20} aria-hidden="true" />
        <div>
          <h1>论坛</h1>
          <p>服务器最新帖子</p>
        </div>
        <button
          className="remote-forum-sidebar__refresh"
          type="button"
          disabled={phase === "loading"}
          aria-label="刷新最新帖子"
          title="刷新"
          onClick={() => void load()}
          {...effectAttributes("press_feedback")}
        >
          <RefreshCw
            className={phase === "loading" ? "spin" : undefined}
            size={15}
            aria-hidden="true"
          />
        </button>
      </header>
      {phase === "loading" && posts.length === 0 ? (
        <p className="remote-forum-sidebar__state" role="status">
          <LoaderCircle className="spin" size={16} aria-hidden="true" />
          正在读取最新帖子
        </p>
      ) : phase === "failed" ? (
        <p className="sidebar-error" role="alert">
          最新帖子暂时不可读，请确认服务器仍在线。
        </p>
      ) : posts.length === 0 ? (
        <p className="sidebar-empty-copy">论坛还没有帖子。</p>
      ) : (
        <div className="remote-forum-sidebar__posts">
          {posts.map((post) => (
            <button
              type="button"
              key={post.post_id}
              onClick={() => onOpenThread(post.board_id, post.thread_id)}
              {...effectAttributes("press_feedback")}
            >
              <strong>{post.thread_title}</strong>
              <span>{post.body_excerpt}</span>
              <small>
                {post.author_display_name} · {post.author_role_label}
              </small>
              <time dateTime={new Date(post.created_at_unix_ms).toISOString()}>
                {timeFormatter.format(post.created_at_unix_ms)}
              </time>
            </button>
          ))}
        </div>
      )}
      <button
        className="sidebar-primary-command"
        type="button"
        onClick={onOpenWindow}
        {...effectAttributes("press_feedback")}
      >
        <ExternalLink size={15} aria-hidden="true" />
        打开论坛视窗
      </button>
    </section>
  );
}

export function parseLatestPosts(
  result: Awaited<ReturnType<WorkspaceCapabilityRuntimePort["invoke"]>>,
  expectedAction: string,
): ForumLatestPost[] {
  if (
    result.content_id !== SERVER_FORUM_CONTENT_ID ||
    result.action !== expectedAction ||
    typeof result.data !== "object" ||
    result.data === null
  ) {
    throw new Error("remote.capability_response_binding_invalid");
  }
  const posts = (result.data as { posts?: unknown }).posts;
  if (!Array.isArray(posts) || posts.length > 8 || !posts.every(isLatestPost)) {
    throw new Error("remote.capability_response_invalid");
  }
  for (let index = 1; index < posts.length; index += 1) {
    const previous = posts[index - 1];
    const current = posts[index];
    if (
      previous === undefined ||
      current === undefined ||
      previous.created_at_unix_ms < current.created_at_unix_ms ||
      (previous.created_at_unix_ms === current.created_at_unix_ms &&
        previous.post_id <= current.post_id)
    ) {
      throw new Error("remote.capability_response_invalid");
    }
  }
  return posts;
}

function isLatestPost(value: unknown): value is ForumLatestPost {
  if (typeof value !== "object" || value === null) return false;
  const post = value as Record<string, unknown>;
  return (
    typeof post.post_id === "string" &&
    HEX_32.test(post.post_id) &&
    typeof post.thread_id === "string" &&
    HEX_32.test(post.thread_id) &&
    typeof post.board_id === "string" &&
    HEX_32.test(post.board_id) &&
    typeof post.author_member_id === "string" &&
    HEX_32.test(post.author_member_id) &&
    visibleText(post.author_display_name, 128, false) &&
    visibleText(post.author_role_id, 64, false) &&
    visibleText(post.author_role_label, 128, false) &&
    visibleText(post.thread_title, 120, false) &&
    visibleText(post.body_excerpt, 280, true) &&
    typeof post.created_at_unix_ms === "number" &&
    Number.isSafeInteger(post.created_at_unix_ms) &&
    post.created_at_unix_ms > 0
  );
}

function visibleText(
  value: unknown,
  maxChars: number,
  allowWhitespace: boolean,
): value is string {
  return (
    typeof value === "string" &&
    value.length > 0 &&
    Array.from(value).length <= maxChars &&
    !Array.from(value).some((character) => {
      const point = character.codePointAt(0) ?? 0;
      return allowWhitespace
        ? (point <= 31 && point !== 9 && point !== 10 && point !== 13) ||
            point === 127
        : point <= 31 || point === 127;
    })
  );
}
