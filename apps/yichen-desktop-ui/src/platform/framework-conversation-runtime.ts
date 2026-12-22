import { DesktopRuntimeError } from "./ipc-client.js";
import { invokeConversationRead } from "./conversation-read-authority.js";
import {
  isConversationContent,
  conversationContentLegacyBody,
  type ConversationContentV1,
} from "./conversation-content.js";
import type {
  RemoteMutationKeyLease,
  WorkspaceCapabilityRuntimePort,
} from "./remote-capability-runtime.js";

export function frameworkConversationError(
  cause: unknown,
  fallback: string,
): string {
  if (cause instanceof DesktopRuntimeError) {
    const messages: Readonly<Record<string, string>> = {
      "beichen.operation_busy": "北辰中枢（AI）正在处理其他请求，请稍后重试",
      "beichen.ordinary_request_slots_exhausted": "北辰中枢（AI）仍有多条请求未确认，暂不能接收新请求。请先刷新查看已有结果，不要重复提交",
      "beichen.not_running": "远端的北辰中枢（AI）尚未运行或尚未就绪",
      "beichen.not_ready": "远端的北辰中枢（AI）正在初始化，请稍后重试",
      "beichen.request_timed_out": "未及时收到北辰中枢（AI）的处理结果。请先刷新查看结果，避免重复提交",
      "beichen.protocol_timed_out": "等待北辰中枢（AI）响应连接超时。请先刷新查看状态，避免重复提交",
      "beichen.protocol_disconnected": "远端的北辰中枢（AI）进程连接已断开",
      "beichen.request_owner_mismatch": "身份已切换，请重新连接",
      "beichen.request_cancelled": "本次北辰中枢（AI）请求已取消",
      "beichen.state_unavailable": "远端的北辰中枢（AI）状态暂时不可用",
      "beichen.conversation_history_busy": "北辰中枢（AI）正在处理请求，状态将稍后更新",
      "personal.link_local_binding_not_ready":
        "设备已连接，渠道身份绑定尚未就绪",
      "personal.link_local_binding_unavailable": "无法读取设备渠道身份绑定",
      "personal.link_local_binding_conflict":
        "设备渠道身份已绑定其他人物，请检查身份绑定",
      "personal.link_local_binding_integrity_violation":
        "设备渠道身份绑定不一致，请检查身份绑定",
      "personal.link_local_identity_mismatch":
        "当前设备身份与已确认的互联身份不一致",
      "remote.session_expired": "连接已过期，请重新连接",
      "remote.connection_timed_out": "连接远端设备超时，请检查连接",
      "remote.connection_refused": "远端设备未接受连接",
      "remote.capability_operation_unsupported": "远端版本尚不支持该交互操作",
      "framework.run_handle_stale": "请求状态已更新，请刷新后重试",
      "framework.interaction_stale": "这项交互已结束或已更新，请刷新后重试",
    };
    return `${messages[cause.code] ?? fallback}（${cause.code}）`;
  }
  return cause instanceof Error && cause.message.trim()
    ? cause.message
    : fallback;
}

export function frameworkConversationReadDeferred(cause: unknown): boolean {
  const code =
    typeof cause === "string"
      ? cause
      : typeof cause === "object" && cause !== null && "code" in cause
        ? cause.code
        : null;
  return code === "beichen.conversation_history_busy";
}

export type FrameworkProfile = Readonly<{
  enabled: boolean;
  display_name?: string;
  avatar_data_url?: string | null;
  member_id?: string | null;
  revision?: unknown;
  not_modified?: boolean;
}>;

export type FrameworkOutputDeliveryStatus =
  | "delivered"
  | "failed"
  | "publication_uncertain";

export type FrameworkOutputMetadata = Readonly<{
  response_id?: string;
  response_ordinal?: number;
  response_segment_count?: number;
  response_delivery_status?: FrameworkOutputDeliveryStatus;
  response_error_code?: string | null;
}>;

export type FrameworkMessage = FrameworkOutputMetadata &
  Readonly<{
    message_id: string;
    session_id?: string;
    request_id?: string;
    role: "user" | "assistant";
    text: string;
    content?: ConversationContentV1;
    created_at_unix_ms: number;
  }>;

export type FrameworkRunStatus =
  | "queued"
  | "running"
  | "waiting_for_input"
  | "waiting_for_confirmation"
  | "completed"
  | "failed"
  | "cancelled"
  | "timed_out";

export type FrameworkInteraction = Readonly<{
  interaction_id: string;
  kind: "input" | "confirmation";
  prompt: string;
  subject: string | null;
  expected_format: Readonly<Record<string, unknown>> | null;
  expires_at: string | null;
}>;

export type FrameworkRun = Readonly<{
  run_id: string;
  request_id: string;
  status: FrameworkRunStatus;
  phase: string | null;
  revision: number;
  terminal: boolean;
  run_handle: string;
  interaction: FrameworkInteraction | null;
  progress: Readonly<{
    kind: "status";
    text: string;
    status: "progress" | "notice" | "success" | "warning" | "error";
    phase: "status" | "thinking" | "tool_call" | "tool_result";
    tool_name?: string | null;
    tool_call_id?: string | null;
  }> | null;
  error_code: string | null;
  delivery_status: "pending" | "delivered" | "failed" | "publication_uncertain";
}>;

export type FrameworkRunPage = Readonly<{
  framework_runs?: ReadonlyArray<FrameworkRun>;
  runs_next_cursor?: number | null;
  run_request_ids?: ReadonlyArray<string>;
  framework_state_error?: string;
}>;

export type FrameworkMessagePage = FrameworkRunPage &
  Readonly<{
    messages: FrameworkMessage[];
    next_cursor: number | null;
  }>;

export type FrameworkInteractionAnswer =
  | Readonly<{ kind: "input"; text: string }>
  | Readonly<{ kind: "confirmation"; decision: "approve" | "reject" }>;

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function isNonemptyString(value: unknown): value is string {
  return typeof value === "string" && value.length > 0;
}

function isNullableString(value: unknown): value is string | null {
  return value === null || typeof value === "string";
}

export function hasValidFrameworkOutputMetadata(
  value: Record<string, unknown>,
): boolean {
  if (
    value.response_id === undefined &&
    value.response_ordinal === undefined &&
    value.response_segment_count === undefined &&
    value.response_delivery_status === undefined &&
    value.response_error_code === undefined
  )
    return true;
  return (
    isNonemptyString(value.response_id) &&
    Number.isSafeInteger(value.response_ordinal) &&
    Number(value.response_ordinal) >= 0 &&
    Number.isSafeInteger(value.response_segment_count) &&
    Number(value.response_segment_count) > Number(value.response_ordinal) &&
    (value.response_delivery_status === undefined ||
      value.response_delivery_status === "delivered" ||
      value.response_delivery_status === "failed" ||
      value.response_delivery_status === "publication_uncertain") &&
    (value.response_error_code === undefined ||
      isNullableString(value.response_error_code))
  );
}

export function readFrameworkRuns(
  value: unknown,
): ReadonlyArray<FrameworkRun> | undefined {
  if (value === undefined) return undefined;
  const statuses = new Set<FrameworkRunStatus>([
    "queued",
    "running",
    "waiting_for_input",
    "waiting_for_confirmation",
    "completed",
    "failed",
    "cancelled",
    "timed_out",
  ]);
  if (
    !Array.isArray(value) ||
    !value.every((run) => {
      if (!isRecord(run)) return false;
      const interaction = run.interaction;
      const progress = run.progress;
      return (
        isNonemptyString(run.run_id) &&
        isNonemptyString(run.request_id) &&
        statuses.has(run.status as FrameworkRunStatus) &&
        isNullableString(run.phase) &&
        Number.isSafeInteger(run.revision) &&
        Number(run.revision) >= 0 &&
        typeof run.terminal === "boolean" &&
        isNonemptyString(run.run_handle) &&
        (interaction === null ||
          (isRecord(interaction) &&
            isNonemptyString(interaction.interaction_id) &&
            (interaction.kind === "input" ||
              interaction.kind === "confirmation") &&
            isNonemptyString(interaction.prompt) &&
            isNullableString(interaction.subject) &&
            (interaction.expected_format === null ||
              isRecord(interaction.expected_format)) &&
            isNullableString(interaction.expires_at))) &&
        (progress === null ||
          (isRecord(progress) &&
            progress.kind === "status" &&
            typeof progress.text === "string" &&
            ["progress", "notice", "success", "warning", "error"].includes(
              String(progress.status),
            ) &&
            ["status", "thinking", "tool_call", "tool_result"].includes(
              String(progress.phase),
            ) &&
            (progress.tool_name === undefined ||
              isNullableString(progress.tool_name)) &&
            (progress.tool_call_id === undefined ||
              isNullableString(progress.tool_call_id)))) &&
        isNullableString(run.error_code) &&
        ["pending", "delivered", "failed", "publication_uncertain"].includes(
          String(run.delivery_status),
        )
      );
    }) ||
    new Set(value.map((run) => run.run_id)).size !== value.length
  ) {
    throw new Error("远端的北辰中枢（AI）返回的请求状态无效。");
  }
  return value as ReadonlyArray<FrameworkRun>;
}

export function readFrameworkRunPageFields(
  data: Record<string, unknown>,
): FrameworkRunPage {
  const runs = readFrameworkRuns(data.framework_runs);
  const cursor = data.runs_next_cursor;
  const error = data.framework_state_error;
  const requestIds = data.run_request_ids;
  if (
    !(
      cursor === undefined ||
      cursor === null ||
      (Number.isSafeInteger(cursor) && Number(cursor) > 0)
    ) ||
    (cursor !== undefined && cursor !== null && runs === undefined) ||
    (error !== undefined && !isNonemptyString(error)) ||
    (requestIds !== undefined &&
      (!Array.isArray(requestIds) ||
        !requestIds.every(isNonemptyString) ||
        new Set(requestIds).size !== requestIds.length))
  )
    throw new Error("远端的北辰中枢（AI）返回的请求状态分页无效。");
  return {
    ...(runs === undefined ? {} : { framework_runs: runs }),
    ...(cursor === undefined
      ? {}
      : { runs_next_cursor: cursor as number | null }),
    ...(error === undefined ? {} : { framework_state_error: error as string }),
    ...(requestIds === undefined
      ? {}
      : { run_request_ids: requestIds as ReadonlyArray<string> }),
  };
}

export async function readFrameworkRunWindow<Page extends FrameworkRunPage>(
  first: Page,
  load: (
    cursor: number,
    requestIds: ReadonlyArray<string> | undefined,
  ) => Promise<Page>,
  isCurrent: () => boolean,
): Promise<Readonly<{
  runs: ReadonlyArray<FrameworkRun> | undefined;
  stateError: string | null;
}> | null> {
  if (!isCurrent()) return null;
  if (first.framework_state_error !== undefined)
    return { runs: undefined, stateError: first.framework_state_error };
  if (first.framework_runs === undefined)
    return { runs: undefined, stateError: null };
  const runs = new Map(first.framework_runs.map((run) => [run.run_id, run]));
  let cursor = first.runs_next_cursor ?? null;
  const cursors = new Set<number>();
  while (cursor !== null && isCurrent()) {
    if (cursors.has(cursor)) throw new Error("远端的北辰中枢（AI）的请求状态分页未推进。");
    cursors.add(cursor);
    const page = await load(cursor, first.run_request_ids);
    if (!isCurrent()) return null;
    if (page.framework_state_error !== undefined)
      return { runs: undefined, stateError: page.framework_state_error };
    if (page.framework_runs === undefined)
      throw new Error("远端的北辰中枢（AI）的请求状态续页无效。");
    for (const run of page.framework_runs) runs.set(run.run_id, run);
    cursor = page.runs_next_cursor ?? null;
  }
  return isCurrent() ? { runs: [...runs.values()], stateError: null } : null;
}

export function frameworkMessageKey(message: FrameworkMessage): string {
  return JSON.stringify([message.session_id ?? "", message.message_id]);
}

export function mergeFrameworkMessages(
  current: ReadonlyArray<FrameworkMessage>,
  incoming: ReadonlyArray<FrameworkMessage>,
): FrameworkMessage[] {
  return [
    ...new Map(
      [...current, ...incoming].map((message) => [
        frameworkMessageKey(message),
        message,
      ]),
    ).values(),
  ].sort((left, right) => left.created_at_unix_ms - right.created_at_unix_ms);
}

export async function readFrameworkProfile(
  runtime: WorkspaceCapabilityRuntimePort,
  workspaceId: string,
  server: boolean,
  previous: FrameworkProfile | null,
): Promise<FrameworkProfile> {
  const result = await invokeConversationRead(runtime, {
    workspace_id: workspaceId,
    content_id: server ? "server.conversation" : "framework.beichen",
    action: server ? "conversation.framework_profile" : "framework.profile",
    effect: "read_only",
    arguments: { known_revision: previous?.revision ?? null },
  });
  const profile = result.data as FrameworkProfile;
  const sameMember = !server || (typeof profile.member_id === "string" && profile.member_id === previous?.member_id);
  return profile.not_modified && previous !== null && sameMember
    ? {
        ...previous,
        enabled: profile.enabled,
        member_id: profile.member_id ?? previous.member_id ?? null,
      }
    : profile;
}

async function readFrameworkMessagePage(
  runtime: WorkspaceCapabilityRuntimePort,
  workspaceId: string,
  cursor: number | null = null,
  runCursor: number | null = null,
  runRequestIds?: ReadonlyArray<string>,
  action: "framework.messages" | "framework.content_messages_v1" = "framework.messages",
): Promise<FrameworkMessagePage> {
  const result = await invokeConversationRead(runtime, {
    workspace_id: workspaceId,
    content_id: "framework.beichen",
    action,
    effect: "read_only",
    arguments: {
      cursor,
      ...(runCursor === null ? {} : { run_cursor: runCursor }),
      ...(runRequestIds === undefined
        ? {}
        : { run_request_ids: runRequestIds }),
    },
  });
  const data = result.data;
  if (
    result.content_id !== "framework.beichen" ||
    result.action !== action ||
    !isRecord(data) ||
    !Array.isArray(data.messages) ||
    !data.messages.every(
      (message) =>
        isRecord(message) &&
        isNonemptyString(message.message_id) &&
        (message.session_id === undefined ||
          isNonemptyString(message.session_id)) &&
        (message.request_id === undefined ||
          isNonemptyString(message.request_id)) &&
        (message.role === "user" || message.role === "assistant") &&
        typeof message.text === "string" &&
        (message.content === undefined ||
          (isConversationContent(message.content) &&
            conversationContentLegacyBody(message.content) === message.text)) &&
        Number.isSafeInteger(message.created_at_unix_ms) &&
        Number(message.created_at_unix_ms) > 0 &&
        hasValidFrameworkOutputMetadata(message),
    ) ||
    !(
      data.next_cursor === null ||
      (Number.isSafeInteger(data.next_cursor) && Number(data.next_cursor) > 0)
    )
  )
    throw new Error("远端的北辰中枢（AI）返回的消息记录无效。");
  const messages = data.messages as FrameworkMessage[];
  if (new Set(messages.map(frameworkMessageKey)).size !== messages.length)
    throw new Error("远端的北辰中枢（AI）返回了重复的消息记录。");
  return {
    messages,
    next_cursor: data.next_cursor as number | null,
    ...readFrameworkRunPageFields(data),
  };
}

export function readFrameworkMessages(
  runtime: WorkspaceCapabilityRuntimePort,
  workspaceId: string,
  cursor: number | null = null,
  runCursor: number | null = null,
  runRequestIds?: ReadonlyArray<string>,
): Promise<FrameworkMessagePage> {
  return readFrameworkMessagePage(runtime,workspaceId,cursor,runCursor,runRequestIds);
}

const unsupportedFrameworkContent = new WeakMap<object,Set<string>>();

export async function readFrameworkContentMessages(
  runtime: WorkspaceCapabilityRuntimePort,
  workspaceId: string,
  cursor: number | null = null,
  runCursor: number | null = null,
  runRequestIds?: ReadonlyArray<string>,
): Promise<FrameworkMessagePage> {
  if (!unsupportedFrameworkContent.get(runtime)?.has(workspaceId)) {
    try {
      return await readFrameworkMessagePage(runtime,workspaceId,cursor,runCursor,runRequestIds,"framework.content_messages_v1");
    } catch (cause) {
      if (!(cause instanceof DesktopRuntimeError) ||
        !["remote.capability_operation_unsupported","remote.unsupported_operation"].includes(cause.code)) throw cause;
      let unsupported=unsupportedFrameworkContent.get(runtime);
      if (unsupported === undefined) {unsupported=new Set();unsupportedFrameworkContent.set(runtime,unsupported);}
      unsupported.add(workspaceId);
    }
  }
  return readFrameworkMessagePage(runtime,workspaceId,cursor,runCursor,runRequestIds);
}

async function mutateFrameworkRun(
  runtime: WorkspaceCapabilityRuntimePort,
  workspaceId: string,
  run: FrameworkRun,
  operation: "respond" | "cancel",
  answer: FrameworkInteractionAnswer | null,
  lease: RemoteMutationKeyLease,
  threadId?: string,
): Promise<void> {
  const contentId =
    threadId === undefined ? "framework.beichen" : "server.conversation";
  const action =
    threadId === undefined
      ? `framework.${operation}`
      : `conversation.framework_${operation}`;
  const args = {
    run_id: run.run_id,
    run_handle: run.run_handle,
    ...(threadId === undefined ? {} : { thread_id: threadId }),
    ...(answer === null
      ? {}
      : {
          interaction_id: run.interaction?.interaction_id,
          ...answer,
        }),
  };
  const mutationId = lease.keyFor(
    JSON.stringify({ workspaceId, contentId, action, ...args }),
  );
  const result = await runtime.invoke({
    workspace_id: workspaceId,
    content_id: contentId,
    action,
    effect: "mutation",
    idempotency_key: mutationId,
    arguments: { mutation_id: mutationId, ...args },
  });
  if (
    result.content_id !== contentId ||
    result.action !== action ||
    !isRecord(result.data) ||
    result.data.accepted !== true ||
    result.data.run_id !== run.run_id
  )
    throw new Error("远端的北辰中枢（AI）返回的交互结果无效。");
  lease.clear();
}

export async function respondFrameworkInteraction(
  runtime: WorkspaceCapabilityRuntimePort,
  workspaceId: string,
  run: FrameworkRun,
  answer: FrameworkInteractionAnswer,
  lease: RemoteMutationKeyLease,
  threadId?: string,
): Promise<void> {
  if (
    run.terminal ||
    run.interaction === null ||
    run.interaction.kind !== answer.kind
  )
    throw new Error("这项交互已结束或已更新，请刷新后重试。");
  await mutateFrameworkRun(
    runtime,
    workspaceId,
    run,
    "respond",
    answer,
    lease,
    threadId,
  );
}

export async function cancelFrameworkRun(
  runtime: WorkspaceCapabilityRuntimePort,
  workspaceId: string,
  run: FrameworkRun,
  lease: RemoteMutationKeyLease,
  threadId?: string,
): Promise<void> {
  await mutateFrameworkRun(
    runtime,
    workspaceId,
    run,
    "cancel",
    null,
    lease,
    threadId,
  );
}
