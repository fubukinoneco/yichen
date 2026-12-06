import {
  Check,
  Copy,
  FilePlus2,
  LoaderCircle,
  Pencil,
  Plus,
  RefreshCw,
  Save,
  ShieldCheck,
  Trash2,
  UserX,
  X,
} from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import type {
  ServerAuthorizationGroup,
  ServerAuthorizationManagedMember,
  ServerAuthorizationManagementRequest,
  ServerAuthorizationManagementSnapshot,
  ServerAuthorizationMigrationPlan,
  ServerAuthorizationMutation,
  ServerAuthorizationOverwritePreview,
  ServerAuthorizationSnapshot,
  ServerAuthorizationWriteReceipt,
  ServerFileAction,
  ServerFileAuthorizationRule,
} from "../../../../../.tmp/yichen-contracts/index.js";
import type { ServerAuthorizationRuntimePort } from "../../platform/server-authorization-runtime.js";
import {
  AUTHORIZATION_CORE_GROUP,
  AUTHORIZATION_MODIFY,
  authorizationDifference,
  authorizationErrorCode,
  authorizationFailure,
  authorizationOperationId,
  canSelectAuthorizationGroup,
  copyAuthorization,
  hasAuthorizationModify,
  memberIsProtected,
  newAuthorizationId,
  permissionIsConfigurable,
  permissionLabel,
  setAuthorizationPermission,
} from "./server-authorization-model.js";
import "./server-authorization-panel.css";

export type AuthorizationDirectoryChoice = Readonly<{
  root_id: string;
  root_security_generation: number;
  directory_anchor: string;
  definition_version: number;
  display_name: string;
}>;

export interface AuthorizationDirectoryPickerPort {
  pick(workspaceId: string): Promise<AuthorizationDirectoryChoice | null>;
  label?(rule: ServerFileAuthorizationRule): string | null;
}

export function authorizationRuleMatchesDirectory(
  rule: Pick<ServerFileAuthorizationRule, "root_id" | "root_security_generation" | "directory_anchor" | "definition_version">,
  directory: AuthorizationDirectoryChoice,
): boolean {
  return rule.root_id === directory.root_id && rule.root_security_generation === directory.root_security_generation &&
    rule.directory_anchor === directory.directory_anchor && rule.definition_version === directory.definition_version;
}

type Draft = {
  selection: object;
  kind: "group" | "member";
  id: string;
  revision: number;
  templateRevision: number;
  name: string;
  snapshot: ServerAuthorizationSnapshot;
};
type PendingEffect = Readonly<{
  request: ServerAuthorizationManagementRequest | null;
  submittedDraft: Draft | null;
  operationId: string;
  label: string;
}>;
type PreviewState = Readonly<{
  value: ServerAuthorizationOverwritePreview;
  confirmed: boolean;
}>;
type PanelProps = Readonly<{
  runtime: ServerAuthorizationRuntimePort;
  initialSnapshot?: ServerAuthorizationManagementSnapshot;
  initialTab?: "groups" | "members";
  directoryPicker?: AuthorizationDirectoryPickerPort;
  folderContext?: AuthorizationDirectoryChoice & Readonly<{ location: string }>;
}>;

const fileActions: ReadonlyArray<readonly [ServerFileAction, string]> = [
  ["list", "查看目录"],
  ["read_preview", "读取与预览"],
  ["download", "下载"],
  ["create_file", "上传新文件"],
  ["modify_existing", "覆盖修改"],
  ["mkdir", "创建目录"],
  ["delete", "删除"],
  ["move_rename", "移动与重命名"],
];

export function ServerAuthorizationPanel({
  runtime,
  initialSnapshot,
  initialTab = "groups",
  directoryPicker,
  folderContext,
}: PanelProps) {
  const [snapshotState, setSnapshot] = useState(initialSnapshot ?? null);
  const [loading, setLoading] = useState(initialSnapshot === undefined);
  const [busy, setBusy] = useState(false);
  const [tab, setTab] = useState(initialTab);
  const [draft, setDraft] = useState<Draft | null>(null);
  const [newGroupName, setNewGroupName] = useState("");
  const [error, setError] = useState<{ kind: string; code: string } | null>(
    null,
  );
  const [notice, setNotice] = useState<string | null>(null);
  const [pendingState, setPending] = useState<PendingEffect | null>(null);
  const [preview, setPreview] = useState<PreviewState | null>(null);
  const [migration, setMigration] =
    useState<ServerAuthorizationMigrationPlan | null>(null);
  const [migrationConfirmed, setMigrationConfirmed] = useState(false);
  const [migrationGroups, setMigrationGroups] = useState<
    Record<string, string>
  >({});
  const [ruleLabels, setRuleLabels] = useState<Record<string, string>>({});
  const [memberRemoval, setMemberRemoval] = useState<string | null>(null);
  const context = useRef({ runtime, generation: 0, active: true });
  const operation = useRef(false);
  const pendingReference = useRef<PendingEffect | null>(null);
  const inFlight = useRef<Pick<PendingEffect, "operationId" | "label"> | null>(
    null,
  );
  const currentScope =
    context.current.active && context.current.runtime === runtime;
  const snapshot = currentScope ? snapshotState : null;
  const pending = currentScope ? pendingState : null;
  const localOwner =
    snapshot?.local_owner === true && runtime.source === "local";
  const disabled = busy || pending !== null;
  const initialized = snapshot?.initialized === true;
  const folderMode = folderContext !== undefined;

  const updatePending = useCallback((value: PendingEffect | null) => {
    pendingReference.current = value;
    setPending(value);
  }, []);
  const clearSensitiveState = useCallback(
    (preserveOperation = false) => {
      setSnapshot(null);
      setDraft(null);
      setPreview(null);
      setMigration(null);
      const trace = preserveOperation
        ? (inFlight.current ?? pendingReference.current)
        : null;
      updatePending(
        trace === null ? null : { ...trace, request: null, submittedDraft: null },
      );
      setMigrationGroups({});
      setRuleLabels({});
      setMemberRemoval(null);
    },
    [updatePending],
  );

  const isCurrent = useCallback(
    (ticket: typeof context.current) =>
      context.current === ticket && ticket.active,
    [],
  );
  const readSnapshot = useCallback(
    async (ticket = context.current) => {
      const response = await ticket.runtime.manage({ kind: "snapshot" });
      if (!isCurrent(ticket)) return null;
      if (
        response.kind !== "snapshot" ||
        (ticket.runtime.source === "remote" &&
          (response.snapshot.local_owner ||
            response.snapshot.workspace_id !== ticket.runtime.workspaceId))
      ) {
        throw new Error("remote.response_binding_invalid");
      }
      setSnapshot(response.snapshot);
      return response.snapshot;
    },
    [isCurrent],
  );

  useEffect(() => {
    const ticket = {
      runtime,
      generation: context.current.generation + 1,
      active: true,
    };
    context.current = ticket;
    operation.current = false;
    inFlight.current = null;
    clearSensitiveState();
    setBusy(false);
    setError(null);
    setNotice(null);
    setNewGroupName("");
    setLoading(true);
    if (initialSnapshot !== undefined) {
      if (
        runtime.source === "local" ||
        (!initialSnapshot.local_owner &&
          initialSnapshot.workspace_id === runtime.workspaceId)
      ) {
        setSnapshot(initialSnapshot);
      }
      setLoading(false);
    } else {
      void readSnapshot(ticket)
        .catch((cause: unknown) => {
          if (isCurrent(ticket))
            setError({
              kind: authorizationFailure(cause),
              code: authorizationErrorCode(cause),
            });
        })
        .finally(() => {
          if (isCurrent(ticket)) setLoading(false);
        });
    }
    const unsubscribe = runtime.subscribeInvalidation?.((reason) => {
      if (!context.current.active || context.current.runtime !== runtime)
        return;
      context.current = {
        runtime,
        generation: context.current.generation + 1,
        active: true,
      };
      operation.current = false;
      const preserveOperation = reason === "connection_paused";
      clearSensitiveState(preserveOperation);
      inFlight.current = null;
      setBusy(false);
      setLoading(false);
      setError({
        kind:
          preserveOperation && pendingReference.current !== null
            ? "effect_uncertain"
            : "unavailable",
        code: "workspace.remote_projection_unavailable",
      });
    });
    return () => {
      unsubscribe?.();
      if (context.current.runtime === runtime) {
        context.current = {
          runtime,
          generation: context.current.generation + 1,
          active: false,
        };
        inFlight.current = null;
      }
    };
  }, [runtime, initialSnapshot, clearSensitiveState, isCurrent, readSnapshot]);

  async function refresh() {
    if (operation.current) return;
    const ticket = context.current;
    setLoading(true);
    setError(null);
    try {
      await readSnapshot(ticket);
    } catch (cause) {
      if (!isCurrent(ticket)) return;
      if (authorizationFailure(cause) === "denied")
        clearSensitiveState(pendingReference.current !== null);
      setError({
        kind: authorizationFailure(cause),
        code: authorizationErrorCode(cause),
      });
    } finally {
      if (isCurrent(ticket)) setLoading(false);
    }
  }

  async function execute(
    request: ServerAuthorizationManagementRequest,
    label: string,
    replay = false,
  ) {
    if (operation.current || (pending !== null && !replay)) return;
    const ticket = context.current;
    const submittedDraft = replay ? pending?.submittedDraft ?? null : draft;
    const operationId = authorizationOperationId(request);
    inFlight.current = operationId === null ? null : { operationId, label };
    operation.current = true;
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      const response = await ticket.runtime.manage(request);
      if (!isCurrent(ticket)) return;
      if (response.kind === "overwrite_preview") {
        setPreview({ value: response.preview, confirmed: false });
        return;
      }
      if (response.kind === "migration_plan") {
        setMigration(response.plan);
        setMigrationConfirmed(false);
        return;
      }
      if (
        response.kind !== "receipt" ||
        response.receipt.operation_id !== authorizationOperationId(request)
      )
        throw new Error("remote.response_binding_invalid");
      updatePending(null);
      inFlight.current = null;
      setPreview(null);
      setMigration(null);
      setNotice(
        request.kind === "write" &&
          request.request.mutation.kind === "save_template"
          ? "模板已保存；现有成员权限未改动"
          : response.receipt.changed
            ? `${label}已完成`
            : `${label}未产生变更`,
      );
      if (
        request.kind === "write" &&
        request.request.mutation.kind === "create_group"
      )
        setNewGroupName("");
      // A failed follow-up read is not a failed mutation and never resends it.
      try {
        const next = await readSnapshot(ticket);
        if (next !== null)
          setDraft((current) =>
            synchronizeSavedDraft(
              current,
              request,
              next,
              response.receipt,
              submittedDraft,
            ),
          );
      } catch (cause) {
        if (isCurrent(ticket)) {
          if (authorizationFailure(cause) === "denied") clearSensitiveState();
          setError({
            kind: authorizationFailure(cause),
            code: authorizationErrorCode(cause),
          });
        }
      }
    } catch (cause) {
      if (!isCurrent(ticket)) return;
      const code = authorizationErrorCode(cause);
      const kind =
        operationId !== null &&
        (authorizationFailure(cause) === "effect_uncertain" ||
          code.includes("worker_unavailable") ||
          code.includes("context_changed"))
          ? "effect_uncertain"
          : authorizationFailure(cause);
      if (kind === "effect_uncertain" && operationId !== null)
        updatePending({ request, submittedDraft, operationId, label });
      setError({ kind, code });
      if (kind === "denied") {
        try {
          await readSnapshot(ticket);
        } catch (refreshError) {
          if (
            isCurrent(ticket) &&
            authorizationFailure(refreshError) === "denied"
          )
            clearSensitiveState(pendingReference.current !== null);
        }
      }
    } finally {
      if (isCurrent(ticket)) {
        inFlight.current = null;
        operation.current = false;
        setBusy(false);
      }
    }
  }

  async function queryPending() {
    if (pending === null || operation.current) return;
    const original = pending;
    const ticket = context.current;
    operation.current = true;
    setBusy(true);
    setError(null);
    try {
      const response = await ticket.runtime.manage({
        kind: "operation_receipt",
        operation_id: original.operationId,
      });
      if (!isCurrent(ticket)) return;
      if (
        response.kind !== "operation_receipt" ||
        response.operation_id !== original.operationId ||
        (response.receipt !== null &&
          response.receipt.operation_id !== original.operationId)
      )
        throw new Error("remote.response_binding_invalid");
      if (response.receipt === null) {
        setNotice("尚未找到原操作回执；效果仍未确认");
        return;
      }
      const receipt = response.receipt;
      updatePending(null);
      setPreview(null);
      setMigration(null);
      setNotice(`${original.label}的原操作回执已确认`);
      const next = await readSnapshot(ticket);
      const originalRequest = original.request;
      if (next !== null && originalRequest !== null)
        setDraft((current) =>
          synchronizeSavedDraft(
            current,
            originalRequest,
            next,
            receipt,
            original.submittedDraft,
          ),
        );
    } catch (cause) {
      if (isCurrent(ticket)) {
        if (authorizationFailure(cause) === "denied") clearSensitiveState(true);
        setError({
          kind: authorizationFailure(cause),
          code: authorizationErrorCode(cause),
        });
      }
    } finally {
      if (isCurrent(ticket)) {
        operation.current = false;
        setBusy(false);
      }
    }
  }

  function mutate(mutation: ServerAuthorizationMutation, label: string) {
    void execute(
      {
        kind: "write",
        request: {
          mutation,
          operation_id: newAuthorizationId(),
          trace_id: newAuthorizationId(),
        },
      },
      label,
    );
  }

  function selectGroup(group: ServerAuthorizationGroup) {
    setDraft({
      selection: {},
      kind: "group",
      id: group.group_id,
      revision: group.revision,
      templateRevision: group.template_revision,
      name: group.display_name,
      snapshot: copyAuthorization(group.template),
    });
    setPreview(null);
    setError(null);
  }

  function selectMember(member: ServerAuthorizationManagedMember) {
    if (member.authorization === null) return;
    setMemberRemoval(null);
    setDraft({
      selection: {},
      kind: "member",
      id: member.member_id,
      revision: member.authorization.revision,
      templateRevision: member.authorization.copy_origin.template_revision,
      name: member.display_name,
      snapshot: copyAuthorization(member.authorization.snapshot),
    });
    setError(null);
  }

  async function addDirectory() {
    if (
      directoryPicker === undefined ||
      draft === null ||
      snapshot === null ||
      disabled ||
      !localOwner
    )
      return;
    const ticket = context.current;
    const target = draft;
    try {
      const choice = await directoryPicker.pick(snapshot.workspace_id);
      if (choice === null || !isCurrent(ticket)) return;
      if (folderContext !== undefined && !authorizationRuleMatchesDirectory(choice, folderContext))
        throw new Error("local_files.stale_reference");
      const rule: ServerFileAuthorizationRule = {
        rule_id: newAuthorizationId(),
        root_id: choice.root_id,
        root_security_generation: choice.root_security_generation,
        directory_anchor: choice.directory_anchor,
        definition_version: choice.definition_version,
        include_descendants: true,
        allow: [],
        deny: [],
      };
      setDraft((current) =>
        current?.kind === target.kind && current.id === target.id
          ? {
              ...current,
              snapshot: {
                ...current.snapshot,
                file_rules: [...current.snapshot.file_rules, rule],
              },
            }
          : current,
      );
      setRuleLabels((current) => ({
        ...current,
        [rule.rule_id]: choice.display_name,
      }));
    } catch (cause) {
      if (isCurrent(ticket))
        setError({
          kind: authorizationFailure(cause),
          code: authorizationErrorCode(cause),
        });
    }
  }

  const currentGroup =
    draft?.kind === "group"
      ? snapshot?.groups.find((group) => group.group_id === draft.id)
      : undefined;
  const currentMember =
    draft?.kind === "member"
      ? snapshot?.members.find((member) => member.member_id === draft.id)
      : undefined;
  const currentValue =
    currentGroup?.template ?? currentMember?.authorization?.snapshot;
  const currentRevision =
    currentGroup?.revision ?? currentMember?.authorization?.revision;
  const drifted =
    draft !== null &&
    currentRevision !== undefined &&
    currentRevision !== draft.revision;
  const coreDraft =
    draft?.kind === "group" && draft.id === AUTHORIZATION_CORE_GROUP;
  const candidates =
    snapshot?.groups.filter(
      (group) => group.group_id !== AUTHORIZATION_CORE_GROUP,
    ) ?? [];

  return (
    <section className="server-authorization-panel" aria-label={folderMode ? "文件夹授权" : "共享用户与权限"}>
      <header className="authorization-toolbar">
        <h2>
          <ShieldCheck size={18} aria-hidden="true" />
          {folderMode ? "文件夹授权" : "共享用户与权限"}
        </h2>
        <button
          type="button"
          aria-label="刷新授权状态"
          title="刷新授权状态"
          disabled={busy || loading}
          onClick={() => void refresh()}
        >
          <RefreshCw size={16} className={loading ? "spin" : undefined} />
        </button>
      </header>
      {folderContext === undefined ? null : <div className="authorization-folder-target">
        <strong>{folderContext.display_name}</strong><span title={folderContext.location}>{folderContext.location}</span>
      </div>}
      {error === null ? null : (
        <div
          className="authorization-feedback"
          role="alert"
          data-kind={error.kind}
        >
          <strong>{failureLabel(error.kind)}</strong>
          <span>{error.code}</span>
        </div>
      )}
      {notice === null ? null : (
        <p className="authorization-feedback" role="status">
          {notice}
        </p>
      )}
      {pending === null ? null : (
        <div className="authorization-pending" role="status">
          <strong>原操作效果未确认</strong>
          <code>{pending.operationId}</code>
          <button
            type="button"
            disabled={busy}
            onClick={() => void queryPending()}
          >
            <RefreshCw size={15} />
            查询原操作
          </button>
          {pending.request === null ? null : (
            <button
              type="button"
              disabled={busy}
              onClick={() => {
                if (pending.request !== null)
                  void execute(pending.request, pending.label, true);
              }}
            >
              重发原请求
            </button>
          )}
        </div>
      )}
      {loading && snapshot === null ? (
        <p role="status">
          <LoaderCircle size={16} className="spin" />
          读取授权状态
        </p>
      ) : null}
      {snapshot === null ? null : (
        <>
          <div className="authorization-state">
            <span>
              {snapshot.active
                ? "分组授权已启用"
                : initialized
                  ? "分组授权待激活"
                  : "分组授权未初始化"}
            </span>
            <span>{localOwner ? "本机所有者" : "授权管理者"}</span>
          </div>
          {!initialized && folderMode ? <p className="authorization-unavailable" role="status">共享分组尚未初始化，当前文件夹授权未开放。</p> : null}
          {!initialized && localOwner && !folderMode ? (
            <button
              type="button"
              disabled={disabled}
              onClick={() =>
                void execute(
                  {
                    kind: "initialize",
                    operation_id: newAuthorizationId(),
                    trace_id: newAuthorizationId(),
                  },
                  "初始化分组",
                )
              }
            >
              <Plus size={15} />
              初始化分组
            </button>
          ) : null}
          {initialized ? (
            <>
              <nav className="authorization-tabs" aria-label="授权管理页">
                <button
                  type="button"
                  disabled={disabled}
                  aria-pressed={tab === "groups"}
                  onClick={() => {
                    setTab("groups");
                    setDraft(null);
                  }}
                >
                  分组
                </button>
                <button
                  type="button"
                  disabled={disabled}
                  aria-pressed={tab === "members"}
                  onClick={() => {
                    setTab("members");
                    setDraft(null);
                  }}
                >
                  用户
                </button>
              </nav>
              <div className="authorization-workspace">
                <div className="authorization-directory">
                  {tab === "groups" ? (
                    <>
                      {folderMode ? null : <form
                        className="authorization-create"
                        onSubmit={(event) => {
                          event.preventDefault();
                          if (newGroupName.trim() !== "")
                            mutate(
                              {
                                kind: "create_group",
                                group_id: newAuthorizationId(),
                                display_name: newGroupName.trim(),
                                template: {
                                  schema_version: 1,
                                  grants: [],
                                  file_rules: [],
                                },
                              },
                              "创建分组",
                            );
                        }}
                      >
                        <input
                          aria-label="新分组中文名称"
                          value={newGroupName}
                          maxLength={120}
                          disabled={disabled}
                          onChange={(event) =>
                            setNewGroupName(event.currentTarget.value)
                          }
                        />
                        <button
                          type="submit"
                          aria-label="创建分组"
                          title="创建分组"
                          disabled={disabled || newGroupName.trim() === ""}
                        >
                          <Plus size={16} />
                        </button>
                      </form>}
                      {snapshot.groups.filter(group => !folderMode || group.group_id !== AUTHORIZATION_CORE_GROUP).map((group) => (
                        <button
                          className="authorization-directory-row"
                          type="button"
                          key={group.group_id}
                          aria-pressed={
                            draft?.kind === "group" &&
                            draft.id === group.group_id
                          }
                          disabled={disabled}
                          onClick={() => selectGroup(group)}
                        >
                          <strong>{group.display_name}</strong>
                          <small>
                            {group.group_id === AUTHORIZATION_CORE_GROUP
                              ? "仅本机所有者"
                              : `${snapshot.members.filter((member) => member.authorization?.group_id === group.group_id).length} 位用户`}{" "}
                            · 模板 v{group.template_revision}
                          </small>
                        </button>
                      ))}
                    </>
                  ) : (
                    <>
                      {snapshot.members.map((member) => (
                        <div
                          className="authorization-member-row"
                          key={member.member_id}
                        >
                          <button
                            type="button"
                            disabled={disabled || member.authorization === null}
                            aria-pressed={
                              draft?.kind === "member" &&
                              draft.id === member.member_id
                            }
                            onClick={() => selectMember(member)}
                          >
                            <strong>{member.display_name}</strong>
                            <small>
                              {member.status === "active"
                                ? "正常"
                                : member.status === "suspended"
                                  ? "已暂停"
                                  : "已移除"}{" "}
                              ·{" "}
                              {snapshot.groups.find(
                                (group) =>
                                  group.group_id ===
                                  member.authorization?.group_id,
                              )?.display_name ?? "尚未分组"}
                              {memberIsProtected(member)
                                ? " · 受所有者保护"
                                : ""}
                            </small>
                          </button>
                          {folderMode ? null : <label>
                            <span>所属分组</span>
                            <select
                              aria-label={`${member.display_name}所属分组`}
                              title={member.authorization === null ? "首次入组复制组模板" : "转组保留个人权限；覆盖需另行确认"}
                              value={member.authorization?.group_id ?? ""}
                              disabled={disabled || !snapshot.active || (!localOwner && memberIsProtected(member))}
                              onChange={(event) => {
                                const target = candidates.find(
                                  (group) =>
                                    group.group_id ===
                                    event.currentTarget.value,
                                );
                                if (
                                  target === undefined ||
                                  member.authorization?.group_id ===
                                    target.group_id
                                )
                                  return;
                                if (
                                  !canSelectAuthorizationGroup(
                                    member.authorization?.snapshot ?? null,
                                    target.template,
                                    localOwner,
                                  )
                                )
                                  return;
                                mutate(
                                  member.authorization === null
                                    ? {
                                        kind: "join_member",
                                        member_id: member.member_id,
                                        group_id: target.group_id,
                                        expected_template_revision:
                                          target.template_revision,
                                      }
                                    : {
                                        kind: "transfer_member",
                                        member_id: member.member_id,
                                        expected_revision:
                                          member.authorization.revision,
                                        group_id: target.group_id,
                                        expected_template_revision:
                                          target.template_revision,
                                      },
                                  member.authorization === null
                                    ? "成员入组"
                                    : "成员转组",
                                );
                              }}
                            >
                              <option value="" disabled>
                                选择分组
                              </option>
                              {candidates.map((group) => (
                                <option
                                  key={group.group_id}
                                  value={group.group_id}
                                  disabled={
                                    !canSelectAuthorizationGroup(
                                      member.authorization?.snapshot ?? null,
                                      group.template,
                                      localOwner,
                                    )
                                  }
                                >
                                  {group.display_name}
                                </option>
                              ))}
                            </select>
                          </label>}
                        </div>
                      ))}
                      {snapshot.members.length === 0 ? (
                        <p className="authorization-empty">暂无共享用户</p>
                      ) : null}
                    </>
                  )}
                </div>
                <div className="authorization-editor">
                  {draft === null ? (
                    <p className="authorization-empty">
                      {tab === "groups" ? "未选择分组" : "未选择用户"}
                    </p>
                  ) : (
                    <>
                      <header>
                        <h3>{draft.name}</h3>
                        <span>
                          {draft.kind === "group"
                            ? `模板 v${draft.templateRevision}`
                            : `个人快照 v${draft.revision}`}
                        </span>
                      </header>
                      {drifted && currentValue !== undefined ? (
                        <div className="authorization-comparison" role="status">
                          <strong>服务端已变更，当前编辑仍保留</strong>
                          <Difference
                            before={draft.snapshot}
                            after={currentValue}
                            snapshot={snapshot}
                          />
                          <button
                            type="button"
                            disabled={disabled}
                            onClick={() =>
                              setDraft((value) =>
                                value === null
                                  ? null
                                  : {
                                      ...value,
                                      revision:
                                        currentRevision ?? value.revision,
                                      templateRevision:
                                        currentGroup?.template_revision ??
                                        value.templateRevision,
                                    },
                              )
                            }
                          >
                            以当前版本继续保存
                          </button>
                        </div>
                      ) : null}
                      {draft.kind === "group" && !folderMode ? (
                        <form
                          className="authorization-rename"
                          onSubmit={(event) => {
                            event.preventDefault();
                            mutate(
                              {
                                kind: "rename_group",
                                group_id: draft.id,
                                expected_revision: draft.revision,
                                display_name: draft.name.trim(),
                              },
                              "分组更名",
                            );
                          }}
                        >
                          <label>
                            <span>显示名称</span>
                            <input
                              aria-label="分组显示名称"
                              value={draft.name}
                              maxLength={120}
                              disabled={disabled || (coreDraft && !localOwner)}
                              onChange={(event) =>
                                setDraft({
                                  ...draft,
                                  name: event.currentTarget.value,
                                })
                              }
                            />
                          </label>
                          <button
                            type="submit"
                            title="保存显示名称"
                            aria-label="保存显示名称"
                            disabled={
                              disabled ||
                              drifted ||
                              draft.name.trim() === "" ||
                              (coreDraft && !localOwner)
                            }
                          >
                            <Pencil size={15} />
                          </button>
                        </form>
                      ) : null}
                      {folderMode ? null : <><fieldset
                        disabled={disabled || coreDraft}
                        className="authorization-permissions"
                      >
                        <legend>
                          {draft.kind === "group" ? "分组模板" : "个人例外"}
                        </legend>
                        {snapshot.permissions
                          .filter(permissionIsConfigurable)
                          .map((entry) => {
                            const checked = draft.snapshot.grants.some(
                              (grant) =>
                                grant.permission_id === entry.permission_id,
                            );
                            const held = draft.snapshot.grants.find(
                              (grant) =>
                                grant.permission_id === entry.permission_id,
                            );
                            const stale =
                              held !== undefined &&
                              (held.definition_version !==
                                entry.definition_version ||
                                held.security_epoch !== entry.security_epoch);
                            return (
                              <label key={entry.permission_id}>
                                <input
                                  type="checkbox"
                                  aria-label={permissionLabel(entry)}
                                  checked={checked}
                                  disabled={
                                    (!entry.available && !checked) ||
                                    (entry.permission_id ===
                                      AUTHORIZATION_MODIFY &&
                                      !localOwner)
                                  }
                                  onChange={(event) =>
                                    setDraft({
                                      ...draft,
                                      snapshot: setAuthorizationPermission(
                                        draft.snapshot,
                                        entry,
                                        event.currentTarget.checked,
                                        localOwner,
                                      ),
                                    })
                                  }
                                />
                                <span>{permissionLabel(entry)}</span>
                                {!entry.available ? (
                                  <small>
                                    暂不可用{checked ? "，可撤销旧授权" : ""}
                                  </small>
                                ) : stale ? (
                                  <small>定义已变更，旧授权未生效</small>
                                ) : entry.permission_id ===
                                    AUTHORIZATION_MODIFY && !localOwner ? (
                                  <small>仅本机所有者可改</small>
                                ) : null}
                              </label>
                            );
                          })}
                        {draft.snapshot.grants
                          .filter(
                            (grant) =>
                              !snapshot.permissions.some(
                                (entry) =>
                                  entry.permission_id === grant.permission_id &&
                                  permissionIsConfigurable(entry),
                              ),
                          )
                          .map((grant) => (
                            <div
                              className="authorization-unavailable"
                              key={grant.permission_id}
                            >
                              <span>
                                未识别的既有授权，保留待核对{" "}
                                <code>{grant.permission_id}</code>
                              </span>
                              <button
                                type="button"
                                aria-label={`移除旧授权 ${grant.permission_id}`}
                                title="移除旧授权"
                                disabled={
                                  disabled ||
                                  coreDraft ||
                                  (grant.permission_id ===
                                    AUTHORIZATION_MODIFY &&
                                    !localOwner)
                                }
                                onClick={() =>
                                  setDraft({
                                    ...draft,
                                    snapshot: {
                                      ...draft.snapshot,
                                      grants: draft.snapshot.grants.filter(
                                        (value) =>
                                          value.permission_id !==
                                          grant.permission_id,
                                      ),
                                    },
                                  })
                                }
                              >
                                <Trash2 size={14} />
                              </button>
                            </div>
                          ))}
                      </fieldset>
                      <div className="authorization-fixed">
                        <span>
                          论坛普通功能、成员对话、公共空间编辑与个人私房：固定基础规则
                        </span>
                        <span>
                          商店：成员查看与下载；服务器操作仅本机所有者，尚未开放
                        </span>
                      </div>
                      </>}
                      <section
                        className="authorization-file-rules"
                        aria-label="文件夹权限"
                      >
                        <header>
                          <h4>目录权限</h4>
                          <button
                            type="button"
                            title={folderMode ? "为当前文件夹添加规则" : "添加文件夹规则"}
                            aria-label={folderMode ? "为当前文件夹添加规则" : "添加文件夹规则"}
                            disabled={
                              disabled ||
                              coreDraft ||
                              !localOwner ||
                              directoryPicker === undefined ||
                              (folderContext !== undefined && draft.snapshot.file_rules.some(rule => authorizationRuleMatchesDirectory(rule, folderContext)))
                            }
                            onClick={() => void addDirectory()}
                          >
                            <FilePlus2 size={15} />
                          </button>
                        </header>
                        {!localOwner ? <p className="authorization-unavailable" role="status">目录规则仅本机核心管理员可编辑</p> : null}
                        {directoryPicker === undefined ? (
                          <p
                            className="authorization-unavailable"
                            role="status"
                          >
                            请在文件管理中选定文件夹后配置授权；既有规则保留
                          </p>
                        ) : null}
                        {folderContext !== undefined && !draft.snapshot.file_rules.some(rule => authorizationRuleMatchesDirectory(rule, folderContext)) ?
                          <p className="authorization-unavailable" role="status">本项未单独设置，按上级规则。</p> : null}
                        {draft.snapshot.file_rules.map((rule, index) => folderContext !== undefined && !authorizationRuleMatchesDirectory(rule, folderContext) ? null : (
                          <fieldset
                            key={rule.rule_id}
                            disabled={disabled || coreDraft || !localOwner}
                          >
                            <legend>
                              {ruleLabels[rule.rule_id] ??
                                directoryPicker?.label?.(rule) ??
                                `目录规则 ${index + 1}`}
                            </legend>
                            <label>
                              <input
                                type="checkbox"
                                checked={rule.include_descendants}
                                onChange={(event) =>
                                  updateRule(draft, setDraft, index, {
                                    ...rule,
                                    include_descendants:
                                      event.currentTarget.checked,
                                  })
                                }
                              />
                              应用到子文件夹
                            </label>
                            <div className="authorization-file-actions">
                              {fileActions.map(([action, label]) => (
                                <label key={action}>
                                  <span>{label}</span>
                                  <select
                                    aria-label={`${label}规则 ${index + 1}`}
                                    value={
                                      rule.deny.includes(action)
                                        ? "deny"
                                        : rule.allow.includes(action)
                                          ? "allow"
                                          : "unset"
                                    }
                                    onChange={(event) =>
                                      updateRule(draft, setDraft, index, {
                                        ...rule,
                                        allow: [
                                          ...rule.allow.filter(
                                            (value) => value !== action,
                                          ),
                                          ...(event.currentTarget.value ===
                                          "allow"
                                            ? [action]
                                            : []),
                                        ],
                                        deny: [
                                          ...rule.deny.filter(
                                            (value) => value !== action,
                                          ),
                                          ...(event.currentTarget.value ===
                                          "deny"
                                            ? [action]
                                            : []),
                                        ],
                                      })
                                    }
                                  >
                                    <option value="unset">未单独设置</option>
                                    <option value="allow">允许</option>
                                    <option value="deny">禁止</option>
                                  </select>
                                </label>
                              ))}
                            </div>
                            <button
                              type="button"
                              aria-label={`删除目录规则 ${index + 1}`}
                              title="删除目录规则"
                              onClick={() =>
                                setDraft({
                                  ...draft,
                                  snapshot: {
                                    ...draft.snapshot,
                                    file_rules:
                                      draft.snapshot.file_rules.filter(
                                        (_, currentIndex) =>
                                          currentIndex !== index,
                                      ),
                                  },
                                })
                              }
                            >
                              <Trash2 size={14} />
                            </button>
                          </fieldset>
                        ))}
                      </section>
                      <footer className="authorization-editor-actions">
                        <button
                          type="button"
                          disabled={disabled || drifted || coreDraft}
                          onClick={() =>
                            mutate(
                              draft.kind === "group"
                                ? {
                                    kind: "save_template",
                                    group_id: draft.id,
                                    expected_revision: draft.revision,
                                    expected_template_revision:
                                      draft.templateRevision,
                                    template: copyAuthorization(draft.snapshot),
                                  }
                                : {
                                    kind: "edit_member",
                                    member_id: draft.id,
                                    expected_revision: draft.revision,
                                    snapshot: copyAuthorization(draft.snapshot),
                                  },
                              draft.kind === "group"
                                ? "保存模板"
                                : "保存个人权限",
                            )
                          }
                        >
                          <Save size={15} />
                          {draft.kind === "group" ? "保存模板" : "保存个人权限"}
                        </button>
                        {draft.kind === "group" && !coreDraft ? (
                          <>
                            <button
                              type="button"
                              disabled={disabled || !snapshot.active}
                              onClick={() =>
                                void execute(
                                  {
                                    kind: "preview_overwrite",
                                    group_id: draft.id,
                                    preview_id: newAuthorizationId(),
                                  },
                                  "预览覆盖",
                                )
                              }
                            >
                              <Copy size={15} />
                              {folderMode ? "预览覆盖组员全部权限" : "预览覆盖组员"}
                            </button>
                            {folderMode ? null : <button
                              type="button"
                              aria-label="删除空分组"
                              title="删除空分组"
                              disabled={
                                disabled ||
                                drifted ||
                                (!localOwner && (currentGroup?.template.file_rules.length ?? 0) > 0) ||
                                snapshot.members.some(
                                  (member) =>
                                    member.authorization?.group_id === draft.id,
                                )
                              }
                              onClick={() =>
                                mutate(
                                  {
                                    kind: "delete_group",
                                    group_id: draft.id,
                                    expected_revision: draft.revision,
                                  },
                                  "删除分组",
                                )
                              }
                            >
                              <Trash2 size={15} />
                            </button>}
                          </>
                        ) : null}
                      </footer>
                      {!folderMode && currentMember?.authorization !== null &&
                      currentMember !== undefined ? (
                        <section
                          className="authorization-devices"
                          aria-label="成员状态与设备"
                        >
                          <header>
                            <h4>状态与设备</h4>
                            <button
                              type="button"
                              disabled={
                                disabled ||
                                !snapshot.active ||
                                (!localOwner &&
                                  memberIsProtected(currentMember)) ||
                                currentMember.status === "removed"
                              }
                              onClick={() =>
                                void execute(
                                  {
                                    kind: "set_member_status",
                                    member_id: currentMember.member_id,
                                    expected_revision:
                                      currentMember.authorization?.revision ??
                                      0,
                                    expected_status: currentMember.status,
                                    status:
                                      currentMember.status === "active"
                                        ? "suspended"
                                        : "active",
                                    operation_id: newAuthorizationId(),
                                    trace_id: newAuthorizationId(),
                                  },
                                  currentMember.status === "active"
                                    ? "暂停用户"
                                    : "启用用户",
                                )
                              }
                            >
                              <UserX size={15} />
                              {currentMember.status === "active"
                                ? "暂停用户"
                                : "启用用户"}
                            </button>
                            <button
                              type="button"
                              aria-label="移除用户"
                              title="移除用户"
                              disabled={
                                disabled ||
                                !snapshot.active ||
                                currentMember.status === "removed" ||
                                (!localOwner &&
                                  memberIsProtected(currentMember))
                              }
                              onClick={() =>
                                setMemberRemoval(currentMember.member_id)
                              }
                            >
                              <Trash2 size={15} />
                            </button>
                          </header>
                          {memberRemoval === currentMember.member_id ? (
                            <div role="alertdialog" aria-label="确认移除用户">
                              <strong>移除 {currentMember.display_name}</strong>
                              <button
                                type="button"
                                disabled={
                                  disabled ||
                                  (!localOwner &&
                                    memberIsProtected(currentMember))
                                }
                                onClick={() => {
                                  setMemberRemoval(null);
                                  void execute(
                                    {
                                      kind: "set_member_status",
                                      member_id: currentMember.member_id,
                                      expected_revision:
                                        currentMember.authorization?.revision ??
                                        0,
                                      expected_status: currentMember.status,
                                      status: "removed",
                                      operation_id: newAuthorizationId(),
                                      trace_id: newAuthorizationId(),
                                    },
                                    "移除用户",
                                  );
                                }}
                              >
                                <Check size={15} /> 确认移除
                              </button>
                              <button
                                type="button"
                                title="取消移除"
                                aria-label="取消移除"
                                disabled={disabled}
                                onClick={() => setMemberRemoval(null)}
                              >
                                <X size={15} />
                              </button>
                            </div>
                          ) : null}
                          {currentMember.devices.map((device) => (
                            <div key={device.device_id}>
                              <span>
                                {device.device_name}
                                <small>
                                  {device.status === "allowed"
                                    ? "已认证"
                                    : "已撤销"}
                                </small>
                              </span>
                              <button
                                type="button"
                                aria-label={`撤销设备 ${device.device_name}`}
                                title="撤销设备"
                                disabled={
                                  disabled ||
                                  !snapshot.active ||
                                  device.status !== "allowed" ||
                                  (!localOwner &&
                                    memberIsProtected(currentMember))
                                }
                                onClick={() =>
                                  void execute(
                                    {
                                      kind: "revoke_member_device",
                                      member_id: currentMember.member_id,
                                      device_id: device.device_id,
                                      expected_revision:
                                        currentMember.authorization?.revision ??
                                        0,
                                      operation_id: newAuthorizationId(),
                                      trace_id: newAuthorizationId(),
                                    },
                                    "撤销成员设备",
                                  )
                                }
                              >
                                <X size={15} />
                              </button>
                            </div>
                          ))}
                        </section>
                      ) : null}
                    </>
                  )}
                </div>
              </div>
              {preview === null ? null : (
                <section
                  className="authorization-preview"
                  aria-label="覆盖组员确认"
                >
                  <header>
                    <h3>{folderMode ? "覆盖组员全部权限预览" : "覆盖组员权限预览"}</h3>
                    <button
                      type="button"
                      aria-label="关闭覆盖预览"
                      title="关闭覆盖预览"
                      disabled={disabled}
                      onClick={() => setPreview(null)}
                    >
                      <X size={15} />
                    </button>
                  </header>
                  <p>
                    冻结模板 v{preview.value.template_revision}，
                    {preview.value.members.length}{" "}
                    位用户。个人允许与禁止将完整替换。
                  </p>
                  {preview.value.members.map((memberRevision) => {
                    const member = snapshot.members.find(
                      (value) => value.member_id === memberRevision.member_id,
                    );
                    return (
                      <div key={memberRevision.member_id}>
                        <strong>
                          {member?.display_name ?? "未知用户"} · v
                          {memberRevision.revision}
                        </strong>
                        {member?.authorization === null ||
                        member?.authorization === undefined ? (
                          <span>当前快照不可读</span>
                        ) : (
                          <Difference
                            before={member.authorization.snapshot}
                            after={preview.value.template}
                            snapshot={snapshot}
                          />
                        )}
                        {member?.authorization?.revision !==
                        memberRevision.revision ? (
                          <strong role="status">版本已漂移</strong>
                        ) : null}
                      </div>
                    );
                  })}
                  <label>
                    <input
                      type="checkbox"
                      checked={preview.confirmed}
                      disabled={disabled}
                      onChange={(event) =>
                        setPreview({
                          ...preview,
                          confirmed: event.currentTarget.checked,
                        })
                      }
                    />
                    {folderMode ? "确认覆盖上述用户全部权限" : "确认完整覆盖上述用户"}
                  </label>
                  <button
                    type="button"
                    disabled={
                      disabled ||
                      !preview.confirmed ||
                      preview.value.members.length === 0
                    }
                    onClick={() =>
                      mutate(
                        {
                          kind: "commit_overwrite",
                          preview_id: preview.value.preview_id,
                        },
                        "覆盖组员权限",
                      )
                    }
                  >
                    <Check size={15} />
                    {folderMode ? "确认覆盖全部权限" : "确认覆盖"}
                  </button>
                </section>
              )}
              {!snapshot.active && localOwner && !folderMode ? (
                <section
                  className="authorization-migration"
                  aria-label="既有服务器迁移"
                >
                  <h3>既有服务器迁移</h3>
                  {snapshot.members.map((member) => (
                    <label key={member.member_id}>
                      <span>{member.display_name}</span>
                      <select
                        aria-label={`迁移分组 ${member.display_name}`}
                        value={migrationGroups[member.member_id] ?? ""}
                        disabled={disabled || migration !== null}
                        onChange={(event) =>
                          setMigrationGroups((current) => ({
                            ...current,
                            [member.member_id]: event.currentTarget.value,
                          }))
                        }
                      >
                        <option value="">尚未确认</option>
                        {candidates.map((group) => (
                          <option key={group.group_id} value={group.group_id}>
                            {group.display_name}
                          </option>
                        ))}
                      </select>
                    </label>
                  ))}
                  <button
                    type="button"
                    disabled={
                      disabled ||
                      snapshot.members.some(
                        (member) => !migrationGroups[member.member_id],
                      )
                    }
                    onClick={() =>
                      void execute(
                        {
                          kind: "migration_dry_run",
                          mappings: snapshot.members.map((member) => {
                            const group = candidates.find(
                              (candidate) =>
                                candidate.group_id ===
                                migrationGroups[member.member_id],
                            );
                            if (group === undefined)
                              throw new Error("server.authorization_invalid");
                            return {
                              member_id: member.member_id,
                              group_id: group.group_id,
                              snapshot: copyAuthorization(
                                member.authorization?.snapshot ??
                                  group.template,
                              ),
                            };
                          }),
                        },
                        "迁移预览",
                      )
                    }
                  >
                    <RefreshCw size={15} />
                    生成迁移预览
                  </button>
                  {migration === null ? null : (
                    <>
                      <p>
                        {migration.legacy_member_ids.length} 位历史用户；
                        {migration.groups.length} 个分组。
                      </p>
                      <h4>历史论坛范围扩大</h4>
                      {migration.forum_exposure.length === 0 ? (
                        <p>没有受限历史版块</p>
                      ) : (
                        migration.forum_exposure.map((board) => (
                          <p key={board.board_id}>
                            {board.display_name} · {board.visible_thread_count}{" "}
                            篇主题将对有效成员开放
                          </p>
                        ))
                      )}
                      <label>
                        <input
                          type="checkbox"
                          checked={migrationConfirmed}
                          disabled={disabled}
                          onChange={(event) =>
                            setMigrationConfirmed(event.currentTarget.checked)
                          }
                        />
                        确认映射与历史论坛范围扩大
                      </label>
                      <button
                        type="button"
                        disabled={disabled || !migrationConfirmed}
                        onClick={() =>
                          void execute(
                            {
                              kind: "activate_migration",
                              plan: migration,
                              operation_id: newAuthorizationId(),
                              trace_id: newAuthorizationId(),
                            },
                            "激活分组授权",
                          )
                        }
                      >
                        <Check size={15} />
                        激活分组授权
                      </button>
                      <button
                        type="button"
                        disabled={disabled}
                        onClick={() => {
                          setMigration(null);
                          setMigrationConfirmed(false);
                        }}
                      >
                        返回映射
                      </button>
                    </>
                  )}
                </section>
              ) : null}
            </>
          ) : null}
        </>
      )}
    </section>
  );
}

function updateRule(
  draft: Draft,
  setDraft: (draft: Draft) => void,
  index: number,
  rule: ServerFileAuthorizationRule,
) {
  setDraft({
    ...draft,
    snapshot: {
      ...draft.snapshot,
      file_rules: draft.snapshot.file_rules.map((current, position) =>
        position === index ? rule : current,
      ),
    },
  });
}

export function synchronizeSavedDraft(
  current: Draft | null,
  request: ServerAuthorizationManagementRequest,
  snapshot: ServerAuthorizationManagementSnapshot,
  receipt: ServerAuthorizationWriteReceipt,
  submitted: Draft | null,
): Draft | null {
  if (
    current === null ||
    request.kind !== "write" ||
    submitted === null ||
    current.selection !== submitted.selection
  )
    return current;
  const mutation = request.request.mutation;
  if (
    current.kind === "group" &&
    (mutation.kind === "save_template" || mutation.kind === "rename_group") &&
    mutation.group_id === current.id
  ) {
    const group = receipt.group;
    return group === null ||
      group.group_id !== current.id ||
      current.revision > group.revision
      ? current
      : {
          ...current,
          revision: group.revision,
          templateRevision: group.template_revision,
          ...(mutation.kind === "save_template"
            ? {
                snapshot: authorizationsEqual(current.snapshot, mutation.template)
                  ? copyAuthorization(group.template)
                  : current.snapshot,
              }
            : {
                name:
                  current.name === submitted.name
                    ? group.display_name
                    : current.name,
              }),
        };
  }
  if (
    current.kind === "member" &&
    mutation.kind === "edit_member" &&
    mutation.member_id === current.id
  ) {
    const authorization = snapshot.members.find(
      (value) => value.member_id === current.id,
    )?.authorization;
    return authorization == null
      ? current
      : {
          ...current,
          revision: authorization.revision,
          snapshot: copyAuthorization(authorization.snapshot),
        };
  }
  if (
    mutation.kind === "delete_group" &&
    current.kind === "group" &&
    mutation.group_id === current.id
  )
    return null;
  return current;
}

function authorizationsEqual(
  left: ServerAuthorizationSnapshot,
  right: ServerAuthorizationSnapshot,
): boolean {
  const difference = authorizationDifference(left, right);
  return (
    left.schema_version === right.schema_version &&
    difference.added.length === 0 &&
    difference.removed.length === 0 &&
    difference.updated.length === 0 &&
    difference.changedFileRules === 0
  );
}

function Difference({
  before,
  after,
  snapshot,
}: Readonly<{
  before: ServerAuthorizationSnapshot;
  after: ServerAuthorizationSnapshot;
  snapshot: ServerAuthorizationManagementSnapshot;
}>) {
  const difference = authorizationDifference(before, after);
  const label = (id: string) => {
    const entry = snapshot.permissions.find(
      (entry) => entry.permission_id === id,
    );
    return entry === undefined ? id : permissionLabel(entry);
  };
  return (
    <div className="authorization-difference">
      <span>新增：{difference.added.map(label).join("、") || "无"}</span>
      <span>移除：{difference.removed.map(label).join("、") || "无"}</span>
      <span>定义更新：{difference.updated.map(label).join("、") || "无"}</span>
      <span>目录规则变更：{difference.changedFileRules}</span>
    </div>
  );
}

function failureLabel(kind: string): string {
  if (kind === "conflict") return "版本冲突，编辑仍保留";
  if (kind === "denied") return "操作被拒绝";
  if (kind === "effect_uncertain") return "操作效果未确认，未自动重试";
  return "服务暂不可用";
}
