import { LoaderCircle, Plus, Settings2, Trash2, Users, X } from "lucide-react";
import { type ReactNode, useEffect, useId, useRef, useState } from "react";
import type {
  ServerConversationGroupSummary,
  ServerConversationMember,
  ServerConversationThreadMembersPage,
} from "../../../../../.tmp/yichen-contracts/index.js";
import {
  listAllManagedGroups,
  listAllThreadMembers,
  type ServerConversationRuntimePort,
} from "../../platform/server-conversation-runtime.js";
import { conversationThreadAuthority } from "./conversation-authority.js";
import { ConversationContactAction } from "./conversation-contact-actions.js";
import "./conversation-group-controls.css";

export function canManageConversationGroups(
  runtime: ServerConversationRuntimePort,
  localRuntime: ServerConversationRuntimePort,
  presentation: "split" | "contacts",
): boolean {
  return (
    presentation === "split" &&
    runtime === localRuntime &&
    runtime.supportsHostGroupManagement === true
  );
}

export function GroupDialog({
  title,
  busy,
  onClose,
  children,
}: Readonly<{
  title: string;
  busy: boolean;
  onClose: () => void;
  children: ReactNode;
}>) {
  const ref = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    const dialog = ref.current;
    if (dialog === null || typeof dialog.showModal !== "function") return;
    dialog.showModal();
    return () => dialog.close();
  }, []);
  return (
    <dialog
      ref={ref}
      className="conversation-group-dialog"
      aria-label={title}
      onCancel={(event) => {
        event.preventDefault();
        if (!busy) onClose();
      }}
    >
      <header>
        <h3>{title}</h3>
        <button
          type="button"
          title="关闭"
          aria-label={`关闭${title}`}
          disabled={busy}
          onClick={onClose}
        >
          <X size={17} aria-hidden="true" />
        </button>
      </header>
      {children}
    </dialog>
  );
}

export function ConversationGroupToolbar({
  runtime,
  workspaceId,
  members,
  allowManagement,
  onCreated,
}: Readonly<{
  runtime: ServerConversationRuntimePort;
  workspaceId: string;
  members: ReadonlyArray<ServerConversationMember>;
  allowManagement: boolean;
  onCreated: (group: ServerConversationGroupSummary) => Promise<void>;
}>) {
  const [dialog, setDialog] = useState<"create" | "manage" | null>(null);
  if (runtime.createGroup === undefined) return null;
  return (
    <>
      <ConversationContactAction label="创建群聊" onClick={() => setDialog("create")}>
        <Plus size={16} aria-hidden="true" />
      </ConversationContactAction>
      {allowManagement ? (
        <ConversationContactAction label="管理群聊" onClick={() => setDialog("manage")}>
          <Settings2 size={16} aria-hidden="true" />
        </ConversationContactAction>
      ) : null}
      {dialog === "create" ? (
        <CreateGroupDialog
          runtime={runtime}
          workspaceId={workspaceId}
          members={members}
          onCreated={onCreated}
          onClose={() => setDialog(null)}
        />
      ) : null}
      {dialog === "manage" && allowManagement ? (
        <ManageGroupsDialog
          runtime={runtime}
          workspaceId={workspaceId}
          onClose={() => setDialog(null)}
        />
      ) : null}
    </>
  );
}

function CreateGroupDialog({
  runtime,
  workspaceId,
  members,
  onCreated,
  onClose,
}: Readonly<{
  runtime: ServerConversationRuntimePort;
  workspaceId: string;
  members: ReadonlyArray<ServerConversationMember>;
  onCreated: (group: ServerConversationGroupSummary) => Promise<void>;
  onClose: () => void;
}>) {
  const [name, setName] = useState("");
  const [selected, setSelected] = useState<ReadonlySet<string>>(new Set());
  const [query, setQuery] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const candidates = members.filter(
    (member) =>
      !member.is_self &&
      `${member.display_name} ${member.role_label}`
        .toLocaleLowerCase("zh-CN")
        .includes(query.trim().toLocaleLowerCase("zh-CN")),
  );
  return (
    <GroupDialog title="创建群聊" busy={busy} onClose={onClose}>
      <form
        onSubmit={(event) => {
          event.preventDefault();
          if (
            busy ||
            !name.trim() ||
            selected.size === 0 ||
            runtime.createGroup === undefined
          )
            return;
          const authority = conversationThreadAuthority(
            runtime,
            workspaceId,
            "server:directory",
          );
          const lease = authority.beginSend();
          if (lease === null) return;
          setBusy(true);
          setError(null);
          let accepted = false;
          void runtime
            .createGroup(
              workspaceId,
              { displayName: name, memberIds: [...selected] },
              lease,
            )
            .then(async (group) => {
              accepted = true;
              await onCreated(group);
              onClose();
            })
            .catch(() =>
              setError(
                accepted
                  ? "群聊已创建，列表暂未刷新。"
                  : "群聊未创建，请检查所选成员并重试。",
              ),
            )
            .finally(() => {
              authority.finishMutation(accepted);
              setBusy(false);
            });
        }}
      >
        <label>
          群聊名称
          <input
            required
            maxLength={128}
            value={name}
            disabled={busy}
            onChange={(event) => setName(event.currentTarget.value)}
          />
        </label>
        <label>
          选择成员
          <input
            type="search"
            value={query}
            disabled={busy}
            placeholder="搜索成员"
            onChange={(event) => setQuery(event.currentTarget.value)}
          />
        </label>
        <div className="conversation-group-dialog__members">
          {candidates.map((member) => (
            <label
              key={member.member_id}
              className="conversation-group-dialog__participant"
            >
              <input
                type="checkbox"
                disabled={
                  busy ||
                  (!selected.has(member.member_id) && selected.size >= 99)
                }
                checked={selected.has(member.member_id)}
                onChange={(event) => {
                  const next = new Set(selected);
                  if (event.currentTarget.checked) next.add(member.member_id);
                  else next.delete(member.member_id);
                  setSelected(next);
                }}
              />
              <span>
                {member.display_name}
                <small>{member.role_label}</small>
              </span>
            </label>
          ))}
          {candidates.length === 0 ? <p role="status">没有匹配的成员</p> : null}
        </div>
        {error === null ? null : <p role="alert">{error}</p>}
        <footer>
          <span>已选 {selected.size} 人</span>
          <button
            type="submit"
            disabled={busy || !name.trim() || selected.size === 0}
          >
            {busy ? (
              <LoaderCircle size={15} className="spin" aria-hidden="true" />
            ) : (
              <Plus size={15} aria-hidden="true" />
            )}
            创建群聊
          </button>
        </footer>
      </form>
    </GroupDialog>
  );
}

function ManageGroupsDialog({
  runtime,
  workspaceId,
  onClose,
}: Readonly<{
  runtime: ServerConversationRuntimePort;
  workspaceId: string;
  onClose: () => void;
}>) {
  const [groups, setGroups] = useState<
    ReadonlyArray<ServerConversationGroupSummary>
  >([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    let current = true;
    void listAllManagedGroups(workspaceId, runtime)
      .then((result) => {
        if (current) setGroups(result);
      })
      .catch(() => {
        if (current) setError("群聊列表暂时不可用。");
      })
      .finally(() => {
        if (current) setLoading(false);
      });
    return () => {
      current = false;
    };
  }, [runtime, workspaceId]);
  return (
    <GroupDialog title="管理群聊" busy={false} onClose={onClose}>
      {loading ? (
        <p role="status">正在加载群聊</p>
      ) : groups.length === 0 && error === null ? (
        <p role="status">暂无群聊</p>
      ) : null}
      {error === null ? null : <p role="alert">{error}</p>}
      <ul className="conversation-group-dialog__group-list">
        {groups.map((group) => (
          <li key={group.thread_id}>
            <span>
              {group.display_name}
              <small>{group.member_count} 位成员</small>
            </span>
            <DissolveGroupButton
              runtime={runtime}
              workspaceId={workspaceId}
              threadId={group.thread_id}
              name={group.display_name}
              management
              onDissolved={() =>
                setGroups((current) =>
                  current.filter((item) => item.thread_id !== group.thread_id),
                )
              }
            />
          </li>
        ))}
      </ul>
    </GroupDialog>
  );
}

function DissolveGroupButton({
  runtime,
  workspaceId,
  threadId,
  name,
  management = false,
  onDissolved,
}: Readonly<{
  runtime: ServerConversationRuntimePort;
  workspaceId: string;
  threadId: string;
  name: string;
  management?: boolean;
  onDissolved: () => void;
}>) {
  const [confirming, setConfirming] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const dissolve = management
    ? runtime.manageDissolveGroup
    : runtime.dissolveGroup;
  if (dissolve === undefined) return null;
  return (
    <div className="conversation-group-dissolve">
      <button
        type="button"
        title={`解散${name}`}
        aria-label={`解散${name}`}
        disabled={busy}
        onClick={() => setConfirming(true)}
      >
        <Trash2 size={15} aria-hidden="true" />
      </button>
      {confirming ? (
        <div role="alertdialog" aria-label={`确认解散${name}`}>
          <p>解散“{name}”？</p>
          <button
            type="button"
            disabled={busy}
            onClick={() => setConfirming(false)}
          >
            取消
          </button>
          <button
            type="button"
            disabled={busy}
            onClick={() => {
              const authority = conversationThreadAuthority(
                runtime,
                workspaceId,
                `server:group:${threadId}`,
              );
              const lease = authority.beginSend();
              if (lease === null) {
                setError("当前群聊仍有提交正在处理中。");
                return;
              }
              setBusy(true);
              setError(null);
              let accepted = false;
              void dissolve(workspaceId, threadId, lease)
                .then(() => {
                  accepted = true;
                  conversationThreadAuthority(
                    runtime,
                    workspaceId,
                    "server:directory",
                  ).notifyAcceptedMutation();
                  onDissolved();
                })
                .catch(() => setError("群聊未解散，请刷新后重试。"))
                .finally(() => {
                  authority.finishMutation(accepted);
                  setBusy(false);
                });
            }}
          >
            {busy ? "正在解散" : "确认解散"}
          </button>
        </div>
      ) : null}
      {error === null ? null : <p role="alert">{error}</p>}
    </div>
  );
}

export function ConversationMembersMenu({
  runtime,
  workspaceId,
  threadId,
  name,
  allowDissolve,
}: Readonly<{
  runtime: ServerConversationRuntimePort;
  workspaceId: string;
  threadId: string;
  name: string;
  allowDissolve: boolean;
}>) {
  const [open, setOpen] = useState(false);
  const [page, setPage] = useState<ServerConversationThreadMembersPage | null>(
    null,
  );
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const ref = useRef<HTMLDivElement>(null);
  const id = useId();
  useEffect(() => {
    if (!open) return;
    let current = true;
    setLoading(true);
    setError(null);
    setPage(null);
    void listAllThreadMembers(workspaceId, threadId, runtime)
      .then((result) => {
        if (current) setPage(result);
      })
      .catch(() => {
        if (current) setError("成员列表暂时不可用。");
      })
      .finally(() => {
        if (current) setLoading(false);
      });
    const outside = (event: PointerEvent) => {
      if (!ref.current?.contains(event.target as Node)) setOpen(false);
    };
    const closeOnEscape = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      if (ref.current?.contains(document.activeElement)) ref.current.querySelector("button")?.focus({ preventScroll: true });
      setOpen(false);
    };
    document.addEventListener("pointerdown", outside);
    document.addEventListener("keydown", closeOnEscape);
    return () => {
      current = false;
      document.removeEventListener("pointerdown", outside);
      document.removeEventListener("keydown", closeOnEscape);
    };
  }, [open, runtime, workspaceId, threadId]);
  if (runtime.threadMembers === undefined) return null;
  const isCreator =
    page?.kind === "group" &&
    page.members.some(
      (member) => member.is_self && member.member_id === page.creator_member_id,
    );
  return (
    <div ref={ref} className="conversation-members-menu">
      <ConversationContactAction
        label="群成员"
        aria-expanded={open}
        aria-controls={id}
        onClick={() => setOpen((current) => !current)}
      >
        <Users size={17} aria-hidden="true" />
      </ConversationContactAction>
      {open ? (
        <section
          className="conversation-members-menu__popup"
          id={id}
          aria-label={`${name}的成员`}
        >
          <strong>
            群成员{page === null ? "" : ` (${page.members.length})`}
          </strong>
          {loading ? <p role="status">正在加载成员</p> : null}
          {error === null ? null : <p role="alert">{error}</p>}
          <ul>
            {page?.members.map((member) => (
              <li key={member.member_id}>
                <span>
                  {member.display_name}
                  {member.is_self ? "（我）" : ""}
                </span>
                <small>
                  {member.role_label}
                  {member.member_id === page.creator_member_id
                    ? " · 创建者"
                    : ""}
                </small>
              </li>
            ))}
          </ul>
          {allowDissolve && isCreator ? (
            <DissolveGroupButton
              runtime={runtime}
              workspaceId={workspaceId}
              threadId={threadId}
              name={name}
              onDissolved={() => setOpen(false)}
            />
          ) : null}
        </section>
      ) : null}
    </div>
  );
}
