import {
  AlertTriangle,
  FolderPlus,
  LoaderCircle,
  Merge,
  MessagesSquare,
  RefreshCw,
  Tags,
} from "lucide-react";
import type { FormEvent } from "react";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";

import { effectAttributes } from "../../design/effects.js";
import {
  type ForumOwnerRuntimePort,
  type ForumOwnerSnapshot,
  forumOwnerRuntime,
} from "../../platform/forum-owner-runtime.js";

type ForumOwnerLoadState =
  | Readonly<{ phase: "loading" }>
  | Readonly<{ phase: "ready"; value: ForumOwnerSnapshot }>
  | Readonly<{ phase: "failed" }>;

export function ForumOwnerSettings({
  workspaceId,
  runtime = forumOwnerRuntime,
  initialSnapshot = null,
  onBoardsChanged,
  onTagsChanged,
}: Readonly<{
  workspaceId: string;
  runtime?: ForumOwnerRuntimePort;
  initialSnapshot?: ForumOwnerSnapshot | null;
  onBoardsChanged?: () => void;
  onTagsChanged?: () => void;
}>) {
  const [state, setState] = useState<ForumOwnerLoadState>(() =>
    initialSnapshot?.workspace_id === workspaceId
      ? { phase: "ready", value: initialSnapshot }
      : { phase: "loading" },
  );
  const [operation, setOperation] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const currentWorkspace = useRef(workspaceId);
  currentWorkspace.current = workspaceId;

  const acceptSnapshot = useCallback(
    (snapshot: ForumOwnerSnapshot) => {
      if (snapshot.workspace_id !== workspaceId || currentWorkspace.current !== workspaceId) {
        throw new Error("forum.owner_workspace_mismatch");
      }
      setState({ phase: "ready", value: snapshot });
    },
    [workspaceId],
  );

  const refresh = useCallback(async () => {
    if (operation !== null) return;
    setOperation("refresh");
    setError(null);
    setNotice(null);
    try {
      acceptSnapshot(await runtime.snapshot());
    } catch {
      if (currentWorkspace.current !== workspaceId) return;
      setState((current) => current.phase === "ready" && current.value.workspace_id === workspaceId ? current : { phase: "failed" });
      setError("刷新未完成，已保留上次读取的管理状态和草稿，请稍后重新刷新核对。");
    } finally {
      if (currentWorkspace.current === workspaceId) setOperation(null);
    }
  }, [acceptSnapshot, operation, runtime, workspaceId]);

  useEffect(() => {
    setOperation(null);
    setError(null);
    setNotice(null);
    if (initialSnapshot?.workspace_id === workspaceId) {
      setState({ phase: "ready", value: initialSnapshot });
      return;
    }
    let active = true;
    setState({ phase: "loading" });
    void runtime
      .snapshot()
      .then((snapshot) => {
        if (!active) return;
        if (snapshot.workspace_id !== workspaceId) {
          throw new Error("forum.owner_workspace_mismatch");
        }
        setState({ phase: "ready", value: snapshot });
      })
      .catch(() => {
        if (active) setState({ phase: "failed" });
      });
    return () => {
      active = false;
    };
  }, [initialSnapshot, runtime, workspaceId]);

  async function createBoard(
    displayName: string,
    description: string,
    sortOrder: number,
  ): Promise<boolean> {
    if (operation !== null) return false;
    setOperation("create-board");
    setError(null);
    setNotice(null);
    try {
      acceptSnapshot(
        await runtime.createBoard(displayName, description, sortOrder),
      );
      setNotice("版块已创建");
      onBoardsChanged?.();
      return true;
    } catch {
      if (currentWorkspace.current === workspaceId) setError("无法确认论坛版块已创建，请刷新核对后再操作。输入已保留。");
      return false;
    } finally {
      if (currentWorkspace.current === workspaceId) setOperation(null);
    }
  }

  async function createTag(label: string): Promise<boolean> {
    if (operation !== null) return false;
    setOperation("create-tag");
    setError(null);
    setNotice(null);
    try {
      acceptSnapshot(await runtime.createTag(label));
      setNotice("标签已创建。");
      onTagsChanged?.();
      return true;
    } catch {
      if (currentWorkspace.current === workspaceId) setError("无法确认标签已创建，请刷新核对名称是否已存在。输入已保留。");
      return false;
    } finally {
      if (currentWorkspace.current === workspaceId) setOperation(null);
    }
  }

  async function mergeBoard(
    sourceBoardId: string,
    targetBoardId: string,
  ): Promise<boolean> {
    if (operation !== null || sourceBoardId === targetBoardId) return false;
    setOperation("merge-board");
    setError(null);
    setNotice(null);
    try {
      acceptSnapshot(await runtime.mergeBoard(sourceBoardId, targetBoardId));
      setNotice("版块已合并");
      onBoardsChanged?.();
      return true;
    } catch {
      if (currentWorkspace.current === workspaceId) setError("无法确认论坛版块已合并，请刷新核对，不要直接重复合并。");
      return false;
    } finally {
      if (currentWorkspace.current === workspaceId) setOperation(null);
    }
  }

  async function setBoardRoles(
    boardId: string,
    allowedRoleIds: ReadonlyArray<string>,
  ): Promise<boolean> {
    if (operation !== null) return false;
    setOperation(`board-roles:${boardId}`);
    setError(null);
    setNotice(null);
    try {
      acceptSnapshot(await runtime.setBoardRoles(boardId, allowedRoleIds));
      setNotice("版块可见角色已更新");
      return true;
    } catch {
      if (currentWorkspace.current === workspaceId) setError("无法确认版块可见角色已更新，请刷新核对。");
      return false;
    } finally {
      if (currentWorkspace.current === workspaceId) setOperation(null);
    }
  }

  return (
    <section className="forum-owner-settings" aria-label="论坛所有者设置">
      {state.phase === "loading" || (state.phase === "ready" && state.value.workspace_id !== workspaceId) ? (
        <div className="forum-owner-settings__status" role="status">
          <LoaderCircle className="spin" size={20} aria-hidden="true" />
          <span>正在读取论坛管理状态</span>
        </div>
      ) : state.phase === "failed" ? (
        <div className="forum-owner-settings__status" role="alert">
          <MessagesSquare size={20} aria-hidden="true" />
          <span>论坛管理状态暂不可读</span>
          <button
            type="button"
            onClick={() => void refresh()}
            {...effectAttributes("press_feedback")}
          >
            <RefreshCw size={15} aria-hidden="true" />
            重试
          </button>
        </div>
      ) : (
        <ForumOwnerSettingsReady
          key={workspaceId}
          snapshot={state.value}
          operation={operation}
          onRefresh={() => void refresh()}
          onCreateBoard={createBoard}
          onCreateTag={createTag}
          onMergeBoard={mergeBoard}
          onSetBoardRoles={setBoardRoles}
        />
      )}
      {error === null ? null : (
        <p className="remote-forum__error" role="alert">
          {error}
        </p>
      )}
      {notice === null ? null : (
        <p className="remote-forum__success" role="status">
          {notice}
        </p>
      )}
    </section>
  );
}

function ForumOwnerSettingsReady({
  snapshot,
  operation,
  onRefresh,
  onCreateBoard,
  onCreateTag,
  onMergeBoard,
  onSetBoardRoles,
}: Readonly<{
  snapshot: ForumOwnerSnapshot;
  operation: string | null;
  onRefresh: () => void;
  onCreateBoard: (
    displayName: string,
    description: string,
    sortOrder: number,
  ) => Promise<boolean>;
  onCreateTag: (label: string) => Promise<boolean>;
  onMergeBoard: (
    sourceBoardId: string,
    targetBoardId: string,
  ) => Promise<boolean>;
  onSetBoardRoles: (
    boardId: string,
    allowedRoleIds: ReadonlyArray<string>,
  ) => Promise<boolean>;
}>) {
  const [displayName, setDisplayName] = useState("");
  const [description, setDescription] = useState("");
  const [tagLabel, setTagLabel] = useState("");
  const [sortOrder, setSortOrder] = useState(10);
  const [sourceBoardId, setSourceBoardId] = useState("");
  const [targetBoardId, setTargetBoardId] = useState("");
  const [mergeConfirmed, setMergeConfirmed] = useState(false);
  const visibleBoards = useMemo(
    () => snapshot.boards.filter((board) => board.state === "visible"),
    [snapshot.boards],
  );
  const splitState = snapshot.service_enabled !== snapshot.content_enabled;
  const busy = operation !== null;

  useEffect(() => {
    const highest = visibleBoards.reduce(
      (value, board) => Math.max(value, board.sort_order),
      0,
    );
    setSortOrder(highest + 10);
    setSourceBoardId((current) =>
      visibleBoards.some((board) => board.board_id === current)
        ? current
        : (visibleBoards[0]?.board_id ?? ""),
    );
    setTargetBoardId((current) =>
      visibleBoards.some((board) => board.board_id === current)
        ? current
        : (visibleBoards[1]?.board_id ?? ""),
    );
  }, [visibleBoards]);

  async function submitBoard(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const name = displayName.trim();
    const details = description.trim();
    if (
      busy ||
      name.length === 0 ||
      details.length === 0 ||
      !Number.isSafeInteger(sortOrder)
    ) {
      return;
    }
    if (await onCreateBoard(name, details, sortOrder)) {
      setDisplayName("");
      setDescription("");
    }
  }

  async function submitTag(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const label = tagLabel.trim();
    if (busy || label.length === 0 || label.length > 32) return;
    if (await onCreateTag(label)) setTagLabel("");
  }

  async function submitMerge(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (
      busy ||
      !mergeConfirmed ||
      sourceBoardId.length === 0 ||
      targetBoardId.length === 0 ||
      sourceBoardId === targetBoardId
    ) {
      return;
    }
    if (await onMergeBoard(sourceBoardId, targetBoardId)) {
      setMergeConfirmed(false);
    }
  }

  return (
    <div className="forum-owner-settings__ready">
      <header className="forum-owner-settings__heading">
        <div>
          <h2>版块与访问范围</h2>
          <p>论坛总开关与入口角色统一在服务器管理的内容页面控制。</p>
        </div>
        <button
          type="button"
          aria-label="刷新论坛管理状态"
          title="刷新"
          disabled={busy}
          onClick={onRefresh}
          {...effectAttributes("press_feedback")}
        >
          <RefreshCw size={16} aria-hidden="true" />
        </button>
      </header>

      {splitState ? (
        <p className="forum-owner-settings__warning" role="alert">
          <AlertTriangle size={16} aria-hidden="true" />
          论坛服务与工作区入口状态不一致，请在服务器管理的内容页面重新切换论坛开关。
        </p>
      ) : null}

      <ul className="forum-owner-settings__boards" aria-label="论坛版块">
        {visibleBoards.map((board) => (
          <li key={board.board_id}>
            <span className="forum-owner-settings__order">
              {board.sort_order}
            </span>
            <span>
              <strong>{board.display_name}</strong>
              <small>{board.description}</small>
            </span>
            <fieldset className="forum-owner-settings__roles">
              <legend>可见角色</legend>
              {snapshot.roles.map((role) => {
                const checked = board.allowed_role_ids.includes(role.role_id);
                return (
                  <label key={role.role_id}>
                    <input
                      type="checkbox"
                      checked={checked}
                      disabled={
                        busy || (checked && board.allowed_role_ids.length === 1)
                      }
                      onChange={(event) => {
                        const next = event.currentTarget.checked
                          ? [...board.allowed_role_ids, role.role_id].sort()
                          : board.allowed_role_ids.filter(
                              (roleId) => roleId !== role.role_id,
                            );
                        if (next.length > 0) {
                          void onSetBoardRoles(board.board_id, next);
                        }
                      }}
                    />
                    <span>{role.display_name}</span>
                  </label>
                );
              })}
            </fieldset>
          </li>
        ))}
        {visibleBoards.length === 0 ? (
          <li className="forum-owner-settings__empty">当前没有可用版块</li>
        ) : null}
      </ul>

      <form className="forum-owner-settings__board-form" onSubmit={submitBoard}>
        <header>
          <FolderPlus size={17} aria-hidden="true" />
          <strong>新建版块</strong>
        </header>
        <label>
          <span>版块名称</span>
          <input
            value={displayName}
            maxLength={80}
            required
            disabled={busy}
            onChange={(event) => setDisplayName(event.currentTarget.value)}
          />
        </label>
        <label>
          <span>版块说明</span>
          <input
            value={description}
            maxLength={512}
            required
            disabled={busy}
            onChange={(event) => setDescription(event.currentTarget.value)}
          />
        </label>
        <label>
          <span>排序</span>
          <input
            type="number"
            value={sortOrder}
            min={-2_147_483_648}
            max={2_147_483_647}
            required
            disabled={busy}
            onChange={(event) =>
              setSortOrder(event.currentTarget.valueAsNumber)
            }
          />
        </label>
        <button
          type="submit"
          disabled={
            busy ||
            displayName.trim() === "" ||
            description.trim() === "" ||
            !Number.isSafeInteger(sortOrder)
          }
          {...effectAttributes("press_feedback")}
        >
          新建版块
        </button>
      </form>

      <form className="forum-owner-settings__tag-form" onSubmit={submitTag}>
        <header>
          <Tags size={17} aria-hidden="true" />
          <span>
            <strong>主题标签</strong>
            <small>
              由服务器主人维护，成员发帖时可从这里创建的标签中选择。
            </small>
          </span>
        </header>
        <ul aria-label="可用主题标签">
          {snapshot.tags.map((tag) => (
            <li key={tag.tag_id}>#{tag.label}</li>
          ))}
          {snapshot.tags.length === 0 ? <li>尚未创建标签</li> : null}
        </ul>
        <label>
          <span>标签名称</span>
          <input
            value={tagLabel}
            maxLength={32}
            disabled={busy}
            onChange={(event) => setTagLabel(event.currentTarget.value)}
          />
        </label>
        <button
          type="submit"
          disabled={busy || tagLabel.trim() === ""}
          {...effectAttributes("press_feedback")}
        >
          创建标签
        </button>
      </form>

      <form className="forum-owner-settings__merge-form" onSubmit={submitMerge}>
        <header>
          <Merge size={17} aria-hidden="true" />
          <span>
            <strong>合并版块</strong>
            <small>合并后，主题会移到目标版块，原版块不再显示。</small>
          </span>
        </header>
        <label>
          <span>来源版块</span>
          <select
            value={sourceBoardId}
            disabled={busy || visibleBoards.length < 2}
            onChange={(event) => {
              setSourceBoardId(event.currentTarget.value);
              setMergeConfirmed(false);
            }}
          >
            {visibleBoards.map((board) => (
              <option key={board.board_id} value={board.board_id}>
                {board.display_name}
              </option>
            ))}
          </select>
        </label>
        <label>
          <span>目标版块</span>
          <select
            value={targetBoardId}
            disabled={busy || visibleBoards.length < 2}
            onChange={(event) => {
              setTargetBoardId(event.currentTarget.value);
              setMergeConfirmed(false);
            }}
          >
            {visibleBoards.map((board) => (
              <option key={board.board_id} value={board.board_id}>
                {board.display_name}
              </option>
            ))}
          </select>
        </label>
        <label className="forum-owner-settings__merge-confirmation">
          <input
            type="checkbox"
            checked={mergeConfirmed}
            disabled={
              busy ||
              visibleBoards.length < 2 ||
              sourceBoardId === targetBoardId
            }
            onChange={(event) => setMergeConfirmed(event.currentTarget.checked)}
          />
          <span>确认合并所选版块</span>
        </label>
        <button
          type="submit"
          disabled={
            busy ||
            !mergeConfirmed ||
            visibleBoards.length < 2 ||
            sourceBoardId === targetBoardId
          }
          {...effectAttributes("press_feedback")}
        >
          合并版块
        </button>
      </form>
    </div>
  );
}
