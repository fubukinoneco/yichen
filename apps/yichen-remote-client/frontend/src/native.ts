import { invoke } from "@tauri-apps/api/core";
import type { PixelAppearanceAssetRequest } from "./pixel-native-media-port.js";
import type { FilePickPurpose, NativeFileChoice } from "./local-file-picker-port.js";
import type { CanonicalFileMediaSeed } from "../../../yichen-desktop-ui/src/components/component-authoring-api.js";
import type { ComponentViewBinding, WorkspaceComponentSlot,
  LocalFileDirectoryTargetsPage, LocalFileDirectoryTargetsRequest, LocalFileEnterPublishedEntryRequest,
  LocalFileEntryView, LocalFileListPage, LocalFileListRequest, LocalFilePublishedEntriesPage, LocalFilePublishedEntriesRequest,
  ServerAuthorizationManagementRequest, ServerAuthorizationManagementResponse,
  ServerConversationMessageTarget, ServerForumBoard, ServerForumPost, ServerForumThreadSummary,
  ServerPixelRoomMapUploadAbort, ServerPixelRoomMapWritePart, ServerPixelRoomWorldPresenceDraft,
  WorkspaceRemoteCapabilityInvokeResult, WorkspaceTransferCancelDownloadRequest, WorkspaceTransferQueuePage,
  WorkspaceTransferQueueRequest, WorkspaceTransferTaskRequest, WorkspaceTransferTaskView,
  WorkspaceTransferUploadRequest, WorkspaceTransferDownloadRequest } from "../../../../.tmp/yichen-contracts/index.js";

export interface Identity { person_id: string; account_name: string; display_name: string }
export type Status = "disconnected" | "connecting" | "connected" | "offline" | "login_required" | "rejected" | "effect_unknown";
export interface Source { workspace_id: string; name: string; source_revision: string; status: Status; forum_available: boolean; conversation_available: boolean; pixel_room_available: boolean; components: WorkspaceComponentSlot[]; logout_fact_status: "pending" | "superseded" | null }
export interface Snapshot { scope_epoch: string; identities: Identity[]; identity: Identity | null; sources: Source[] }
export interface Selection { scope_epoch: string; workspace_id: string; source_revision: string }
export interface ThreadCursor { updated_at_unix_ms: number; thread_id: string }
export interface PostCursor { created_at_unix_ms: number; post_id: string }
export interface Boards { boards: ServerForumBoard[] }
export interface Threads { threads: ServerForumThreadSummary[]; has_more_threads: boolean; next_cursor: ThreadCursor | null }
export interface Posts { thread: ServerForumThreadSummary; posts: ServerForumPost[]; has_more_posts: boolean; next_cursor: PostCursor | null }
export type ConversationRead = { kind: "directory"; after_member_id: string | null }
  | { kind: "threads"; cursor: { snapshot_workspace_event_sequence: number; before_workspace_event_sequence: number; before_thread_id: string } | null }
  | { kind: "messages"; thread_id: string; before_thread_sequence: number | null };
export type ConversationMutation = { kind: "send"; mutation_id: string; target: ServerConversationMessageTarget; reply_to_message_id: string | null; body_text: string }
  | { kind: "read"; mutation_id: string; thread_id: string; last_read_thread_sequence: number };
export type ForumMutation = { kind: "create_thread"; mutation_id: string; board_id: string; title: string; body_text: string; tag_ids: string[] }
  | { kind: "reply"; mutation_id: string; thread_id: string; parent_post_id: string | null; quote_post_id: string | null; body_text: string };
export interface ThreadCreated { thread: ServerForumThreadSummary; first_post: ServerForumPost }
export interface ReplyCreated { post: ServerForumPost }
export type PixelRoomRead = { kind: "world"; byte_offset: number; max_bytes: number; expected_revision: number | null; expected_source_revision: number | null }
  | { kind: "presences" };
export type PixelRoomMutation = { kind: "map_part"; part: ServerPixelRoomMapWritePart }
  | { kind: "abort"; abort: ServerPixelRoomMapUploadAbort }
  | { kind: "presence"; mutation_id: string; view_id: string; presence: ServerPixelRoomWorldPresenceDraft | null };
export type LocalFilesRead = { kind: "published_entries"; request: LocalFilePublishedEntriesRequest }
  | { kind: "directory_targets"; request: LocalFileDirectoryTargetsRequest }
  | { kind: "enter_published_entry"; request: LocalFileEnterPublishedEntryRequest }
  | { kind: "list"; request: LocalFileListRequest };
export type LocalFilesResult = { kind: "published_entries"; page: LocalFilePublishedEntriesPage }
  | { kind: "directory_targets"; page: LocalFileDirectoryTargetsPage }
  | { kind: "enter_published_entry"; entry: LocalFileEntryView }
  | { kind: "list"; page: LocalFileListPage };
export interface ComponentOpenRequest { component_id: string; component_version: string; view_id: string | null; viewport_style_id: string | null; canonical_file_media_seed?: CanonicalFileMediaSeed | null }
export interface ComponentLayout { x: number; y: number; width: number; height: number; visible: boolean }
export interface ComponentProjection { port_id: string; instance_id: string; binding: ComponentViewBinding }

export const native = {
  snapshot: () => invoke<Snapshot>("client_snapshot"),
  importIdentity: (scopeEpoch: string, accountName: string, passphrase: string, deviceName: string) =>
    invoke<void>("client_identity_import", { scopeEpoch, accountName, passphrase, deviceName }),
  unlock: (scopeEpoch: string, personId: string, passphrase: string) => invoke<void>("client_identity_unlock", { scopeEpoch, personId, passphrase }),
  lock: (scopeEpoch: string) => invoke<void>("client_identity_lock", { scopeEpoch }),
  addSource: (scopeEpoch: string, invitation: string) => invoke<string>("client_source_add", { scopeEpoch, invitation }),
  connect: (selection: Selection) => invoke<void>("client_source_connect", { selection }),
  refreshPage: (selection: Selection) => invoke<void>("client_source_page_refresh", { selection }),
  login: (selection: Selection, accountName: string, password: string) => invoke<void>("client_source_login", { selection, accountName, password }),
  disconnect: (selection: Selection) => invoke<void>("client_source_disconnect", { selection }),
  forget: (selection: Selection) => invoke<void>("client_source_forget", { selection }),
  logout: (selection: Selection) => invoke<void>("client_account_logout", { selection }),
  boards: (selection: Selection) => invoke<Boards>("client_forum_read", { selection, read: { kind: "boards" } }),
  threads: (selection: Selection, boardId: string, cursor: ThreadCursor | null) =>
    invoke<Threads>("client_forum_read", { selection, read: { kind: "threads", board_id: boardId, cursor } }),
  posts: (selection: Selection, threadId: string, cursor: PostCursor | null) =>
    invoke<Posts>("client_forum_read", { selection, read: { kind: "posts", thread_id: threadId, cursor } }),
  conversationRead: (selection: Selection, read: ConversationRead) =>
    invoke<WorkspaceRemoteCapabilityInvokeResult>("client_conversation_read", { selection, read }),
  conversationMutate: (selection: Selection, mutation: ConversationMutation) =>
    invoke<WorkspaceRemoteCapabilityInvokeResult>("client_conversation_mutate", { selection, mutation }),
  forumMutate: (selection: Selection, mutation: ForumMutation) =>
    invoke<WorkspaceRemoteCapabilityInvokeResult>("client_forum_mutate", { selection, mutation }),
  pixelRoomRead: (selection: Selection, read: PixelRoomRead) =>
    invoke<WorkspaceRemoteCapabilityInvokeResult>("client_pixel_room_read", { selection, read }),
  pixelRoomMutate: (selection: Selection, mutation: PixelRoomMutation) =>
    invoke<WorkspaceRemoteCapabilityInvokeResult>("client_pixel_room_mutate", { selection, mutation }),
  pixelAppearanceOpenView: (selection: Selection) =>
    invoke("client_pixel_appearance_open_view", { selection }),
  pixelAppearanceDescribe: (selection: Selection, viewId: string, memberId: string) =>
    invoke("client_pixel_appearance_describe", { selection, viewId, memberId }),
  pixelAppearanceManifestPart: (selection: Selection, viewId: string, memberId: string, version: string, offset: number) =>
    invoke("client_pixel_appearance_manifest_part", { selection, viewId, memberId, version, offset }),
  pixelAppearanceOpen: (selection: Selection, viewId: string, request: PixelAppearanceAssetRequest) =>
    invoke("client_pixel_appearance_open", { selection, viewId, request }),
  pixelAppearanceRelease: (selection: Selection, viewId: string, leaseId: string) =>
    invoke("client_pixel_appearance_release", { selection, viewId, leaseId }),
  pixelAppearanceClose: (selection: Selection, viewId: string) =>
    invoke("client_pixel_appearance_close", { selection, viewId }),
  serverAuthorizationManage: (selection: Selection, request: ServerAuthorizationManagementRequest) =>
    invoke<ServerAuthorizationManagementResponse>("client_server_authorization_manage", { selection, request }),
  localFilesRead: (selection: Selection, read: LocalFilesRead) =>
    invoke<LocalFilesResult>("client_local_files_read", { selection, read }),
  transferQueue: (selection: Selection, request: WorkspaceTransferQueueRequest) =>
    invoke<WorkspaceTransferQueuePage>("client_transfer_queue", { selection, request }),
  transferQuery: (selection: Selection, request: WorkspaceTransferTaskRequest) =>
    invoke<WorkspaceTransferTaskView>("client_transfer_query", { selection, request }),
  transferCancelDownload: (selection: Selection, request: WorkspaceTransferCancelDownloadRequest) =>
    invoke<WorkspaceTransferTaskView>("client_transfer_cancel_download", { selection, request }),
  fileTransferAvailable: () => invoke<boolean>("client_file_transfer_available"),
  transferUpload: (selection: Selection, request: WorkspaceTransferUploadRequest) =>
    invoke<WorkspaceTransferTaskView>("client_transfer_upload", { selection, request }),
  transferDownload: (selection: Selection, request: WorkspaceTransferDownloadRequest) =>
    invoke<WorkspaceTransferTaskView>("client_transfer_download", { selection, request }),
  filePick: (selection: Selection, purpose: FilePickPurpose) =>
    invoke<NativeFileChoice | null>("client_file_pick", { selection, purpose }),
  fileDiscardUnusedChoices: (selection: Selection) =>
    invoke<void>("client_file_discard_unused_choices", { selection }),
  componentOpen: (selection: Selection, request: ComponentOpenRequest, layout: ComponentLayout) =>
    invoke<ComponentProjection>("client_component_open", { selection, request, layout }),
  componentLayout: (portId: string, layout: ComponentLayout) =>
    invoke<void>("client_component_layout", { portId, layout }),
  componentDetach: (portId: string) => invoke<void>("client_component_detach", { portId }),
  feedback: () => invoke<void>("client_feedback_save"),
};

export function selection(snapshot: Snapshot, source: Source): Selection {
  return { scope_epoch: snapshot.scope_epoch, workspace_id: source.workspace_id, source_revision: source.source_revision };
}

export function errorText(error: unknown): string {
  switch (error) {
    case "client.cancelled": return "已取消。";
    case "client.identity_unlock_failed": return "身份凭证未能读取或解锁。";
    case "client.device_unavailable": return "设备凭据不可用，请检查系统安全存储。";
    case "client.offline": return "暂时无法连接此来源，请检查网络后重新连接。";
    case "server.account_login_required": return "请重新登录服务器账号。";
    case "server.membership_required": return "此账号尚无访问资格或正在等待审核。";
    case "remote.request_context_changed": return "身份或来源已改变，请重新选择。";
    case "remote.effect_unknown": return "退出结果尚未确认。为避免重复操作，暂不再次提交。";
    case "remote.control_busy": return "请求正在处理，请稍后再试。";
    case "remote.content_unavailable": return "此来源尚未开放此模块。";
    case "remote.mutation_outcome_unknown": return "状态待确认，请查看服务器历史或重试原操作。";
    case "component.renderer_unsupported": return "此组件的当前版本尚不能在此客户端打开。";
    case "component.platform_unsupported": return "此平台尚未支持独立组件视图。";
    case "component.view_capacity_reached": return "已打开的组件视图达到当前上限，请先关闭一个视图。";
    case "component.port_request_pending": return "原组件请求仍在处理，请等待其结果。";
    case "component.port_unavailable": return "组件视图已不可用，请检查原来源状态。";
    case "remote.component_unavailable": return "此来源尚未开放当前组件。";
    case "remote.idempotency_conflict": return "本次内容与原请求冲突，已被服务器拒绝。原请求可能已有结果，请查看历史；新的内容可另发。";
    case "client.conversation_arguments_invalid": return "消息或读取位置不符合要求，请检查内容。";
    case "client.forum_arguments_invalid": return "主题或回复内容不符合要求，请检查内容。";
    case "client.pixel_room_arguments_invalid": return "房间修改或读取位置不符合要求，请检查内容。";
    case "client.pixel_room_pending_limit": return "待确认的房间草稿较多，请先处理已有保存结果。";
    case "pixel_room.space_capacity_reached": return "此来源的房间空间已达当前容量，登录仍有效。";
    case "remote.capability_forbidden": return "此账号当前不能进行这项操作。";
    case "remote.mutation_effect_uncertain":
    case "transfer.effect_uncertain": return "传输操作结果待确认，请查询原任务状态。";
    case "transfer.denied": return "当前不能操作这项传输。";
    case "transfer.conflict": return "任务已发生变化，请刷新原任务后再操作。";
    case "transfer.revoked": return "此传输的访问资格已撤销。";
    case "transfer.expired": return "此传输已过期，请查看原任务结果。";
    case "transfer.invalid_state": return "此任务当前不能进行这项操作，请查看最新状态。";
    case "transfer.source_unavailable": return "此来源的传输服务暂不可用。";
    case "transfer.storage_unavailable": return "接收目标存储暂不可用，请核对原任务后再操作。";
    case "transfer.storage_insufficient": return "接收目标当前可用空间不足，请释放空间后核对原任务。";
    case "transfer.receiver_data_corrupt": return "临时数据校验失败，请核对原任务状态。";
    case "transfer.integrity": return "内容或回执校验未通过，请核对原任务，勿重复提交。";
    case "local_files.denied": return "当前不能读取此目录。";
    case "local_files.not_found": return "目录或文件已不存在，请刷新列表。";
    case "local_files.stale_reference":
    case "local_files.conflict": return "目录或文件已变化，请从原来源重新打开。";
    case "local_files.unavailable": return "此来源的文件服务暂不可用。";
    case "local_files.limit_exceeded": return "目录内容超过本次读取范围，请分批读取。";
    case "transfer.invalid_request": return "传输请求或读取位置不符合要求。";
    case "client.pending_limit": return "当前待确认项较多，请先查看历史并处理已有项。";
    case "client.draft_limit": return "当前草稿较多或内容过长，请先处理已有草稿。";
    case "client.forum_draft_occupied": return "原位置已有草稿。请先处理现在的草稿，再还原这条未发送内容。";
    case "client.feedback_save_failed": return "反馈文件未保存，请选择一个未存在的文件名。";
    default: return "操作未完成，请查看当前连接状态后重试。";
  }
}
