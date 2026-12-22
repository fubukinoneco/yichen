import { useCallback, useEffect, useMemo, useState, useSyncExternalStore } from "react";
import { Eye, RefreshCw, Trash2, Undo2 } from "lucide-react";
import { WorldRoomCore } from "../../../yichen-desktop-ui/src/modules/pixel-room/world-room-core.js";
import type { WorldRoomActorPresence, WorldRoomHostPorts } from "../../../yichen-desktop-ui/src/modules/pixel-room/world-ports.js";
import { errorText, type Selection } from "./native.js";
import { selectionKey } from "./session-mutations.js";
import { SessionPixelRoomViews, type PixelViewLease } from "./pixel-view-sessions.js";

export function PixelRoomView({ selection, owner }: { selection: Selection; owner: SessionPixelRoomViews }) {
  const [inspect, setInspect] = useState(false);
  return <PixelRoomScene key={`${selectionKey(selection)}:${inspect}`} selection={selection} owner={owner}
    inspect={inspect} toggleInspect={() => setInspect(!inspect)} />;
}

function PixelRoomScene({ selection, owner, inspect, toggleInspect }: {
  selection: Selection; owner: SessionPixelRoomViews; inspect: boolean; toggleInspect: () => void;
}) {
  const [lease, setLease] = useState<PixelViewLease>();
  const [error, setError] = useState<string>();
  const [restored, setRestored] = useState(0);
  const [actors, setActors] = useState<ReadonlyArray<WorldRoomActorPresence>>([]);
  useEffect(() => {
    const controller = new AbortController();
    let current: PixelViewLease | undefined;
    void owner.open(selection, inspect ? "current-room" : "primary-room", controller.signal,
      inspect ? "inspect" : "edit").then((opened) => {
      if (controller.signal.aborted) { opened.detach(); return; }
      current = opened; setLease(opened);
    }).catch((error) => { if (!controller.signal.aborted) setError(errorText(error)); });
    return () => { controller.abort(); current?.detach(); };
  }, [selection.scope_epoch, selection.workspace_id, selection.source_revision, owner, inspect]);
  const subscribe = useCallback((listener: () => void) => lease?.subscribe(listener) ?? (() => {}), [lease]);
  const snapshot = useCallback(() => lease?.snapshot() ?? null, [lease]);
  const state = useSyncExternalStore(subscribe, snapshot, snapshot);
  const activityReader = useCallback(async (signal: AbortSignal) => {
    if (!lease) return null;
    const result = await lease.runtime.readPresence(signal);
    signal.throwIfAborted();
    setActors(result.actors);
    return result.activity;
  }, [lease]);
  const host = useMemo<WorldRoomHostPorts | undefined>(() => lease && state ? {
    mode: "server", ownerId: lease.runtime.ownerId, workspaceId: selection.workspace_id,
    viewerActorId: `member:${lease.runtime.member!.memberId}`, member: lease.runtime.member!,
    persistence: lease.persistence, readOnlyLayout: inspect || state.status !== "ready" || !lease.persistence.saveShared, activityReader,
    actorPresences: actors, beichenProjectionSuppressed: true,
    ...(inspect ? {} : { updatePresence: (input, signal) => lease.runtime.updatePresence({ ...input, actorKind: "member" }, signal) }),
  } : undefined, [lease, state, selection.workspace_id, inspect, activityReader, actors]);
  const retry = async () => {
    if (!lease) return;
    setError(undefined);
    try { await lease.retryOriginal(AbortSignal.timeout(120_000)); setRestored((value) => value + 1); }
    catch (error) { setError(errorText(error)); }
  };
  const discardConflict = async () => {
    if (!lease || inspect || lease.snapshot()?.status !== "conflict") return;
    if (!window.confirm("放弃未保存的房间草稿，并从当前发布的房间重新开始？已保存的内容不会被撤回。")) return;
    setError(undefined);
    try { await lease.discardConflict(AbortSignal.timeout(30_000)); }
    catch {
      // The attached lease keeps the original draft and exposes the reload error.
    }
  };
  return <div className="pixel-workspace">
    <div className="command-row pixel-view-commands">
      <button type="button" onClick={toggleInspect} disabled={state?.status === "saving" || state?.status === "reloading"}>
        {inspect ? <Undo2 size={15} /> : <Eye size={15} />}{inspect ? "返回草稿" : "查看当前房间"}
      </button>
      {state?.status === "unknown" && <button type="button" onClick={() => void retry()}><RefreshCw size={15} />重试原保存</button>}
      {!inspect && state?.status === "conflict" && <button type="button" title="放弃草稿并重新编辑"
        aria-label="放弃草稿并重新编辑" onClick={() => void discardConflict()}><Trash2 size={15} aria-hidden="true" /></button>}
    </div>
    {state?.error && <p className="app-error" role="status">{state.error}</p>}
    {state?.status === "saving" && <p role="status">正在保存房间</p>}
    {state?.status === "reloading" && <p role="status">正在重新读取房间</p>}
    {error && <p className="app-error" role="alert">{error}</p>}
    {lease && host && state ? <WorldRoomCore key={`${state.editorGeneration}:${restored}`} personId={host.ownerId}
      preferenceId={`client:${selection.workspace_id}:${host.member.memberId}`}
      userDisplayName={lease.runtime.memberDisplayName} host={host} assetPort={lease.assets}
      presentationPorts={{ session: lease.composition }} />
      : !error && <p role="status">正在读取来源房间</p>}
  </div>;
}
