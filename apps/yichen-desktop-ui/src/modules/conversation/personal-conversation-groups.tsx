import {
  Bot,
  LoaderCircle,
  Plus,
  RefreshCw,
  RotateCw,
  Settings2,
  Trash2,
  Users,
} from "lucide-react";
import { useEffect, useState } from "react";
import {
  type PersonalConversationAuthor,
  type PersonalConversationGroup,
  type PersonalConversationGroupIntent,
  type PersonalConversationGroupReceipt,
  type PersonalConversationParticipant,
  type PersonalConversationParticipantRef,
  type PersonalConversationRuntimePort,
  personalConversationError,
  personalParticipantKey,
} from "../../platform/personal-conversation-runtime.js";
import { conversationThreadAuthority } from "./conversation-authority.js";
import { ConversationContactAction } from "./conversation-contact-actions.js";
import { GroupDialog } from "./conversation-group-controls.js";

export function PersonalGroupPendingList({
  runtime,
  workspaceId,
  intents,
  bindingFence,
  onReconciled,
}: Readonly<{
  runtime: PersonalConversationRuntimePort;
  workspaceId: string;
  intents: readonly PersonalConversationGroupIntent[];
  bindingFence: string | null;
  onReconciled: () => Promise<void>;
}>) {
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  if (intents.length === 0) return null;
  const submit = async (
    intent: PersonalConversationGroupIntent,
    retry: boolean,
  ) => {
    if (busy !== null) return;
    const operation = intent.operation;
    const mutationId = operation.request.mutation_id;
    const authority = conversationThreadAuthority(
      runtime,
      workspaceId,
      `personal:pending-group:${mutationId}`,
    );
    if (authority.beginSend() === null) return;
    setBusy(mutationId);
    setError(null);
    let accepted = false;
    try {
      const receipt = !retry
        ? await runtime.groupReceipt(workspaceId, mutationId)
        : operation.kind === "group_create"
          ? await runtime.createGroup(workspaceId, operation.request)
          : operation.kind === "manage_group_dissolve"
            ? await runtime.manageDissolveGroup(workspaceId, operation.request)
            : await runtime.dissolveGroup(workspaceId, operation.request);
      accepted = receipt.status !== "not_found";
      await onReconciled();
    } catch (cause) {
      setError(personalConversationError(cause));
    } finally {
      authority.finishMutation(accepted);
      setBusy(null);
    }
  };
  return (
    <>
      <p className="conversation-module__group-label">未确认群操作</p>
      <ul className="conversation-group-dialog__group-list">
        {intents.map((intent) => (
          <li key={intent.operation.request.mutation_id}>
            <span>
              {intent.operation.kind === "group_create"
                ? `建群：${intent.operation.request.display_name}`
                : `解散群聊 ${intent.operation.request.conversation_id.slice(0, 8)}`}
              <small>
                {intent.created_with_binding !== undefined &&
                intent.created_with_binding !== bindingFence
                  ? "连接已更新，原编号保留"
                  : "待检查回执"}
              </small>
            </span>
            <button
              type="button"
              title="检查原群操作回执"
              aria-label="检查原群操作回执"
              disabled={busy !== null}
              onClick={() => void submit(intent, false)}
            >
              <RefreshCw size={15} />
            </button>
            <button
              type="button"
              title="重试原群操作"
              aria-label="重试原群操作"
              disabled={busy !== null}
              onClick={() => void submit(intent, true)}
            >
              {busy === intent.operation.request.mutation_id ? (
                <LoaderCircle size={15} className="spin" />
              ) : (
                <RotateCw size={15} />
              )}
            </button>
          </li>
        ))}
      </ul>
      {error === null ? null : <p role="alert">{error}</p>}
    </>
  );
}

export async function readPersonalGroups(
  runtime: PersonalConversationRuntimePort,
  workspaceId: string,
  management = false,
) {
  const read = management ? runtime.manageGroups : runtime.groups;
  const first = await read(workspaceId);
  const groups = [...first.groups];
  let cursor = first.next_cursor;
  const cursors = new Set<string>();
  while (cursor !== null) {
    if (cursors.has(cursor) || cursors.size >= 32)
      throw new Error("Invalid Personal group cursor");
    cursors.add(cursor);
    const page = await read(workspaceId, cursor);
    if (page.directory_revision !== first.directory_revision)
      throw new Error("Personal groups changed during pagination");
    groups.push(...page.groups);
    cursor = page.next_cursor;
  }
  if (
    new Set(groups.map((entry) => entry.conversation_id)).size !== groups.length
  )
    throw new Error("Duplicate Personal group");
  return groups;
}

async function readParticipants(
  runtime: PersonalConversationRuntimePort,
  workspaceId: string,
) {
  const first = await runtime.participants(workspaceId);
  const participants = [...first.participants];
  let cursor = first.next_cursor;
  const cursors = new Set<string>();
  while (cursor !== null) {
    if (cursors.has(cursor) || cursors.size >= 32)
      throw new Error("Invalid Personal participant cursor");
    cursors.add(cursor);
    const page = await runtime.participants(workspaceId, cursor);
    if (page.directory_revision !== first.directory_revision)
      throw new Error("Personal participants changed during pagination");
    participants.push(...page.participants);
    cursor = page.next_cursor;
  }
  if (
    new Set(
      participants.map((entry) => personalParticipantKey(entry.participant)),
    ).size !== participants.length
  )
    throw new Error("Duplicate Personal participant");
  return participants;
}

export function personalParticipantLabel(
  entry: PersonalConversationParticipant,
): string {
  return (
    entry.display_name ??
    `${entry.participant.actor_kind === "ai" ? "AI" : "真人"} ${entry.participant.actor_id.slice(0, 8)}`
  );
}

export function PersonalGroupToolbar({
  runtime,
  workspaceId,
  self,
  canManage,
  onCreated,
}: Readonly<{
  runtime: PersonalConversationRuntimePort;
  workspaceId: string;
  self: PersonalConversationAuthor | null;
  canManage: boolean;
  onCreated: (group: PersonalConversationGroup) => Promise<void>;
}>) {
  const [dialog, setDialog] = useState<"create" | "manage" | null>(null);
  return (
    <>
      <ConversationContactAction
        label="创建群聊"
        disabled={self === null}
        onClick={() => setDialog("create")}
      >
        <Plus size={16} />
      </ConversationContactAction>
      {canManage ? (
        <ConversationContactAction label="管理群聊" onClick={() => setDialog("manage")}>
          <Settings2 size={16} />
        </ConversationContactAction>
      ) : null}
      {dialog === "create" && self !== null ? (
        <PersonalCreateGroup
          runtime={runtime}
          workspaceId={workspaceId}
          self={self}
          onCreated={onCreated}
          onClose={() => setDialog(null)}
        />
      ) : null}
      {dialog === "manage" && canManage ? (
        <PersonalManageGroups
          runtime={runtime}
          workspaceId={workspaceId}
          onClose={() => setDialog(null)}
        />
      ) : null}
    </>
  );
}

function PersonalCreateGroup({
  runtime,
  workspaceId,
  self,
  onCreated,
  onClose,
}: Readonly<{
  runtime: PersonalConversationRuntimePort;
  workspaceId: string;
  self: PersonalConversationAuthor;
  onCreated: (group: PersonalConversationGroup) => Promise<void>;
  onClose: () => void;
}>) {
  const [participants, setParticipants] = useState<
    readonly PersonalConversationParticipant[]
  >([]);
  const [loading, setLoading] = useState(true);
  const [name, setName] = useState("");
  const [query, setQuery] = useState("");
  const [selected, setSelected] = useState<
    ReadonlyMap<string, PersonalConversationParticipantRef>
  >(new Map());
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    let current = true;
    void readParticipants(runtime, workspaceId)
      .then((entries) => {
        if (current) setParticipants(entries);
      })
      .catch((cause) => {
        if (current) setError(personalConversationError(cause));
      })
      .finally(() => {
        if (current) setLoading(false);
      });
    return () => {
      current = false;
    };
  }, [runtime, workspaceId]);
  const candidates = participants.filter(
    (entry) =>
      personalParticipantKey(entry.participant) !==
        personalParticipantKey(self) &&
      `${personalParticipantLabel(entry)} ${entry.participant.source_device_id}`
        .toLocaleLowerCase()
        .includes(query.trim().toLocaleLowerCase()),
  );
  return (
    <GroupDialog title="创建群聊" busy={busy} onClose={onClose}>
      <form
        onSubmit={(event) => {
          event.preventDefault();
          if (busy || loading || !name.trim() || selected.size === 0) return;
          const authority = conversationThreadAuthority(
            runtime,
            workspaceId,
            "personal:group-directory",
          );
          const lease = authority.beginSend();
          if (lease === null) return;
          const refs = [...selected.entries()]
            .sort(([left], [right]) => left.localeCompare(right))
            .map(([, ref]) => ref);
          const mutationId = lease.keyFor(
            JSON.stringify(["group_create", workspaceId, name.trim(), refs]),
          );
          setBusy(true);
          setError(null);
          let accepted = false;
          void runtime
            .createGroup(workspaceId, {
              mutation_id: mutationId,
              display_name: name.trim(),
              participants: refs,
            })
            .then(async (receipt) => {
              if (receipt.status !== "created")
                throw new Error("Group creation is not confirmed");
              accepted = true;
              await onCreated(receipt.group);
              onClose();
            })
            .catch((cause) =>
              setError(
                accepted
                  ? "群聊已创建，列表暂未刷新。"
                  : personalConversationError(cause),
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
          {loading ? <p role="status">正在加载成员</p> : null}
          {candidates.map((entry) => {
            const key = personalParticipantKey(entry.participant);
            const eligible =
              entry.participant.actor_kind === "human" ||
              entry.accepting === true;
            return (
              <label
                key={key}
                className="conversation-group-dialog__participant"
              >
                <input
                  type="checkbox"
                  checked={selected.has(key)}
                  disabled={
                    busy ||
                    !eligible ||
                    (!selected.has(key) && selected.size >= 99)
                  }
                  onChange={(event) => {
                    const next = new Map(selected);
                    if (event.currentTarget.checked)
                      next.set(key, entry.participant);
                    else next.delete(key);
                    setSelected(next);
                  }}
                />
                <span>
                  {personalParticipantLabel(entry)}
                  <small>
                    {entry.participant.actor_kind === "ai"
                      ? eligible
                        ? "已接入 AI"
                        : "AI 未开启接收"
                      : "真人"}{" "}
                    · {entry.participant.source_device_id.slice(0, 8)}
                  </small>
                </span>
              </label>
            );
          })}
          {!loading && candidates.length === 0 ? (
            <p role="status">没有匹配的成员</p>
          ) : null}
        </div>
        {error === null ? null : <p role="alert">{error}</p>}
        <footer>
          <span>已选 {selected.size} 位</span>
          <button
            type="submit"
            disabled={busy || loading || !name.trim() || selected.size === 0}
          >
            {busy ? (
              <LoaderCircle size={15} className="spin" />
            ) : (
              <Plus size={15} />
            )}
            创建群聊
          </button>
        </footer>
      </form>
    </GroupDialog>
  );
}

function PersonalManageGroups({
  runtime,
  workspaceId,
  onClose,
}: Readonly<{
  runtime: PersonalConversationRuntimePort;
  workspaceId: string;
  onClose: () => void;
}>) {
  const [groups, setGroups] = useState<readonly PersonalConversationGroup[]>(
    [],
  );
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    let current = true;
    void readPersonalGroups(runtime, workspaceId, true)
      .then((entries) => {
        if (current) setGroups(entries);
      })
      .catch((cause) => {
        if (current) setError(personalConversationError(cause));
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
      {loading ? <p role="status">正在加载群聊</p> : null}
      {error === null ? null : <p role="alert">{error}</p>}
      <ul className="conversation-group-dialog__group-list">
        {groups.map((entry) => (
          <li key={entry.conversation_id}>
            <span>
              {entry.display_name}
              <small>{entry.member_count} 位成员</small>
            </span>
            <PersonalGroupDissolveButton
              runtime={runtime}
              workspaceId={workspaceId}
              group={entry}
              management
              onDissolved={() =>
                setGroups((current) =>
                  current.filter(
                    (group) => group.conversation_id !== entry.conversation_id,
                  ),
                )
              }
            />
          </li>
        ))}
      </ul>
      {!loading && groups.length === 0 && error === null ? (
        <p role="status">暂无群聊</p>
      ) : null}
    </GroupDialog>
  );
}

export function PersonalGroupDissolveButton({
  runtime,
  workspaceId,
  group,
  management = false,
  onDissolved,
}: Readonly<{
  runtime: PersonalConversationRuntimePort;
  workspaceId: string;
  group: PersonalConversationGroup;
  management?: boolean;
  onDissolved: () => void;
}>) {
  const [confirming, setConfirming] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  return (
    <div className="conversation-group-dissolve">
      <ConversationContactAction
        label="解散群聊"
        aria-label={`解散群聊 ${group.display_name}`}
        disabled={busy}
        onClick={() => setConfirming(true)}
      >
        <Trash2 size={15} />
      </ConversationContactAction>
      {confirming ? (
        <div role="alertdialog" aria-label={`确认解散${group.display_name}`}>
          <p>解散“{group.display_name}”？</p>
          <button
            type="button"
            disabled={busy}
            onClick={() => { setConfirming(false); setError(null); }}
          >
            取消
          </button>
          <button
            type="button"
            disabled={busy}
            onClick={() => {
              if (busy) return;
              const authority = conversationThreadAuthority(
                runtime,
                workspaceId,
                `personal:${group.conversation_id}`,
              );
              const lease = authority.beginSend();
              if (lease === null) return;
              const input = {
                conversation_id: group.conversation_id,
                mutation_id: lease.keyFor(
                  JSON.stringify([
                    management ? "manage_group_dissolve" : "group_dissolve",
                    workspaceId,
                    group.conversation_id,
                  ]),
                ),
              };
              setBusy(true);
              setError(null);
              let accepted = false;
              const pending: Promise<PersonalConversationGroupReceipt> =
                management
                  ? runtime.manageDissolveGroup(workspaceId, input)
                  : runtime.dissolveGroup(workspaceId, input);
              void pending
                .then((receipt) => {
                  if (receipt.status !== "dissolved")
                    throw new Error("Group dissolution is not confirmed");
                  accepted = true;
                  onDissolved();
                })
                .catch((cause) => setError(personalConversationError(cause)))
                .finally(() => {
                  authority.finishMutation(accepted);
                  setBusy(false);
                });
            }}
          >
            {busy ? <LoaderCircle size={15} className="spin" /> : null}
            {busy ? "正在解散" : "确认解散"}
          </button>
          {error === null ? null : <small role="alert">{error}</small>}
        </div>
      ) : null}
    </div>
  );
}

export function PersonalGroupMembersMenu({
  runtime,
  workspaceId,
  group,
}: Readonly<{
  runtime: PersonalConversationRuntimePort;
  workspaceId: string;
  group: PersonalConversationGroup;
}>) {
  const [open, setOpen] = useState(false);
  const [participants, setParticipants] = useState<
    readonly PersonalConversationParticipant[]
  >([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    if (!open) return;
    let current = true;
    setLoading(true);
    setError(null);
    const read = async () => {
      const first = await runtime.groupMembers(
        workspaceId,
        group.conversation_id,
      );
      const entries = [...first.participants];
      let cursor = first.next_cursor;
      const cursors = new Set<string>();
      while (cursor !== null) {
        if (cursors.has(cursor) || cursors.size >= 3)
          throw new Error("Invalid Personal group members cursor");
        cursors.add(cursor);
        const page = await runtime.groupMembers(
          workspaceId,
          group.conversation_id,
          cursor,
        );
        if (
          personalParticipantKey(page.creator) !==
          personalParticipantKey(first.creator)
        )
          throw new Error("Personal group creator changed");
        entries.push(...page.participants);
        cursor = page.next_cursor;
      }
      if (
        new Set(
          entries.map((entry) => personalParticipantKey(entry.participant)),
        ).size !== entries.length
      )
        throw new Error("Duplicate Personal group member");
      if (current) setParticipants(entries);
    };
    void read()
      .catch((cause) => {
        if (current) setError(personalConversationError(cause));
      })
      .finally(() => {
        if (current) setLoading(false);
      });
    return () => {
      current = false;
    };
  }, [open, runtime, workspaceId, group.conversation_id]);
  return (
    <>
      <ConversationContactAction label="群聊成员" onClick={() => setOpen(true)}>
        <Users size={16} />
      </ConversationContactAction>
      {open ? (
        <GroupDialog
          title="群聊成员"
          busy={false}
          onClose={() => setOpen(false)}
        >
          {loading ? <p role="status">正在加载成员</p> : null}
          {error === null ? null : <p role="alert">{error}</p>}
          <ul className="conversation-group-dialog__group-list">
            {participants.map((entry) => (
              <li key={personalParticipantKey(entry.participant)}>
                {entry.participant.actor_kind === "ai" ? (
                  <Bot size={16} />
                ) : (
                  <Users size={16} />
                )}
                <span>
                  {personalParticipantLabel(entry)}
                  <small>
                    {entry.participant.actor_kind === "ai" ? "AI" : "真人"} ·{" "}
                    {entry.participant.source_device_id.slice(0, 8)}
                  </small>
                </span>
              </li>
            ))}
          </ul>
        </GroupDialog>
      ) : null}
    </>
  );
}
