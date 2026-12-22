import {
  ArrowLeft,
  LoaderCircle,
  MessageSquarePlus,
  MessageSquareText,
  Quote,
  RefreshCw,
  Reply,
  Search,
  Send,
  Settings2,
  X,
} from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";

import type {
  ServerForumBoard,
  ServerForumPost,
  ServerForumResourceQuote,
  ServerForumTag,
  ServerForumThreadSummary,
} from "../../../../../.tmp/yichen-contracts/index.js";
import { effectAttributes } from "../../design/effects.js";
import {
  type ForumOwnerRuntimePort,
  type ForumOwnerSnapshot,
  forumOwnerRuntime,
} from "../../platform/forum-owner-runtime.js";
import { DesktopRuntimeError } from "../../platform/ipc-client.js";
import {
  FORUM_BOARDS_LIST_ACTION,
  FORUM_REPLY_CREATE_ACTION,
  FORUM_TAGS_LIST_ACTION,
  FORUM_THREAD_CREATE_ACTION,
  FORUM_THREAD_GET_ACTION,
  FORUM_THREADS_LIST_ACTION,
  RemoteMutationKeyLease,
  remoteCapabilityRuntime,
  SERVER_FORUM_CONTENT_ID,
  type WorkspaceCapabilityRuntimePort,
} from "../../platform/remote-capability-runtime.js";
import { ConnectionDebugExport } from "../workspaces/connection-debug-export.js";
import { useForumAppearanceStyle } from "./forum-appearance.js";
import { ForumAppearanceEditor } from "./forum-appearance-editor.js";
import { ForumOwnerSettings } from "./forum-owner-settings.js";

type ThreadCursor = Readonly<{
  updated_at_unix_ms: number;
  thread_id: string;
}>;
type PostCursor = Readonly<{
  created_at_unix_ms: number;
  post_id: string;
}>;
type ForumThreadDetail = Readonly<{
  thread: ServerForumThreadSummary;
  posts: ServerForumPost[];
  has_more_posts: boolean;
  next_cursor: PostCursor | null;
}>;
type ReplyReference = Readonly<{
  parentPostId: string | null;
  quotePostId: string | null;
  label: string;
}>;

const HEX_32 = /^[0-9a-f]{32}$/;
const forumTime = new Intl.DateTimeFormat("zh-CN", {
  month: "numeric",
  day: "numeric",
  hour: "2-digit",
  minute: "2-digit",
  hour12: false,
});
function visibleText(value: unknown, maxChars: number): value is string {
  return (
    typeof value === "string" &&
    value.length > 0 &&
    Array.from(value).length <= maxChars &&
    !Array.from(value).some((character) => {
      const codePoint = character.codePointAt(0) ?? 0;
      return codePoint <= 31 || codePoint === 127;
    })
  );
}

function forumBodyText(value: unknown): value is string {
  return (
    typeof value === "string" &&
    value.length > 0 &&
    Array.from(value).length <= 20_000 &&
    !Array.from(value).some((character) => {
      const codePoint = character.codePointAt(0) ?? 0;
      return (
        (codePoint <= 31 &&
          codePoint !== 9 &&
          codePoint !== 10 &&
          codePoint !== 13) ||
        codePoint === 127
      );
    })
  );
}

function positiveInteger(value: unknown): value is number {
  return Number.isSafeInteger(value) && typeof value === "number" && value > 0;
}

function nullableHex(value: unknown): value is string | null | undefined {
  return (
    value === null ||
    value === undefined ||
    (typeof value === "string" && HEX_32.test(value))
  );
}

function isResourceQuote(value: unknown): value is ServerForumResourceQuote {
  if (typeof value !== "object" || value === null) return false;
  const quote = value as Record<string, unknown>;
  return (
    (quote.scope === "personal_workspace" ||
      quote.scope === "server_workspace") &&
    positiveInteger(quote.resource_id) &&
    visibleText(quote.title, 160) &&
    visibleText(quote.summary, 512) &&
    visibleText(quote.cited_location, 256) &&
    (quote.thumbnail_ref === null ||
      quote.thumbnail_ref === undefined ||
      visibleText(quote.thumbnail_ref, 128))
  );
}

function isBoard(value: unknown): value is ServerForumBoard {
  if (typeof value !== "object" || value === null) return false;
  const board = value as Record<string, unknown>;
  return (
    typeof board.board_id === "string" &&
    HEX_32.test(board.board_id) &&
    visibleText(board.display_name, 80) &&
    visibleText(board.description, 512) &&
    board.state === "visible" &&
    Number.isInteger(board.sort_order)
  );
}

function isTag(value: unknown): value is ServerForumTag {
  if (typeof value !== "object" || value === null) return false;
  const tag = value as Record<string, unknown>;
  return (
    typeof tag.tag_id === "string" &&
    HEX_32.test(tag.tag_id) &&
    visibleText(tag.label, 32)
  );
}

function isThread(value: unknown): value is ServerForumThreadSummary {
  if (typeof value !== "object" || value === null) return false;
  const thread = value as Record<string, unknown>;
  const tagIds = thread.tag_ids;
  const tagLabels = thread.tag_labels;
  return (
    typeof thread.thread_id === "string" &&
    HEX_32.test(thread.thread_id) &&
    typeof thread.board_id === "string" &&
    HEX_32.test(thread.board_id) &&
    typeof thread.author_member_id === "string" &&
    HEX_32.test(thread.author_member_id) &&
    visibleText(thread.author_display_name, 128) &&
    visibleText(thread.author_role_id, 64) &&
    visibleText(thread.author_role_label, 128) &&
    visibleText(thread.title, 120) &&
    thread.state === "visible" &&
    positiveInteger(thread.created_at_unix_ms) &&
    positiveInteger(thread.updated_at_unix_ms) &&
    thread.updated_at_unix_ms >= thread.created_at_unix_ms &&
    Number.isSafeInteger(thread.reply_count) &&
    typeof thread.reply_count === "number" &&
    thread.reply_count >= 0 &&
    Array.isArray(tagIds) &&
    tagIds.length <= 12 &&
    tagIds.every((tag) => typeof tag === "string" && HEX_32.test(tag)) &&
    tagIds.every((tag, index) => {
      const previous = tagIds[index - 1];
      return index === 0 || (typeof previous === "string" && previous < tag);
    }) &&
    Array.isArray(tagLabels) &&
    tagLabels.length === tagIds.length &&
    tagLabels.every((label) => visibleText(label, 32))
  );
}

function isPost(value: unknown): value is ServerForumPost {
  if (typeof value !== "object" || value === null) return false;
  const post = value as Record<string, unknown>;
  return (
    typeof post.post_id === "string" &&
    HEX_32.test(post.post_id) &&
    typeof post.thread_id === "string" &&
    HEX_32.test(post.thread_id) &&
    nullableHex(post.parent_post_id) &&
    nullableHex(post.quote_post_id) &&
    typeof post.author_member_id === "string" &&
    HEX_32.test(post.author_member_id) &&
    visibleText(post.author_display_name, 128) &&
    visibleText(post.author_role_id, 64) &&
    visibleText(post.author_role_label, 128) &&
    forumBodyText(post.body_text) &&
    Array.isArray(post.resource_quotes) &&
    post.resource_quotes.length <= 16 &&
    post.resource_quotes.every(isResourceQuote) &&
    post.state === "visible" &&
    positiveInteger(post.revision) &&
    positiveInteger(post.created_at_unix_ms) &&
    (post.edited_at_unix_ms === null ||
      post.edited_at_unix_ms === undefined ||
      (positiveInteger(post.edited_at_unix_ms) &&
        post.edited_at_unix_ms >= post.created_at_unix_ms))
  );
}

function isThreadCursor(value: unknown): value is ThreadCursor {
  if (typeof value !== "object" || value === null) return false;
  const cursor = value as Record<string, unknown>;
  return (
    positiveInteger(cursor.updated_at_unix_ms) &&
    typeof cursor.thread_id === "string" &&
    HEX_32.test(cursor.thread_id)
  );
}

function isPostCursor(value: unknown): value is PostCursor {
  if (typeof value !== "object" || value === null) return false;
  const cursor = value as Record<string, unknown>;
  return (
    positiveInteger(cursor.created_at_unix_ms) &&
    typeof cursor.post_id === "string" &&
    HEX_32.test(cursor.post_id)
  );
}

function threadComesBefore(
  candidate: ServerForumThreadSummary,
  previous: ThreadCursor,
): boolean {
  return (
    candidate.updated_at_unix_ms < previous.updated_at_unix_ms ||
    (candidate.updated_at_unix_ms === previous.updated_at_unix_ms &&
      candidate.thread_id < previous.thread_id)
  );
}

function postComesAfter(
  candidate: ServerForumPost,
  previous: PostCursor,
): boolean {
  return (
    candidate.created_at_unix_ms > previous.created_at_unix_ms ||
    (candidate.created_at_unix_ms === previous.created_at_unix_ms &&
      candidate.post_id > previous.post_id)
  );
}

function mergeForumPosts(
  left: ReadonlyArray<ServerForumPost>,
  right: ReadonlyArray<ServerForumPost>,
): ServerForumPost[] {
  return [
    ...new Map(
      [...left, ...right].map((post) => [post.post_id, post]),
    ).values(),
  ].sort(
    (a, b) =>
      a.created_at_unix_ms - b.created_at_unix_ms ||
      a.post_id.localeCompare(b.post_id),
  );
}

function errorCode(error: unknown): string {
  if (error instanceof DesktopRuntimeError) return error.code;
  if (typeof error === "string") return error;
  if (error instanceof Error) return error.message;
  return "remote.capability_temporarily_unavailable";
}

function isDefinitiveRejection(error: unknown): boolean {
  return [
    "remote.capability_request_invalid",
    "remote.capability_arguments_invalid",
    "remote.capability_effect_mismatch",
    "remote.capability_forbidden",
    "remote.capability_disabled",
    "remote.capability_target_not_found",
    "remote.capability_operation_unsupported",
    "remote.capability_adapter_unavailable",
    "remote.capability_workspace_mismatch",
    "remote.idempotency_binding_invalid",
    "remote.idempotency_conflict",
  ].includes(errorCode(error));
}

export function messageForError(error: unknown, mutation = false): string {
  switch (errorCode(error)) {
    case "remote.capability_forbidden":
      return "当前角色没有使用论坛的权限。";
    case "remote.capability_disabled":
      return "服务器已关闭论坛。";
    case "remote.capability_target_not_found":
      return "所选内容已不存在，请刷新后重试。";
    case "remote.session_expired":
      return "服务器会话已过期，请重新连接工作区。";
    case "remote.capability_arguments_invalid":
      return "提交内容不符合服务器要求。";
    case "remote.capability_rate_limited":
      return "请求过于频繁，请稍后再试。";
    case "remote.name_resolution_failed":
      return "无法解析服务器地址，请检查网络或服务器地址。";
    case "remote.no_candidate_addresses":
    case "remote.candidate_address_invalid":
      return "服务器没有可用的连接地址。";
    case "remote.connection_timed_out":
      return "连接服务器超时，请确认服务器在线且端口已开放。";
    case "remote.port_closed_or_unreachable":
      return "无法连接服务器端口，请确认服务器已开放端口。";
    case "remote.tls_rejected":
    case "remote.tls_handshake_failed":
      return "服务器安全连接握手失败，尚不能判定证书是否匹配。";
    case "remote.tls_handshake_timed_out":
      return "服务器安全连接握手超时，请检查网络和目标服务状态。";
    case "remote.tls_configuration_failed":
      return "本机无法初始化安全连接配置。";
    case "remote.protocol_mismatch":
      return "目标端口不支持易辰互联协议，请核对服务器地址和端口。";
    case "remote.capability_temporarily_unavailable":
    case "server.membership_temporarily_unavailable":
      return "服务器暂时不可用，请稍后重试。";
    default:
      return mutation
        ? "未能确认服务器是否收到请求。保持内容不变后重试将沿用同一提交凭据。"
        : "读取服务器内容失败，请检查网络连接后重试。";
  }
}

function assertResultBinding(
  result: Awaited<ReturnType<typeof remoteCapabilityRuntime.invoke>>,
  action: string,
): unknown {
  if (
    result.content_id !== SERVER_FORUM_CONTENT_ID ||
    result.action !== action
  ) {
    throw new Error("remote.capability_response_binding_invalid");
  }
  return result.data;
}

function parseBoards(value: unknown): ServerForumBoard[] {
  if (typeof value !== "object" || value === null)
    throw new Error("invalid forum response");
  const boards = (value as { boards?: unknown }).boards;
  if (!Array.isArray(boards) || boards.length > 128 || !boards.every(isBoard)) {
    throw new Error("invalid forum response");
  }
  return boards;
}

function parseTags(value: unknown): ServerForumTag[] {
  if (typeof value !== "object" || value === null) {
    throw new Error("invalid forum response");
  }
  const tags = (value as { tags?: unknown }).tags;
  if (
    !Array.isArray(tags) ||
    tags.length > 256 ||
    !tags.every(isTag) ||
    tags.some((tag, index) => {
      const previous = tags[index - 1];
      return index > 0 && isTag(previous) && previous.tag_id >= tag.tag_id;
    })
  ) {
    throw new Error("invalid forum response");
  }
  return tags;
}

function parseThreads(
  value: unknown,
  expectedBoardId: string,
  requestCursor: ThreadCursor | null,
): Readonly<{
  threads: ServerForumThreadSummary[];
  hasMore: boolean;
  nextCursor: ThreadCursor | null;
}> {
  if (typeof value !== "object" || value === null)
    throw new Error("invalid forum response");
  const data = value as Record<string, unknown>;
  if (
    !Array.isArray(data.threads) ||
    data.threads.length > 50 ||
    !data.threads.every(isThread) ||
    typeof data.has_more_threads !== "boolean" ||
    (data.next_cursor !== null && !isThreadCursor(data.next_cursor))
  ) {
    throw new Error("invalid forum response");
  }
  const threads = data.threads as ServerForumThreadSummary[];
  const ids = new Set(threads.map((thread) => thread.thread_id));
  const cursor = data.next_cursor as ThreadCursor | null;
  const lastThread = threads.at(-1);
  if (
    ids.size !== threads.length ||
    threads.some((thread) => thread.board_id !== expectedBoardId) ||
    threads.some((thread, index) => {
      const previous =
        index === 0 ? requestCursor : (threads[index - 1] ?? null);
      return previous !== null && !threadComesBefore(thread, previous);
    }) ||
    (data.has_more_threads
      ? lastThread === undefined ||
        cursor === null ||
        cursor.updated_at_unix_ms !== lastThread.updated_at_unix_ms ||
        cursor.thread_id !== lastThread.thread_id
      : cursor !== null)
  ) {
    throw new Error("invalid forum response");
  }
  return {
    threads,
    hasMore: data.has_more_threads,
    nextCursor: cursor,
  };
}

function parseThreadDetail(
  value: unknown,
  expectedThreadId: string,
  requestCursor: PostCursor | null,
): ForumThreadDetail {
  if (typeof value !== "object" || value === null)
    throw new Error("invalid forum response");
  const data = value as Record<string, unknown>;
  if (
    !isThread(data.thread) ||
    !Array.isArray(data.posts) ||
    data.posts.length > 10 ||
    !data.posts.every(isPost) ||
    data.posts.some((post) => post.thread_id !== expectedThreadId) ||
    typeof data.has_more_posts !== "boolean" ||
    (data.next_cursor !== null && !isPostCursor(data.next_cursor))
  ) {
    throw new Error("invalid forum response");
  }
  const posts = data.posts as ServerForumPost[];
  const thread = data.thread as ServerForumThreadSummary;
  const ids = new Set(posts.map((post) => post.post_id));
  const cursor = data.next_cursor as PostCursor | null;
  const lastPost = posts.at(-1);
  if (
    thread.thread_id !== expectedThreadId ||
    ids.size !== posts.length ||
    posts.some((post, index) => {
      const previous = index === 0 ? requestCursor : (posts[index - 1] ?? null);
      return previous !== null && !postComesAfter(post, previous);
    }) ||
    (data.has_more_posts
      ? lastPost === undefined ||
        cursor === null ||
        cursor.created_at_unix_ms !== lastPost.created_at_unix_ms ||
        cursor.post_id !== lastPost.post_id
      : cursor !== null)
  ) {
    throw new Error("invalid forum response");
  }
  return {
    thread,
    posts,
    has_more_posts: data.has_more_posts,
    next_cursor: cursor,
  };
}

function parseCreated(value: unknown): Readonly<{
  thread: ServerForumThreadSummary;
  first_post: ServerForumPost;
}> {
  if (typeof value !== "object" || value === null)
    throw new Error("invalid forum response");
  const data = value as Record<string, unknown>;
  if (
    !isThread(data.thread) ||
    !isPost(data.first_post) ||
    data.thread.thread_id !== data.first_post.thread_id
  ) {
    throw new Error("invalid forum response");
  }
  return { thread: data.thread, first_post: data.first_post };
}

function parseReply(value: unknown, expectedThreadId: string): ServerForumPost {
  if (typeof value !== "object" || value === null) {
    throw new Error("invalid forum response");
  }
  const post = (value as { post?: unknown }).post;
  if (!isPost(post) || post.thread_id !== expectedThreadId) {
    throw new Error("invalid forum response");
  }
  return post;
}

export type RemoteForumViewProps = Readonly<{
  personId: string;
  workspaceId: string;
  onBack?: (() => void) | null;
  onProjectionRefresh: (workspaceId: string) => Promise<void>;
  presentation?: "full_page" | "window";
  initialBoardId?: string | null;
  initialThreadId?: string | null;
  ownerControlsEnabled?: boolean;
  ownerRuntime?: ForumOwnerRuntimePort;
  initialOwnerSnapshot?: ForumOwnerSnapshot | null;
  capabilityRuntime?: WorkspaceCapabilityRuntimePort;
}>;

export function remoteForumScopeKey(
  personId: string,
  workspaceId: string,
): string {
  return JSON.stringify([personId, workspaceId]);
}

export function RemoteForumView(props: RemoteForumViewProps) {
  return (
    <RemoteForumWorkspaceSession
      key={remoteForumScopeKey(props.personId, props.workspaceId)}
      {...props}
    />
  );
}

function RemoteForumWorkspaceSession({
  personId,
  workspaceId,
  onBack,
  onProjectionRefresh,
  presentation = "full_page",
  initialBoardId = null,
  initialThreadId = null,
  ownerControlsEnabled = false,
  ownerRuntime = forumOwnerRuntime,
  initialOwnerSnapshot = null,
  capabilityRuntime = remoteCapabilityRuntime,
}: RemoteForumViewProps) {
  const [boards, setBoards] = useState<ServerForumBoard[]>([]);
  const [tags, setTags] = useState<ServerForumTag[]>([]);
  const [selectedTagIds, setSelectedTagIds] = useState<string[]>([]);
  const [boardId, setBoardId] = useState("");
  const [threads, setThreads] = useState<ServerForumThreadSummary[]>([]);
  const [threadCursor, setThreadCursor] = useState<ThreadCursor | null>(null);
  const [selectedThreadId, setSelectedThreadId] = useState<string | null>(null);
  const [detail, setDetail] = useState<ForumThreadDetail | null>(null);
  const [title, setTitle] = useState("");
  const [body, setBody] = useState("");
  const [replyBody, setReplyBody] = useState("");
  const [replyReference, setReplyReference] = useState<ReplyReference | null>(
    null,
  );
  const [search, setSearch] = useState("");
  const [sortMode, setSortMode] = useState<"recent" | "replies" | "oldest">(
    "recent",
  );
  const [composerOpen, setComposerOpen] = useState(false);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [loading, setLoading] = useState(true);
  const [loadingThreads, setLoadingThreads] = useState(false);
  const [loadingTags, setLoadingTags] = useState(false);
  const [loadingDetail, setLoadingDetail] = useState(false);
  const [submitting, setSubmitting] = useState(false);
  const [submittingReply, setSubmittingReply] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [success, setSuccess] = useState<string | null>(null);
  const mutationLease = useRef(new RemoteMutationKeyLease());
  const replyMutationLease = useRef(new RemoteMutationKeyLease());
  const submitInFlight = useRef(false);
  const replyInFlight = useRef(false);
  const boardRequest = useRef(0);
  const tagRequest = useRef(0);
  const threadRequest = useRef(0);
  const detailRequest = useRef(0);
  const appearanceStyle = useForumAppearanceStyle(personId, workspaceId);
  const titleId = `remote-forum-title-${presentation}-${workspaceId}`;
  const visibleThreads = useMemo(() => {
    const query = search.trim().toLocaleLowerCase("zh-CN");
    const filtered =
      query.length === 0
        ? threads
        : threads.filter((thread) =>
            thread.title.toLocaleLowerCase("zh-CN").includes(query),
          );
    return [...filtered].sort((left, right) => {
      if (sortMode === "replies") {
        return (
          right.reply_count - left.reply_count ||
          right.updated_at_unix_ms - left.updated_at_unix_ms
        );
      }
      if (sortMode === "oldest") {
        return (
          left.created_at_unix_ms - right.created_at_unix_ms ||
          left.thread_id.localeCompare(right.thread_id)
        );
      }
      return (
        right.updated_at_unix_ms - left.updated_at_unix_ms ||
        right.thread_id.localeCompare(left.thread_id)
      );
    });
  }, [search, sortMode, threads]);

  const invoke = useCallback(
    async (
      request: Parameters<WorkspaceCapabilityRuntimePort["invoke"]>[0],
    ) => {
      try {
        return await capabilityRuntime.invoke(request);
      } finally {
        await onProjectionRefresh(workspaceId).catch(() => undefined);
      }
    },
    [capabilityRuntime, onProjectionRefresh, workspaceId],
  );

  const loadBoards = useCallback(async () => {
    const generation = ++boardRequest.current;
    setLoading(true);
    setError(null);
    try {
      const result = await invoke({
        workspace_id: workspaceId,
        content_id: SERVER_FORUM_CONTENT_ID,
        action: FORUM_BOARDS_LIST_ACTION,
        effect: "read_only",
        arguments: {},
      });
      const nextBoards = parseBoards(
        assertResultBinding(result, FORUM_BOARDS_LIST_ACTION),
      );
      if (generation !== boardRequest.current) return;
      setBoards(nextBoards);
      setBoardId((current) =>
        nextBoards.some((board) => board.board_id === current)
          ? current
          : initialBoardId !== null &&
              nextBoards.some((board) => board.board_id === initialBoardId)
            ? initialBoardId
            : (nextBoards[0]?.board_id ?? ""),
      );
    } catch (failure) {
      if (generation === boardRequest.current)
        setError(messageForError(failure));
    } finally {
      if (generation === boardRequest.current) setLoading(false);
    }
  }, [initialBoardId, invoke, workspaceId]);

  const loadTags = useCallback(async () => {
    const generation = ++tagRequest.current;
    setLoadingTags(true);
    try {
      const result = await invoke({
        workspace_id: workspaceId,
        content_id: SERVER_FORUM_CONTENT_ID,
        action: FORUM_TAGS_LIST_ACTION,
        effect: "read_only",
        arguments: {},
      });
      const nextTags = parseTags(
        assertResultBinding(result, FORUM_TAGS_LIST_ACTION),
      );
      if (generation !== tagRequest.current) return;
      setTags(nextTags);
      setSelectedTagIds((current) =>
        current.filter((tagId) => nextTags.some((tag) => tag.tag_id === tagId)),
      );
    } catch (failure) {
      if (generation === tagRequest.current) setError(messageForError(failure));
    } finally {
      if (generation === tagRequest.current) setLoadingTags(false);
    }
  }, [invoke, workspaceId]);

  const loadThreads = useCallback(
    async (
      targetBoardId: string,
      append = false,
      cursor: ThreadCursor | null = null,
    ) => {
      if (!HEX_32.test(targetBoardId)) return;
      const generation = ++threadRequest.current;
      setLoadingThreads(true);
      setError(null);
      try {
        const result = await invoke({
          workspace_id: workspaceId,
          content_id: SERVER_FORUM_CONTENT_ID,
          action: FORUM_THREADS_LIST_ACTION,
          effect: "read_only",
          arguments: {
            board_id: targetBoardId,
            limit: 30,
            ...(cursor === null
              ? {}
              : {
                  before_updated_at_unix_ms: cursor.updated_at_unix_ms,
                  before_thread_id: cursor.thread_id,
                }),
          },
        });
        const page = parseThreads(
          assertResultBinding(result, FORUM_THREADS_LIST_ACTION),
          targetBoardId,
          cursor,
        );
        if (generation !== threadRequest.current) return;
        setThreads((current) =>
          append ? [...current, ...page.threads] : page.threads,
        );
        setThreadCursor(page.hasMore ? page.nextCursor : null);
        if (!append) {
          setSelectedThreadId((current) =>
            page.threads.some((thread) => thread.thread_id === current)
              ? current
              : targetBoardId === initialBoardId &&
                  initialThreadId !== null &&
                  page.threads.some(
                    (thread) => thread.thread_id === initialThreadId,
                  )
                ? initialThreadId
                : (page.threads[0]?.thread_id ?? null),
          );
        }
      } catch (failure) {
        if (generation === threadRequest.current)
          setError(messageForError(failure));
      } finally {
        if (generation === threadRequest.current) setLoadingThreads(false);
      }
    },
    [initialBoardId, initialThreadId, invoke, workspaceId],
  );

  const loadThread = useCallback(
    async (
      threadId: string,
      append = false,
      cursor: PostCursor | null = null,
    ) => {
      if (!HEX_32.test(threadId)) return;
      const generation = ++detailRequest.current;
      setLoadingDetail(true);
      setError(null);
      try {
        const result = await invoke({
          workspace_id: workspaceId,
          content_id: SERVER_FORUM_CONTENT_ID,
          action: FORUM_THREAD_GET_ACTION,
          effect: "read_only",
          arguments: {
            thread_id: threadId,
            post_limit: 5,
            ...(cursor === null
              ? {}
              : {
                  after_created_at_unix_ms: cursor.created_at_unix_ms,
                  after_post_id: cursor.post_id,
                }),
          },
        });
        const next = parseThreadDetail(
          assertResultBinding(result, FORUM_THREAD_GET_ACTION),
          threadId,
          cursor,
        );
        if (generation !== detailRequest.current) return;
        setDetail((current) =>
          append && current?.thread.thread_id === next.thread.thread_id
            ? {
                ...next,
                posts: mergeForumPosts(current.posts, next.posts),
              }
            : next,
        );
      } catch (failure) {
        if (generation === detailRequest.current)
          setError(messageForError(failure));
      } finally {
        if (generation === detailRequest.current) setLoadingDetail(false);
      }
    },
    [invoke, workspaceId],
  );

  useEffect(() => {
    mutationLease.current.clear();
    replyMutationLease.current.clear();
    setDetail(null);
    setThreads([]);
    void Promise.all([loadBoards(), loadTags()]);
    return () => {
      boardRequest.current += 1;
      tagRequest.current += 1;
      threadRequest.current += 1;
      detailRequest.current += 1;
    };
  }, [loadBoards, loadTags]);

  useEffect(() => {
    setDetail(null);
    setSelectedThreadId(null);
    setThreads([]);
    setThreadCursor(null);
    if (boardId.length > 0) void loadThreads(boardId);
  }, [boardId, loadThreads]);

  useEffect(() => {
    if (selectedThreadId === null) {
      setDetail(null);
      return;
    }
    replyMutationLease.current.clear();
    setReplyBody("");
    setReplyReference(null);
    void loadThread(selectedThreadId);
  }, [loadThread, selectedThreadId]);

  function invalidateMutationLease(): void {
    mutationLease.current.clear();
    setError(null);
    setSuccess(null);
  }

  async function submitThread(): Promise<void> {
    if (submitInFlight.current) return;
    submitInFlight.current = true;
    const normalizedTitle = title.trim();
    const normalizedBody = body.trim();
    if (
      boardId.length === 0 ||
      normalizedTitle.length === 0 ||
      normalizedBody.length === 0
    ) {
      setError("请选择版块并填写标题和正文。");
      mutationLease.current.clear();
      submitInFlight.current = false;
      return;
    }
    setSubmitting(true);
    setError(null);
    try {
      const signature = JSON.stringify({
        workspaceId,
        boardId,
        title: normalizedTitle,
        body: normalizedBody,
        tagIds: selectedTagIds,
      });
      const idempotencyKey = mutationLease.current.keyFor(signature);
      const result = await invoke({
        workspace_id: workspaceId,
        content_id: SERVER_FORUM_CONTENT_ID,
        action: FORUM_THREAD_CREATE_ACTION,
        effect: "mutation",
        idempotency_key: idempotencyKey,
        arguments: {
          board_id: boardId,
          title: normalizedTitle,
          body_text: normalizedBody,
          tag_ids: selectedTagIds,
        },
      });
      const created = parseCreated(
        assertResultBinding(result, FORUM_THREAD_CREATE_ACTION),
      );
      mutationLease.current.clear();
      setTitle("");
      setBody("");
      setSelectedTagIds([]);
      setComposerOpen(false);
      setSuccess("主题已发布。");
      setSelectedThreadId(created.thread.thread_id);
      setDetail({
        thread: created.thread,
        posts: [created.first_post],
        has_more_posts: false,
        next_cursor: null,
      });
      void loadThreads(boardId);
    } catch (failure) {
      if (isDefinitiveRejection(failure)) mutationLease.current.clear();
      setError(messageForError(failure, true));
    } finally {
      submitInFlight.current = false;
      setSubmitting(false);
    }
  }

  async function submitReply(): Promise<void> {
    if (replyInFlight.current || detail === null) return;
    replyInFlight.current = true;
    const normalizedBody = replyBody.trim();
    if (normalizedBody.length === 0) {
      setError("请填写回复内容。");
      replyMutationLease.current.clear();
      replyInFlight.current = false;
      return;
    }
    const threadId = detail.thread.thread_id;
    setSubmittingReply(true);
    setError(null);
    setSuccess(null);
    try {
      const signature = JSON.stringify({
        workspaceId,
        threadId,
        normalizedBody,
        parentPostId: replyReference?.parentPostId ?? null,
        quotePostId: replyReference?.quotePostId ?? null,
      });
      const idempotencyKey = replyMutationLease.current.keyFor(signature);
      const result = await invoke({
        workspace_id: workspaceId,
        content_id: SERVER_FORUM_CONTENT_ID,
        action: FORUM_REPLY_CREATE_ACTION,
        effect: "mutation",
        idempotency_key: idempotencyKey,
        arguments: {
          thread_id: threadId,
          parent_post_id: replyReference?.parentPostId ?? null,
          quote_post_id: replyReference?.quotePostId ?? null,
          body_text: normalizedBody,
        },
      });
      const post = parseReply(
        assertResultBinding(result, FORUM_REPLY_CREATE_ACTION),
        threadId,
      );
      replyMutationLease.current.clear();
      setReplyBody("");
      setReplyReference(null);
      setSuccess("回复已发布。");
      setDetail((current) => {
        if (current === null || current.thread.thread_id !== threadId) {
          return current;
        }
        return {
          ...current,
          thread: {
            ...current.thread,
            reply_count: current.thread.reply_count + 1,
            updated_at_unix_ms: Math.max(
              current.thread.updated_at_unix_ms,
              post.created_at_unix_ms,
            ),
          },
          posts: mergeForumPosts(current.posts, [post]),
        };
      });
      void loadThreads(boardId);
    } catch (failure) {
      if (isDefinitiveRejection(failure)) replyMutationLease.current.clear();
      setError(messageForError(failure, true));
    } finally {
      replyInFlight.current = false;
      setSubmittingReply(false);
    }
  }

  function refreshForum(): void {
    void loadBoards();
    void loadTags();
    if (boardId.length > 0) {
      void loadThreads(boardId);
    }
    if (selectedThreadId !== null) {
      void loadThread(selectedThreadId);
    }
  }

  return (
    <section
      className="remote-forum"
      aria-labelledby={titleId}
      data-presentation={presentation}
      data-has-back={onBack !== null && onBack !== undefined}
      style={appearanceStyle}
    >
      <header className="remote-forum__header">
        {onBack === null || onBack === undefined ? (
          <MessageSquareText size={20} aria-hidden="true" />
        ) : (
          <button
            type="button"
            onClick={onBack}
            aria-label="返回模块列表"
            title="返回模块列表"
            {...effectAttributes("press_feedback")}
          >
            <ArrowLeft size={18} aria-hidden="true" />
          </button>
        )}
        <div>
          <h1 id={titleId}>服务器论坛</h1>
          <p>{boards.length} 个可用版块</p>
        </div>
        <div className="remote-forum__header-actions">
          <ConnectionDebugExport />
          <button
            type="button"
            onClick={() => setComposerOpen((open) => !open)}
            aria-expanded={composerOpen}
            aria-label={composerOpen ? "收起主题编辑器" : "发布主题"}
            title={composerOpen ? "收起主题编辑器" : "发布主题"}
            {...effectAttributes("press_feedback")}
          >
            {composerOpen ? (
              <X size={18} aria-hidden="true" />
            ) : (
              <MessageSquarePlus size={18} aria-hidden="true" />
            )}
          </button>
          <button
            type="button"
            onClick={() => setSettingsOpen((open) => !open)}
            aria-expanded={settingsOpen}
            aria-label="论坛设置"
            title="论坛设置"
            {...effectAttributes("press_feedback")}
          >
            {settingsOpen ? (
              <X size={18} aria-hidden="true" />
            ) : (
              <Settings2 size={18} aria-hidden="true" />
            )}
          </button>
          <button
            type="button"
            onClick={refreshForum}
            disabled={loading || loadingDetail || submitting || submittingReply}
            aria-label="刷新论坛"
            title="刷新论坛"
            {...effectAttributes("press_feedback")}
          >
            <RefreshCw
              className={loading || loadingDetail ? "spin" : undefined}
              size={18}
              aria-hidden="true"
            />
          </button>
        </div>
      </header>

      {settingsOpen ? (
        <section className="remote-forum__settings" aria-label="论坛设置">
          <ForumAppearanceEditor
            personId={personId}
            workspaceId={workspaceId}
          />
          {presentation === "full_page" && ownerControlsEnabled ? (
            <ForumOwnerSettings
              workspaceId={workspaceId}
              runtime={ownerRuntime}
              initialSnapshot={initialOwnerSnapshot}
              onBoardsChanged={refreshForum}
              onTagsChanged={refreshForum}
            />
          ) : null}
        </section>
      ) : null}

      <fieldset className="remote-forum__filters">
        <legend className="visually-hidden">主题筛选</legend>
        <label className="remote-forum__board-select">
          <span>版块</span>
          <select
            value={boardId}
            disabled={loading || boards.length === 0}
            onChange={(event) => {
              setBoardId(event.currentTarget.value);
              invalidateMutationLease();
            }}
          >
            {boards.map((board) => (
              <option key={board.board_id} value={board.board_id}>
                {board.display_name}
              </option>
            ))}
          </select>
        </label>

        <label className="remote-forum__sort">
          <span>排序</span>
          <select
            value={sortMode}
            onChange={(event) =>
              setSortMode(event.currentTarget.value as typeof sortMode)
            }
          >
            <option value="recent">最近回复</option>
            <option value="replies">回复最多</option>
            <option value="oldest">最早发布</option>
          </select>
        </label>

        <label className="remote-forum__search">
          <Search size={16} aria-hidden="true" />
          <span className="visually-hidden">搜索主题</span>
          <input
            type="search"
            value={search}
            placeholder="搜索主题"
            onChange={(event) => setSearch(event.currentTarget.value)}
          />
          {search.length === 0 ? null : (
            <button
              {...effectAttributes("press_feedback")}
              type="button"
              aria-label="清除搜索"
              title="清除搜索"
              onClick={() => setSearch("")}
            >
              <X size={14} aria-hidden="true" />
            </button>
          )}
        </label>
        <p className="remote-forum__loaded-scope">
          搜索与排序仅作用于当前已加载的 {threads.length}{" "}
          个主题；加载更多后会自动纳入。
        </p>
      </fieldset>

      {composerOpen ? (
        <form
          className="remote-forum__composer"
          onSubmit={(event) => {
            event.preventDefault();
            void submitThread();
          }}
        >
          <h2>发布新主题</h2>
          <label>
            <span>标题</span>
            <input
              value={title}
              maxLength={120}
              disabled={submitting}
              onChange={(event) => {
                setTitle(event.currentTarget.value);
                invalidateMutationLease();
              }}
            />
          </label>
          {loadingTags || tags.length === 0 ? null : (
            <fieldset className="remote-forum__tag-picker">
              <legend>主题标签（最多 12 个）</legend>
              {tags.map((tag) => {
                const checked = selectedTagIds.includes(tag.tag_id);
                return (
                  <label key={tag.tag_id}>
                    <input
                      type="checkbox"
                      checked={checked}
                      disabled={
                        submitting || (!checked && selectedTagIds.length >= 12)
                      }
                      onChange={(event) => {
                        const next = event.currentTarget.checked
                          ? [...selectedTagIds, tag.tag_id].sort()
                          : selectedTagIds.filter(
                              (tagId) => tagId !== tag.tag_id,
                            );
                        setSelectedTagIds(next);
                        invalidateMutationLease();
                      }}
                    />
                    <span>#{tag.label}</span>
                  </label>
                );
              })}
            </fieldset>
          )}
          <label>
            <span>正文</span>
            <textarea
              value={body}
              rows={7}
              maxLength={20_000}
              disabled={submitting}
              onChange={(event) => {
                setBody(event.currentTarget.value);
                invalidateMutationLease();
              }}
            />
          </label>
          <button
            className="remote-forum__submit"
            type="submit"
            disabled={submitting || boards.length === 0}
            {...effectAttributes("press_feedback")}
          >
            {submitting ? (
              <LoaderCircle className="spin" size={17} aria-hidden="true" />
            ) : (
              <MessageSquarePlus size={17} aria-hidden="true" />
            )}
            {submitting ? "正在提交" : "发布主题"}
          </button>
        </form>
      ) : null}

      <div className="remote-forum__browser">
        <section className="remote-forum__threads" aria-label="主题列表">
          {loadingThreads && threads.length === 0 ? (
            <div className="remote-forum__state" role="status">
              <LoaderCircle className="spin" size={20} aria-hidden="true" />
              <span>正在读取主题</span>
            </div>
          ) : threads.length === 0 ? (
            <p className="remote-forum__empty">这个版块还没有主题。</p>
          ) : visibleThreads.length === 0 ? (
            <p className="remote-forum__empty">没有匹配的主题。</p>
          ) : (
            visibleThreads.map((thread) => (
              <button
                type="button"
                key={thread.thread_id}
                data-active={thread.thread_id === selectedThreadId}
                aria-pressed={thread.thread_id === selectedThreadId}
                onClick={() => setSelectedThreadId(thread.thread_id)}
                {...effectAttributes("press_feedback")}
              >
                <strong title={thread.title}>{thread.title}</strong>
                {thread.tag_ids.length === 0 ? null : (
                  <span className="remote-forum__thread-tags">
                    {thread.tag_ids.map((tagId, index) => (
                      <small key={tagId}>#{thread.tag_labels[index]}</small>
                    ))}
                  </span>
                )}
                <span className="remote-forum__thread-meta">
                  <span title={thread.author_display_name}>
                    {thread.author_display_name}
                  </span>
                  <span title={thread.author_role_label}>
                    {thread.author_role_label}
                  </span>
                  <span>{thread.reply_count} 条回复</span>
                  <time
                    dateTime={new Date(thread.updated_at_unix_ms).toISOString()}
                  >
                    {forumTime.format(thread.updated_at_unix_ms)}
                  </time>
                </span>
              </button>
            ))
          )}
          {threadCursor === null ? null : (
            <button
              className="remote-forum__more"
              type="button"
              disabled={loadingThreads}
              onClick={() => void loadThreads(boardId, true, threadCursor)}
              {...effectAttributes("press_feedback")}
            >
              加载更多主题
            </button>
          )}
        </section>

        <article className="remote-forum__detail" aria-live="polite">
          {loadingDetail && detail === null ? (
            <div className="remote-forum__state" role="status">
              <LoaderCircle className="spin" size={20} aria-hidden="true" />
              <span>正在读取主题</span>
            </div>
          ) : detail === null ? (
            <p className="remote-forum__empty">选择一个主题查看内容。</p>
          ) : (
            <>
              <h2>{detail.thread.title}</h2>
              {detail.posts.map((post, index) => {
                const quotedFloor = detail.posts.findIndex(
                  (candidate) => candidate.post_id === post.quote_post_id,
                );
                const parentFloor = detail.posts.findIndex(
                  (candidate) => candidate.post_id === post.parent_post_id,
                );
                return (
                  <section className="remote-forum__post" key={post.post_id}>
                    <aside className="remote-forum__post-author">
                      <span aria-hidden="true">
                        {Array.from(post.author_display_name).at(0)}
                      </span>
                      <strong title={post.author_display_name}>
                        {post.author_display_name}
                      </strong>
                      <small
                        className="remote-forum__post-role"
                        title={post.author_role_label}
                      >
                        {post.author_role_label}
                      </small>
                    </aside>
                    <div className="remote-forum__post-content">
                      <header className="remote-forum__post-meta">
                        <span>#{index + 1}</span>
                        <time
                          dateTime={new Date(
                            post.created_at_unix_ms,
                          ).toISOString()}
                        >
                          {forumTime.format(post.created_at_unix_ms)}
                        </time>
                      </header>
                      {post.quote_post_id === null ||
                      post.quote_post_id === undefined ? null : (
                        <small className="remote-forum__quote-label">
                          {quotedFloor >= 0
                            ? `引用 #${quotedFloor + 1}`
                            : "引用了前文"}
                        </small>
                      )}
                      {post.parent_post_id === null ||
                      post.parent_post_id === undefined ||
                      post.parent_post_id === post.quote_post_id ? null : (
                        <small className="remote-forum__quote-label">
                          {parentFloor >= 0
                            ? `回复 #${parentFloor + 1}`
                            : "回复了前文"}
                        </small>
                      )}
                      <p>{post.body_text}</p>
                      <div className="remote-forum__post-actions">
                        <button
                          {...effectAttributes("press_feedback")}
                          type="button"
                          aria-label={`回复第 ${index + 1} 楼`}
                          title="回复本楼"
                          disabled={submittingReply}
                          onClick={() =>
                            setReplyReference({
                              parentPostId: post.post_id,
                              quotePostId: null,
                              label: `回复 #${index + 1} · ${post.author_display_name}`,
                            })
                          }
                        >
                          <Reply size={15} aria-hidden="true" />
                        </button>
                        <button
                          {...effectAttributes("press_feedback")}
                          type="button"
                          aria-label={`引用第 ${index + 1} 楼`}
                          title="引用本楼"
                          disabled={submittingReply}
                          onClick={() =>
                            setReplyReference({
                              parentPostId: null,
                              quotePostId: post.post_id,
                              label: `引用 #${index + 1} · ${post.author_display_name}`,
                            })
                          }
                        >
                          <Quote size={15} aria-hidden="true" />
                        </button>
                      </div>
                    </div>
                  </section>
                );
              })}
              {!detail.has_more_posts || detail.next_cursor === null ? null : (
                <button
                  className="remote-forum__more"
                  type="button"
                  disabled={loadingDetail}
                  onClick={() =>
                    void loadThread(
                      detail.thread.thread_id,
                      true,
                      detail.next_cursor,
                    )
                  }
                  {...effectAttributes("press_feedback")}
                >
                  加载更多回复
                </button>
              )}
              <form
                className="remote-forum__reply"
                onSubmit={(event) => {
                  event.preventDefault();
                  void submitReply();
                }}
              >
                {replyReference === null ? null : (
                  <div className="remote-forum__reply-reference">
                    <span>{replyReference.label}</span>
                    <button
                      {...effectAttributes("press_feedback")}
                      type="button"
                      aria-label="取消楼层引用"
                      title="取消引用"
                      disabled={submittingReply}
                      onClick={() => {
                        replyMutationLease.current.clear();
                        setReplyReference(null);
                      }}
                    >
                      <X size={14} aria-hidden="true" />
                    </button>
                  </div>
                )}
                <label>
                  <span>回复主题</span>
                  <textarea
                    value={replyBody}
                    rows={4}
                    maxLength={20_000}
                    disabled={submittingReply}
                    onChange={(event) => {
                      setReplyBody(event.currentTarget.value);
                      replyMutationLease.current.clear();
                      setError(null);
                      setSuccess(null);
                    }}
                  />
                </label>
                <button
                  type="submit"
                  disabled={submittingReply || replyBody.trim().length === 0}
                  {...effectAttributes("press_feedback")}
                >
                  {submittingReply ? (
                    <LoaderCircle
                      className="spin"
                      size={15}
                      aria-hidden="true"
                    />
                  ) : (
                    <Send size={15} aria-hidden="true" />
                  )}
                  {submittingReply ? "正在提交" : "发布回复"}
                </button>
              </form>
            </>
          )}
        </article>
      </div>

      {error === null ? null : (
        <p className="remote-forum__error" role="alert">
          {error}
        </p>
      )}
      {success === null ? null : (
        <p className="remote-forum__success" role="status">
          {success}
        </p>
      )}
    </section>
  );
}
