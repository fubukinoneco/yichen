import { Archive, Plus, RefreshCw, RotateCcw, Save, Trash2, X } from "lucide-react";
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import type { PlanningItem, PlanningTaskProgress } from "../../../../../.tmp/yichen-contracts/index.js";
import { createPlanningMutationId, type PlanningReadonly, type PlanningRuntimePort } from "./api.js";
import { createPlanningDraft, planningDraftFromItem, type PlanningDraft } from "./draft.js";
import { planningErrorMessage } from "./errors.js";
import type { PlanningEditorTarget } from "./planning-editor.js";
import { preparePlanningItemAction, preparePlanningSubmission } from "./submission.js";
import { usePlanningQuery } from "./use-planning-query.js";
import { PlanningResourceMutationFeedback, usePlanningResourceMutation } from "./use-resource-mutation.js";

type NodeState = Readonly<{ dirty: boolean; busy: boolean; uncertain: boolean }>;
type NewNode = Readonly<{ key: string; parentId: string }>;
type Item = PlanningReadonly<PlanningItem>;
export type PlanningTaskTreeRow = Readonly<{ key: string; item: Item | undefined; parentId: string | null; depth: number; visible: boolean }>;

export function planningTaskChildren(items: ReadonlyArray<Item>): ReadonlyMap<string | null, ReadonlyArray<Item>> {
  const children = new Map<string | null, Item[]>();
  for (const item of items) {
    const siblings = children.get(item.parent_task_id) ?? [];
    siblings.push(item);
    children.set(item.parent_task_id, siblings);
  }
  return children;
}

export function planningTaskTreeRows(items: ReadonlyArray<Item>, rootId: string | null, isExpanded: (id: string) => boolean, newNodes: ReadonlyArray<NewNode> = []): ReadonlyArray<PlanningTaskTreeRow> {
  const children = planningTaskChildren(items);
  const drafts = new Map<string, NewNode[]>();
  for (const node of newNodes) { const list = drafts.get(node.parentId) ?? []; list.push(node); drafts.set(node.parentId, list); }
  const root = items.find(item => item.item_id === rootId);
  const stack: PlanningTaskTreeRow[] = root === undefined
    ? (drafts.get("") ?? []).map(node => ({ key: node.key, item: undefined, parentId: null, depth: 0, visible: true })).reverse()
    : [{ key: root.item_id, item: root, parentId: null, depth: 0, visible: true }];
  const rows: PlanningTaskTreeRow[] = [];
  // Domain depth is unbounded. Iterative preorder preserves parent structure without a recursive JS/DOM stack.
  while (stack.length > 0) {
    const row = stack.pop()!; rows.push(row);
    if (row.item === undefined) continue;
    const parentId = row.item.item_id;
    const visible = row.visible && isExpanded(parentId);
    const next: PlanningTaskTreeRow[] = [
      ...(children.get(parentId) ?? []).map(item => ({ key: item.item_id, item, parentId, depth: row.depth + 1, visible })),
      ...(drafts.get(parentId) ?? []).map(node => ({ key: node.key, item: undefined, parentId, depth: row.depth + 1, visible })),
    ];
    for (let index = next.length - 1; index >= 0; index -= 1) stack.push(next[index]!);
  }
  return rows;
}

export function PlanningTaskTreeEditor({ runtime, target, date, timeZone, onClose,
  navigationRequested = false, onNavigationConfirmed, onNavigationCancelled }: Readonly<{
  runtime: PlanningRuntimePort; target: PlanningEditorTarget; date: string; timeZone: string;
  onClose: () => void; navigationRequested?: boolean; onNavigationConfirmed?: () => void; onNavigationCancelled?: () => void;
}>) {
  const initialId = "itemId" in target ? target.itemId : target.parentTaskId;
  const [taskId, setTaskId] = useState(initialId ?? null);
  const [newNodes, setNewNodes] = useState<ReadonlyArray<NewNode>>(() => "itemId" in target ? [] :
    [{ key: "new-root", parentId: target.parentTaskId ?? "" }]);
  const [states, setStates] = useState<ReadonlyMap<string, NodeState>>(new Map());
  const [expanded, setExpanded] = useState<ReadonlyMap<string, boolean>>(new Map());
  const [confirm, setConfirm] = useState<"close" | "navigate" | null>(null);
  const dialog = useRef<HTMLDialogElement>(null);
  const query = usePlanningQuery(runtime, `task-tree:${taskId ?? "new"}`,
    () => runtime.taskTreeGet({ task_id: taskId ?? "" }), taskId !== null);
  const items = query.data?.items ?? [];
  const itemIndex = useMemo(() => new Map(items.map(item => [item.item_id, item])), [items]);
  const progress = new Map(query.data?.task_progress.map(value => [value.task_id, value]) ?? []);
  const root = items.find(item => item.item_id === query.data?.root_task_id);
  const ancestors = new Set<string>();
  let ancestor = initialId === undefined ? undefined : itemIndex.get(initialId);
  while (ancestor !== undefined && !ancestors.has(ancestor.item_id)) {
    ancestors.add(ancestor.item_id);
    ancestor = ancestor.parent_task_id === null ? undefined : itemIndex.get(ancestor.parent_task_id);
  }
  const busy = Array.from(states.values()).some(state => state.busy);
  const unsafe = Array.from(states.values()).some(state => state.dirty || state.uncertain);
  const updateState = useCallback((key: string, value: NodeState | null) => setStates(previous => {
    const prior = previous.get(key);
    if (value !== null && prior?.dirty === value.dirty && prior.busy === value.busy && prior.uncertain === value.uncertain) return previous;
    const next = new Map(previous);
    if (value === null) next.delete(key); else next.set(key, value);
    return next;
  }), []);
  useLayoutEffect(() => {
    const node = dialog.current;
    if (node !== null && !node.open) node.showModal();
    return () => node?.close();
  }, []);
  useEffect(() => {
    if (!navigationRequested || busy) return;
    if (unsafe) setConfirm("navigate"); else onNavigationConfirmed?.();
  }, [navigationRequested, busy, unsafe, onNavigationConfirmed]);
  const close = () => { if (!busy) { if (unsafe) setConfirm("close"); else onClose(); } };
  const add = (parentId: string) => setNewNodes(previous => [...previous, { key: createPlanningMutationId(), parentId }]);
  const saved = (key: string, item: Item) => {
    setNewNodes(previous => previous.filter(node => node.key !== key));
    updateState(key, null);
    if (taskId === null) setTaskId(item.item_id); else query.refresh();
  };
  const isExpanded = (id: string) => expanded.get(id) ?? (id === root?.item_id || ancestors.has(id));
  const rows = planningTaskTreeRows(items, root?.item_id ?? null, isExpanded, newNodes);
  const updateExpanded = (key: string, value: boolean) => setExpanded(previous => previous.get(key) === value ? previous : new Map(previous).set(key, value));
  return <dialog ref={dialog} className="planning-editor planning-task-tree-dialog" aria-label="任务树编辑"
    onCancel={event => { event.preventDefault(); close(); }}>
    <header className="planning-editor-header"><h2>{root?.title ?? (taskId === null ? "新建任务" : "任务详情")}</h2>
      <button type="button" className="planning-icon-button" aria-label="关闭任务详情" title="关闭" disabled={busy} onClick={close}><X size={18} /></button></header>
    <div className="planning-task-tree-body">
      {query.error !== null ? <p className="planning-error" role="alert">{planningErrorMessage(query.error)} <button type="button"
        className="planning-text-button" disabled={query.pending} onClick={query.refresh}><RefreshCw size={14} />重试</button></p> : null}
      {taskId !== null && query.data === null && query.error === null ? <p className="planning-muted" role="status">正在读取完整任务树</p> : null}
      <ul className="planning-task-editor-tree" role="tree" aria-label="完整任务层级">
        {rows.map(row => <TaskNode key={row.key} runtime={runtime} nodeKey={row.key} date={date} timeZone={timeZone}
          depth={row.depth} visible={row.visible} parentTitle={row.parentId === null ? "" : itemIndex.get(row.parentId)?.title ?? ""}
          initiallyOpen={row.item === undefined || isExpanded(row.key)} onExpanded={updateExpanded} onState={updateState}
          {...(row.item === undefined ? {
            parentId: row.parentId ?? "", onSaved: (value: Item) => saved(row.key, value),
            ...(row.parentId === null ? {} : { onCancel: () => { setNewNodes(previous => previous.filter(value => value.key !== row.key)); updateState(row.key, null); } }),
          } : { item: row.item, progress: progress.get(row.item.item_id), onSaved: () => query.refresh(),
            onDeleted: () => row.item?.item_id === query.data?.root_task_id ? onClose() : query.refresh(), onAdd: () => add(row.item!.item_id),
          })} />)}
      </ul>
      {confirm !== null ? <div className="planning-confirm" role="alert"><p>仍有未保存或未确认的任务修改，确定离开？</p><div className="planning-actions">
        <button type="button" className="planning-button" onClick={() => { if (confirm === "navigate") onNavigationCancelled?.(); setConfirm(null); }}>取消</button>
        <button type="button" className="planning-button" onClick={() => confirm === "navigate" ? onNavigationConfirmed?.() : onClose()}>确认离开</button>
      </div></div> : null}
    </div>
  </dialog>;
}

function TaskNode({ runtime, nodeKey, item, parentId = "", progress, date, timeZone, initiallyOpen = false,
  depth, visible, parentTitle, onExpanded, onState, onSaved, onDeleted, onAdd, onCancel }: Readonly<{
  runtime: PlanningRuntimePort; nodeKey: string; item?: Item; parentId?: string; progress?: PlanningReadonly<PlanningTaskProgress> | undefined;
  date: string; timeZone: string; initiallyOpen?: boolean; depth: number; visible: boolean; parentTitle: string;
  onExpanded: (key: string, value: boolean) => void;
  onState: (key: string, state: NodeState | null) => void; onSaved: (item: Item) => void;
  onDeleted?: () => void; onAdd?: () => void; onCancel?: () => void;
}>) {
  const initial = () => item === undefined ? { ...createPlanningDraft("task", date, timeZone), parentTaskId: parentId } : planningDraftFromItem(item, date, timeZone);
  const [original, setOriginal] = useState(item ?? null);
  const [baseline, setBaseline] = useState(initial);
  const [draft, setDraft] = useState<PlanningDraft>(initial);
  const [open, setOpen] = useState(initiallyOpen);
  const [confirm, setConfirm] = useState<"archive" | "delete" | "reload" | null>(null);
  const [error, setError] = useState<unknown>(null);
  const mutation = usePlanningResourceMutation(runtime);
  const preparing = useRef(false);
  const dirty = JSON.stringify(draft) !== JSON.stringify(baseline);
  const archived = item?.effectively_archived ?? original?.effectively_archived ?? false;
  const newer = item !== undefined && original !== null && item.revision > original.revision;
  useEffect(() => { onState(nodeKey, { dirty, busy: mutation.busy, uncertain: mutation.uncertain }); }, [dirty, mutation.busy, mutation.uncertain, nodeKey, onState]);
  useEffect(() => () => onState(nodeKey, null), [nodeKey, onState]);
  useEffect(() => {
    if (item === undefined || dirty || mutation.frozen || original?.revision === item.revision && original.effectively_archived === item.effectively_archived && original.task_has_children === item.task_has_children) return;
    setOriginal(item); const value = planningDraftFromItem(item, date, timeZone); setBaseline(value); setDraft(value);
  }, [item, dirty, mutation.frozen, original?.revision, date, timeZone]);
  const change = <Key extends keyof PlanningDraft>(key: Key, value: PlanningDraft[Key]) => {
    setDraft(previous => ({ ...previous, [key]: value })); setError(null); mutation.clearError();
  };
  const perform = async (action: "save" | "complete" | "reopen" | "archive" | "restore" | "delete") => {
    if (preparing.current || mutation.frozen) return;
    preparing.current = true; setError(null);
    try {
      const submission = action === "save" ? await preparePlanningSubmission(runtime, draft, original) :
        original === null ? null : preparePlanningItemAction(runtime, original, action);
      if (submission === null) return;
      await mutation.execute({ mutationId: submission.mutationId, operation: submission.action, label: "修改任务",
        send: submission.send, lookup: () => runtime.operationGet({ mutation_id: submission.mutationId }) }, receipt => {
        const committed = receipt as PlanningReadonly<import("../../../../../.tmp/yichen-contracts/index.js").PlanningMutationResult["receipt"]>;
        if (action === "delete") { onDeleted?.(); return; }
        const value = planningDraftFromItem(committed.item, date, timeZone);
        setOriginal(committed.item); setBaseline(value); setDraft(value); setConfirm(null); onSaved(committed.item);
      });
    } catch (failure) { setError(failure); } finally { preparing.current = false; }
  };
  const percent = progress === undefined || progress.total_leaf_tasks === 0 ? 0 : Math.round(100 * progress.completed_leaf_tasks / progress.total_leaf_tasks);
  const reload = () => {
    if (item === undefined) return;
    setOriginal(item); const value = planningDraftFromItem(item, date, timeZone); setDraft(value); setBaseline(value); setConfirm(null);
  };
  return <li className={`planning-task-editor-node${archived ? " is-archived" : ""}`} role="treeitem" aria-level={depth + 1} aria-expanded={open}
    hidden={!visible} style={{ paddingInlineStart: Math.min(depth, 8) * 12 }}>
    <details open={open} onToggle={event => { setOpen(event.currentTarget.open); onExpanded(nodeKey, event.currentTarget.open); }}>
      <summary><strong>{draft.title || "新任务"}</strong>{original !== null ? <span>{archived ? "已归档" : `${percent}%`}</span> : null}{depth > 8 ? <small className="planning-task-deep-parent">父任务：{parentTitle}</small> : null}</summary>
      {open ? <form className="planning-task-node-fields" onSubmit={event => { event.preventDefault(); void perform("save"); }}>
        <fieldset className="planning-fields" disabled={mutation.frozen || archived}>
          <label className="planning-field">标题<input required maxLength={1024} value={draft.title} onChange={event => change("title", event.currentTarget.value)} /></label>
          <label className="planning-field">任务内容<textarea aria-label="任务内容" rows={3} maxLength={16384} value={draft.body} onChange={event => change("body", event.currentTarget.value)} /></label>
          <label className="planning-field">备注<textarea aria-label="任务备注" rows={2} maxLength={16384} value={draft.notes} onChange={event => change("notes", event.currentTarget.value)} /></label>
          <label className="planning-field">预期截止日期<input aria-label="预期截止日期" type="date" value={draft.taskDate} onChange={event => change("taskDate", event.currentTarget.value)} /></label>
        </fieldset>
        {newer ? <p className="planning-notice">此任务有新版本，当前输入未被覆盖。<button type="button" className="planning-text-button" disabled={mutation.frozen}
          onClick={() => dirty ? setConfirm("reload") : reload()}>读取最新版本</button></p> : null}
        {error !== null ? <p className="planning-error" role="alert">{planningErrorMessage(error)}</p> : null}
        <PlanningResourceMutationFeedback state={mutation} />
        <div className="planning-actions">
          {!archived ? <button type="submit" className="planning-button planning-button--primary" disabled={mutation.frozen || draft.title.trim() === ""}><Save size={14} />保存</button> :
            original?.archived_at_unix_ms != null ? <button type="button" className="planning-button" disabled={mutation.frozen} onClick={() => void perform("restore")}><RotateCcw size={14} />恢复</button> : null}
          {!archived && original !== null && !original.task_has_children ? <label className="planning-check-field"><input type="checkbox" checked={original.task_status === "completed"}
            disabled={mutation.frozen || dirty} onChange={event => void perform(event.currentTarget.checked ? "complete" : "reopen")} />完成</label> : null}
          {!archived && original !== null ? <><button type="button" className="planning-button" disabled={mutation.frozen} onClick={onAdd}><Plus size={14} />子任务</button>
            <button type="button" className="planning-icon-button" aria-label="归档任务" title="归档" disabled={mutation.frozen || dirty} onClick={() => setConfirm("archive")}><Archive size={15} /></button></> : null}
          {archived && original !== null ? <button type="button" className="planning-icon-button" aria-label="删除归档任务" title="删除整支归档任务" disabled={mutation.frozen} onClick={() => setConfirm("delete")}><Trash2 size={15} /></button> : null}
          {onCancel !== undefined ? <button type="button" className="planning-button" disabled={mutation.frozen} onClick={onCancel}>取消新子任务</button> : null}
        </div>
        {confirm !== null ? <div className="planning-confirm" role="alert"><p>{confirm === "reload" ? "放弃此任务的未保存修改并读取最新版本？" : confirm === "delete" ? "永久删除此归档任务及其子任务？" : "归档此任务及其子任务？"}</p>
          <button type="button" className="planning-button" disabled={mutation.frozen} onClick={() => setConfirm(null)}>取消</button>
          <button type="button" className="planning-button" disabled={mutation.frozen} onClick={() => confirm === "reload" ? reload() : void perform(confirm)}>确认</button></div> : null}
      </form> : null}
    </details>
  </li>;
}
