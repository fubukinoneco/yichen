import {
  ArrowRight,
  Check,
  KeyRound,
  LoaderCircle,
  Monitor,
  Pencil,
  Plug,
  Save,
  Server,
  Trash2,
  X,
} from "lucide-react";

import type {
  WorkspaceEntry,
  WorkspaceListResult,
} from "../../../../../.tmp/yichen-contracts/index.js";
import { effectAttributes } from "../../design/effects.js";

export function selectedWorkspaceEntry(
  directory: WorkspaceListResult,
  selectedId: string | null,
): WorkspaceEntry | null {
  return (
    directory.entries.find((entry) => entry.workspace_id === selectedId) ??
    directory.entries.find(
      (entry) => entry.workspace_id === directory.active_workspace_id,
    ) ??
    directory.entries[0] ??
    null
  );
}

export function WorkspaceDirectoryList({
  directory,
  selectedId,
  workspaceClientAvailable,
  operation,
  onSelect,
  onEnter,
  onReconnect,
}: Readonly<{
  directory: WorkspaceListResult;
  selectedId: string | null;
  workspaceClientAvailable: boolean;
  operation: string | null;
  onSelect: (workspaceId: string) => void;
  onEnter: (workspaceId: string) => void;
  onReconnect: (workspaceId: string) => void;
}>) {
  return (
    <ul className="workspace-directory-list" aria-label="工作区列表">
      {directory.entries.map((workspace) => {
        const WorkspaceIcon = workspace.kind === "server" ? Server : Monitor;
        const canEnter = workspaceCanEnter(workspace, workspaceClientAvailable);
        const busy = operation?.endsWith(`:${workspace.workspace_id}`) === true;
        return (
          <li
            key={workspace.workspace_id}
            className="workspace-directory-row"
            data-current={workspace.is_current}
            data-selected={selectedId === workspace.workspace_id}
          >
            <button
              className="workspace-directory-select"
              type="button"
              aria-label={`查看${workspace.display_name}的信息`}
              aria-pressed={selectedId === workspace.workspace_id}
              onClick={() => onSelect(workspace.workspace_id)}
            >
              <WorkspaceIcon size={19} aria-hidden="true" />
              <span className="workspace-directory-identity">
                <strong>
                  {workspace.local_alias ?? workspace.display_name}
                </strong>
                <span className="workspace-directory-meta">
                  <span>{workspaceKindLabel(workspace.kind)}</span>
                  <span>{workspaceRoleLabel(workspace)}</span>
                  {workspace.is_current ? <span>当前</span> : null}
                </span>
                {workspace.last_diagnostic ? (
                  <small className="workspace-directory-diagnostic">
                    {workspaceDiagnosticLabel(
                      workspace.last_diagnostic.kind,
                      workspace.kind,
                    )}
                  </small>
                ) : null}
              </span>
            </button>
            <div className="workspace-directory-actions">
              <span className="workspace-directory-state">
                {workspaceConnectionLabel(
                  workspace.connection_state,
                  workspace.kind,
                )}
              </span>
              {canEnter ? (
                <button
                  className="icon-command"
                  type="button"
                  aria-label={`进入${workspace.display_name}`}
                  title="进入工作区"
                  disabled={operation !== null}
                  onClick={() => onEnter(workspace.workspace_id)}
                  {...effectAttributes("press_feedback")}
                >
                  {busy ? (
                    <LoaderCircle
                      className="spin"
                      size={16}
                      aria-hidden="true"
                    />
                  ) : (
                    <ArrowRight size={16} aria-hidden="true" />
                  )}
                </button>
              ) : workspaceClientAvailable &&
                workspace.kind !== "local_personal" &&
                !workspace.is_current ? (
                <button
                  className="icon-command"
                  type="button"
                  aria-label={`连接${workspace.display_name}`}
                  title="重新连接"
                  disabled={
                    operation !== null ||
                    !workspaceCanReconnect(workspace.connection_state)
                  }
                  onClick={() => onReconnect(workspace.workspace_id)}
                  {...effectAttributes("press_feedback")}
                >
                  {busy ? (
                    <LoaderCircle
                      className="spin"
                      size={16}
                      aria-hidden="true"
                    />
                  ) : (
                    <Plug size={16} aria-hidden="true" />
                  )}
                </button>
              ) : null}
            </div>
          </li>
        );
      })}
    </ul>
  );
}

export function WorkspaceDirectoryDetail({
  workspace,
  busy,
  forgetPending,
  aliasEditing,
  aliasDraft,
  onRequestForget,
  onCancelForget,
  onConfirmForget,
  onStartAlias,
  onAliasDraftChange,
  onCancelAlias,
  onSaveAlias,
  onAccount,
}: Readonly<{
  workspace: WorkspaceEntry;
  busy: boolean;
  forgetPending: boolean;
  aliasEditing: boolean;
  aliasDraft: string;
  onRequestForget: () => void;
  onCancelForget: () => void;
  onConfirmForget: () => void;
  onStartAlias: () => void;
  onAliasDraftChange: (value: string) => void;
  onCancelAlias: () => void;
  onSaveAlias: () => void;
  onAccount?: (() => void) | undefined;
}>) {
  const remote = workspace.kind !== "local_personal";
  const ownerCannotLeave =
    workspace.kind === "server" && workspace.cached_role === "owner";
  const removeLabel = workspaceRemovalLabel(workspace);
  const diagnostic = workspace.last_diagnostic;
  return (
    <section className="workspace-directory-detail" aria-label="工作区信息">
      <header className="workspace-detail-heading">
        <div>
          <span className="workspace-detail-kind">
            {workspaceKindLabel(workspace.kind)}
          </span>
          <h3>{workspace.local_alias ?? workspace.display_name}</h3>
        </div>
        {workspace.is_current ? (
          <span className="workspace-current-marker">
            <Check size={14} aria-hidden="true" />
            当前工作区
          </span>
        ) : null}
      </header>
      <dl className="workspace-detail-facts">
        <div>
          <dt>工作区名称</dt>
          <dd>{workspace.display_name}</dd>
        </div>
        <div>
          <dt>连接状态</dt>
          <dd>
            {workspaceConnectionLabel(
              workspace.connection_state,
              workspace.kind,
            )}
          </dd>
        </div>
        <div>
          <dt>{remote ? "上次同步角色" : "本机身份角色"}</dt>
          <dd>{workspaceRoleLabel(workspace)}</dd>
        </div>
        {remote && workspace.cached_role_at_unix_ms != null ? (
          <div>
            <dt>角色同步时间</dt>
            <dd>{dateTimeLabel(workspace.cached_role_at_unix_ms)}</dd>
          </div>
        ) : null}
      </dl>
      {workspace.public_description ? (
        <p className="workspace-detail-description">
          {workspace.public_description}
        </p>
      ) : null}
      <details className="workspace-detail-diagnostics">
        <summary>标识与最近诊断</summary>
        <dl className="workspace-detail-facts">
          <div>
            <dt>工作区 ID</dt>
            <dd className="workspace-detail-id">{workspace.workspace_id}</dd>
          </div>
          {workspace.server_id ? (
            <div>
              <dt>服务器 ID</dt>
              <dd className="workspace-detail-id">{workspace.server_id}</dd>
            </div>
          ) : null}
          {workspace.device_id ? (
            <div>
              <dt>设备 ID</dt>
              <dd className="workspace-detail-id">{workspace.device_id}</dd>
            </div>
          ) : null}
          {remote && workspace.cached_role_id ? (
            <div>
              <dt>角色 ID</dt>
              <dd className="workspace-detail-id">
                {workspace.cached_role_id}
              </dd>
            </div>
          ) : null}
          <div>
            <dt>最近诊断</dt>
            <dd>
              {diagnostic
                ? workspaceDiagnosticLabel(diagnostic.kind, workspace.kind)
                : "暂无诊断记录"}
            </dd>
          </div>
          {diagnostic ? (
            <>
              <div>
                <dt>诊断代码</dt>
                <dd className="workspace-detail-id">{diagnostic.code}</dd>
              </div>
              <div>
                <dt>记录时间</dt>
                <dd>{dateTimeLabel(diagnostic.occurred_at_unix_ms)}</dd>
              </div>
            </>
          ) : null}
        </dl>
      </details>
      {aliasEditing ? (
        <form
          className="workspace-alias-editor"
          onSubmit={(event) => {
            event.preventDefault();
            onSaveAlias();
          }}
        >
          <label>
            <span>本地备注名称</span>
            <input
              value={aliasDraft}
              maxLength={128}
              aria-label={`${workspace.display_name}的本地备注名称`}
              disabled={busy}
              onChange={(event) =>
                onAliasDraftChange(event.currentTarget.value)
              }
            />
          </label>
          <button
            className="icon-command"
            type="submit"
            aria-label="保存备注名称"
            title="保存备注名称"
            disabled={busy}
          >
            <Save size={16} aria-hidden="true" />
          </button>
          <button
            className="icon-command"
            type="button"
            aria-label="取消编辑备注名称"
            title="取消编辑"
            disabled={busy}
            onClick={onCancelAlias}
          >
            <X size={16} aria-hidden="true" />
          </button>
        </form>
      ) : (
        <div className="workspace-detail-commands">
          {remote && !workspace.is_current ? (
            <button
              className="icon-command"
              type="button"
              aria-label={`编辑${workspace.display_name}的本地备注名称`}
              title="本地备注名称"
              disabled={busy}
              onClick={onStartAlias}
            >
              <Pencil size={16} aria-hidden="true" />
            </button>
          ) : null}
          {onAccount !== undefined &&
          workspace.kind === "server" &&
          workspace.connection_state !== "local" &&
          !ownerCannotLeave ? (
            <button
              type="button"
              disabled={busy}
              aria-label={`管理${workspace.display_name}的服务器账号`}
              onClick={onAccount}
            >
              <KeyRound size={16} aria-hidden="true" />
              服务器账号
            </button>
          ) : null}
          {remote && !workspace.is_current && !forgetPending ? (
            <button
              className="icon-command danger"
              type="button"
              aria-label={
                ownerCannotLeave
                  ? `${workspace.display_name}的服务器所有者不可退出`
                  : `${removeLabel}${workspace.display_name}`
              }
              title={ownerCannotLeave ? "服务器所有者不可退出" : removeLabel}
              disabled={busy || ownerCannotLeave}
              onClick={onRequestForget}
            >
              <Trash2 size={16} aria-hidden="true" />
            </button>
          ) : null}
        </div>
      )}
      {forgetPending ? (
        <fieldset
          className="workspace-remove-confirmation"
          aria-label="确认移除工作区"
        >
          <p>{workspaceRemovalDescription(workspace)}</p>
          <div>
            <button
              className="surface-command danger"
              type="button"
              aria-label={`确认${removeLabel}${workspace.display_name}`}
              disabled={busy || ownerCannotLeave || workspace.is_current}
              onClick={onConfirmForget}
            >
              <Trash2 size={15} aria-hidden="true" />
              确认{removeLabel}
            </button>
            <button
              className="icon-command"
              type="button"
              aria-label={`取消${removeLabel}工作区`}
              title="取消"
              disabled={busy}
              onClick={onCancelForget}
            >
              <X size={16} aria-hidden="true" />
            </button>
          </div>
        </fieldset>
      ) : null}
    </section>
  );
}

function workspaceCanEnter(
  workspace: WorkspaceEntry,
  available: boolean,
): boolean {
  return (
    available &&
    !workspace.is_current &&
    (workspace.connection_state === "local" ||
      workspace.connection_state === "connected")
  );
}

function workspaceCanReconnect(
  state: WorkspaceEntry["connection_state"],
): boolean {
  return (
    state === "disconnected" ||
    state === "session_expired" ||
    state === "membership_required" ||
    state === "unavailable"
  );
}

function workspaceKindLabel(kind: WorkspaceEntry["kind"]): string {
  if (kind === "local_personal") return "本机";
  if (kind === "trusted_device") return "本人设备";
  return "服务器";
}

function workspaceRoleLabel(workspace: WorkspaceEntry): string {
  if (workspace.cached_role_display_name)
    return workspace.cached_role_display_name;
  if (workspace.cached_role === "core_administrator") return "核心管理员";
  if (workspace.cached_role === "owner") return "所有者";
  if (workspace.cached_role === "member") return "普通用户";
  return "角色待同步";
}

function workspaceRemovalLabel(workspace: WorkspaceEntry): string {
  if (
    workspace.kind === "server" &&
    workspace.cached_role !== "owner" &&
    (workspace.cached_role != null || workspace.cached_role_id != null)
  )
    return "退出";
  if (workspace.connection_state === "membership_required")
    return "移除本机申请记录";
  return "移除";
}

function workspaceRemovalDescription(workspace: WorkspaceEntry): string {
  if (
    workspace.kind === "server" &&
    workspaceRemovalLabel(workspace) === "退出"
  )
    return `退出“${workspace.display_name}”并移除本设备的账号记录，其他设备不受影响。`;
  if (workspace.connection_state === "membership_required")
    return workspace.kind === "server"
      ? "移除本机申请记录；服务器端的待审批申请不会自动撤回。"
      : "移除本机连接记录；对方设备上的待确认申请不会自动撤回。";
  return `从本机移除“${workspace.display_name}”的连接记录，不删除对方工作区的数据。`;
}

function workspaceDiagnosticLabel(
  kind: NonNullable<WorkspaceEntry["last_diagnostic"]>["kind"],
  workspaceKind: WorkspaceEntry["kind"],
): string {
  if (kind === "name_resolution_failed") return "最近连接：地址解析失败";
  if (kind === "port_closed") return "最近连接：目标端口未开放";
  if (kind === "network_timeout") return "最近连接：网络超时";
  if (kind === "network_unavailable") return "最近连接：网络不可用";
  if (kind === "tls_rejected") return "最近连接：安全校验失败";
  if (kind === "password_required") return "最近连接：需要密码";
  if (kind === "password_rejected") return "最近连接：密码错误";
  if (kind === "approval_required")
    return workspaceKind === "trusted_device"
      ? "最近连接：等待另一台本人设备确认"
      : "最近连接：等待服务器审批";
  if (kind === "target_mismatch") return "最近连接：邀请类型不匹配";
  if (kind === "invalid_invitation") return "最近连接：邀请无效";
  return "最近连接失败";
}

function workspaceConnectionLabel(
  state: WorkspaceEntry["connection_state"],
  workspaceKind: WorkspaceEntry["kind"],
): string {
  switch (state) {
    case "local":
      return "本机";
    case "connected":
      return "已连接";
    case "resolving":
    case "connecting":
    case "authenticating":
      return "连接中";
    case "session_expired":
      return "会话过期";
    case "fingerprint_changed":
      return "指纹已变化";
    case "membership_required":
      return workspaceKind === "trusted_device" ? "等待本人确认" : "等待加入";
    case "blocked":
      return "已阻止";
    case "unavailable":
      return "不可用";
    case "disconnected":
      return "未连接";
  }
}

function dateTimeLabel(unixMs: number): string {
  const date = new Date(unixMs);
  return Number.isFinite(date.getTime())
    ? date.toLocaleString("zh-CN")
    : "未知";
}
