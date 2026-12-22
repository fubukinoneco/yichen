import { ChevronDown, ChevronUp, Download, RefreshCw, Square, Upload } from "lucide-react";
import { useCallback, useEffect, useId, useRef, useState, type ReactNode } from "react";

import type {
  JobControlAction, JobRecord, TransferTaskStatus, WorkspacePageDeclaration, WorkspaceTransferTaskView, WorkspaceListResult, ServerControlSnapshot,
} from "../../../../../.tmp/yichen-contracts/index.js";
import { effectAttributes } from "../../design/effects.js";
import { jobRuntime } from "../../platform/job-runtime.js";
import { workspaceTransferRuntime, type WorkspaceTransferRuntimePort } from "../../platform/workspace-transfer-runtime.js";
import { JobRows } from "../jobs/job-center-view.js";
import { byteSize, cancelDownloadAndReadOriginal, legacyTransferJobs, replaceTask, transferCenterSources, transferErrorText,
  transferIdentityKey, transferIsActive, transferName, transferStateLabels, type TransferCenterSourceChoice } from "./transfer-center-model.js";
import type { ServerControlRuntimePort } from "../../platform/server-control-runtime.js";
import { sameTransferIdentity } from "../../platform/workspace-transfer-runtime.js";
import { mergeTransferPage } from "../../platform/transfer-projection.js";
import "./transfer-center.css";

const PAGE_SIZE = 50;

export function TransferCenterView({ workspace, personId, personalWorkspaceId, workspaces, serverControlRuntime, runtimeScope = "default" }: Readonly<{
  workspace: WorkspacePageDeclaration;
  personId: string | null;
  personalWorkspaceId?: string | null | undefined;
  workspaces?: WorkspaceListResult | undefined;
  serverControlRuntime?: ServerControlRuntimePort | undefined;
  runtimeScope?: string | undefined;
}>) {
  return <TransferCenterNavigation key={`${runtimeScope}:${personId ?? "locked"}:${personalWorkspaceId ?? ""}`}
    workspace={workspace} personId={personId} personalWorkspaceId={personalWorkspaceId ?? (workspace.kind === "local_personal" ? workspace.workspace_id : null)}
    workspaces={workspaces} serverControlRuntime={serverControlRuntime} />;
}

function TransferCenterNavigation({ workspace, personId, personalWorkspaceId, workspaces, serverControlRuntime }: Readonly<{
  workspace: WorkspacePageDeclaration;
  personId: string | null;
  personalWorkspaceId: string | null;
  workspaces?: WorkspaceListResult | undefined;
  serverControlRuntime?: ServerControlRuntimePort | undefined;
}>) {
  const [host, setHost] = useState<ServerControlSnapshot | null>(null);
  const [sourceKey, setSourceKey] = useState(`canonical:${workspace.workspace_id}`);
  const sourceId = useId();
  useEffect(() => {
    let active = true;
    setHost(null);
    if (personId !== null && serverControlRuntime !== undefined) {
      void serverControlRuntime.snapshot().then(snapshot => { if (active) setHost(snapshot); }).catch(() => {});
    }
    return () => { active = false; };
  }, [personId, serverControlRuntime]);
  const sources = personId === null ? [] : transferCenterSources(workspace, personalWorkspaceId, workspaces, host);
  const selected = sources.find(source => source.key === sourceKey) ?? null;
  const lastSelected = useRef<TransferCenterSourceChoice | null>(null);
  if (selected !== null) lastSelected.current = selected;
  const unavailableLabel = lastSelected.current?.key === sourceKey ? lastSelected.current.display_name : workspace.display_name;
  const selector = <label className="transfer-center__selector" htmlFor={sourceId}>来源<select id={sourceId}
    disabled={personId === null} value={personId === null ? "" : sourceKey} onChange={event => setSourceKey(event.currentTarget.value)}>
    {personId === null ? <option value="">未认证</option> : selected === null ? <option value={sourceKey} disabled>{unavailableLabel} · 当前不可用</option> : null}
    {sources.map(source => <option key={source.key} value={source.key}>{source.display_name}</option>)}
  </select></label>;
  if (personId !== null && selected === null) return <section className="transfer-center">
    <header className="transfer-center__header"><div><h1>上传与下载</h1>{selector}</div></header>
    <p className="transfer-center__empty" role="status">当前传输来源不可用，请重新连接该来源，或手动选择其他来源。</p>
  </section>;
  return selected?.legacy ? <LegacyTransferCenterSource key={`${personId}:legacy`} personId={personId} sourceSelector={selector} /> :
    <TransferCenterSource key={`${personId}:${selected?.key ?? "locked"}`} workspace={selected ?? workspace}
      personId={personId} runtime={workspaceTransferRuntime} sourceSelector={selector} />;
}

export function TransferCenterSource({ workspace, personId, runtime, sourceSelector }: Readonly<{
  workspace: Pick<WorkspacePageDeclaration, "workspace_id" | "display_name" | "kind"> | TransferCenterSourceChoice;
  personId: string | null;
  runtime: WorkspaceTransferRuntimePort;
  sourceSelector?: ReactNode;
}>) {
  const [tasks, setTasks] = useState<ReadonlyArray<TransferTaskStatus>>([]);
  const [loading, setLoading] = useState(false);
  const [nextSequence, setNextSequence] = useState<number | null>(null);
  const [listError, setListError] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [busyTask, setBusyTask] = useState<string | null>(null);
  const [detail, setDetail] = useState<WorkspaceTransferTaskView | null>(null);
  const source = useRef<{ list: symbol | null; action: symbol | null; firstPageOnly: boolean } | null>(null);
  const titleId = useId();
  const readable = personId !== null;

  const load = useCallback(async (after = 0, manual = true) => {
    const active = source.current;
    if (personId === null || active === null || active.list !== null) return;
    const ticket = Symbol("transfer list");
    active.list = ticket;
    const current = () => source.current === active && active.list === ticket;
    setLoading(true);
    try {
      const page = await runtime.queue({ workspace_id: workspace.workspace_id, after_sequence: after, limit: PAGE_SIZE });
      if (!current()) return;
      setTasks((rows) => mergeTransferPage(rows, page.tasks, after !== 0));
      setNextSequence(page.next_sequence);
      if (manual) active.firstPageOnly = after === 0;
      setListError(null);
    } catch (cause) {
      if (current()) setListError(transferErrorText(cause));
    } finally {
      if (current()) { active.list = null; setLoading(false); }
    }
  }, [personId, runtime, workspace.workspace_id]);

  useEffect(() => {
    const active = { list: null, action: null, firstPageOnly: true };
    source.current = active;
    setTasks([]); setDetail(null); setBusyTask(null); setListError(null); setActionError(null); setNextSequence(null); setLoading(false);
    void load();
    return () => { if (source.current === active) source.current = null; };
  }, [load]);

  useEffect(() => {
    if (!readable || !tasks.some(transferIsActive)) return;
    const timer = window.setInterval(() => {
      if (source.current?.firstPageOnly && document.visibilityState !== "hidden") void load(0, false);
    }, 2500);
    return () => window.clearInterval(timer);
  }, [load, readable, tasks]);

  async function taskAction(task: TransferTaskStatus, cancel: boolean) {
    const active = source.current;
    if (!readable || active === null || active.action !== null || task.identity.source_id !== workspace.workspace_id) return;
    const ticket = Symbol("transfer action");
    active.action = ticket;
    const current = () => source.current === active && active.action === ticket;
    setBusyTask(transferIdentityKey(task));
    setActionError(null);
    const request = { workspace_id: workspace.workspace_id, identity: task.identity };
    try {
      const { view, error } = cancel ? await cancelDownloadAndReadOriginal(runtime, { ...request, expected_revision: task.revision })
        : { view: await runtime.query(request), error: null };
      if (!current()) return;
      setTasks((rows) => replaceTask(rows, view.task));
      setDetail(cancel ? null : view);
      if (cancel && (error !== null || view.task.state !== "cancelled"))
        setActionError(transferErrorText(error, "取消结果尚未确认，请读取原任务。"));
    } catch (cause) {
      if (current()) setActionError(transferErrorText(cause, cancel ? "取消结果尚未确认，请读取原任务。" : undefined));
    } finally {
      if (current()) { active.action = null; setBusyTask(null); }
    }
  }

  const showOwner = tasks.some((task) => task.owner !== null);
  return <section className="transfer-center" aria-labelledby={titleId}>
    <header className="transfer-center__header">
      <div><h1 id={titleId}>上传与下载</h1>{sourceSelector ?? <span className="transfer-center__source">{workspace.display_name}</span>}</div>
      <button type="button" aria-label="刷新传输" title="刷新传输" disabled={loading}
        onClick={() => { void load(); }} {...effectAttributes("press_feedback")}>
        <RefreshCw size={17} aria-hidden="true" />
      </button>
    </header>
      {listError ? <p className="surface-error" role="alert">{listError}</p> : null}
      {actionError ? <p className="surface-error" role="alert">{actionError}</p> : null}
      {personId === null ? <p className="transfer-center__empty">请先完成本机身份认证。</p> : null}
      {loading && tasks.length === 0 ? <p className="transfer-center__empty" role="status">正在读取传输任务...</p> : null}
      {readable && !loading && tasks.length === 0 && listError === null ? <p className="transfer-center__empty">当前没有获准查看的传输任务。</p> : null}
      {tasks.length > 0 ? <div className="transfer-center__scroll"><table className="transfer-center__table" aria-busy={loading}>
        <thead><tr><th scope="col">文件</th><th scope="col">状态</th><th scope="col">已核验</th>{showOwner ? <th scope="col">提交人</th> : null}<th scope="col"><span className="visually-hidden">操作</span></th></tr></thead>
        <tbody>{tasks.map((task) => {
          const expanded = detail !== null && detail.task.revision === task.revision && sameTransferIdentity(detail.task.identity, task.identity);
          const Direction = task.direction === "upload" ? Upload : Download;
          return <tr key={transferIdentityKey(task)}>
            <td className="transfer-center__file-cell"><div className="transfer-center__name"><Direction size={16} aria-hidden="true" />
              <div><strong title={transferName(task)}>{transferName(task)}</strong><small>{task.direction === "local_copy" ? "移动" : task.direction === "upload" ? "上传" : "下载"} · #{task.accepted_sequence}</small></div>
            </div></td>
            <td className="transfer-center__state-cell"><span className={`transfer-center__state transfer-center__state--${task.state}`}>{transferStateLabels[task.state]}</span>
              {expanded && detail ? <small className="transfer-center__receipt">{detail.receipt ? `SHA-256 ${detail.receipt.sha256}` : "尚无保存回执"}</small> : null}
            </td>
            <td className="transfer-center__progress-cell"><div className="transfer-center__progress"><span className="transfer-center__compact-label" aria-hidden="true">已核验</span><progress aria-label={`${transferName(task)}已核验字节`}
              max={Math.max(1, task.total_bytes)} value={task.total_bytes === 0 && task.state === "completed" ? 1 : task.verified_bytes} />
              <small>{byteSize(task.verified_bytes)} / {byteSize(task.total_bytes)}</small></div></td>
            {showOwner ? <td className="transfer-center__owner"><span className="transfer-center__compact-label" aria-hidden="true">提交人</span>{task.owner?.display_name ?? task.owner?.member_id ?? "未公开"}</td> : null}
            <td className="transfer-center__actions-cell"><div className="transfer-center__actions">
              <button type="button" aria-label="读取原任务" title="读取原任务" aria-expanded={expanded} disabled={busyTask !== null}
                onClick={() => expanded ? setDetail(null) : void taskAction(task, false)} {...effectAttributes("press_feedback")}>
                {expanded ? <ChevronUp size={16} /> : <ChevronDown size={16} />}
              </button>
              <TransferCancelButton task={task} busy={busyTask !== null} onCancel={() => void taskAction(task, true)} />
            </div></td>
          </tr>;
        })}</tbody>
      </table></div> : null}
      {nextSequence !== null ? <button type="button" className="transfer-center__more" disabled={loading}
        onClick={() => void load(nextSequence)}><ChevronDown size={16} aria-hidden="true" />更多记录</button> : null}
  </section>;
}

export function TransferCancelButton({ task, busy, onCancel }: Readonly<{
  task: TransferTaskStatus; busy: boolean; onCancel(): void;
}>) {
  if (!task.can_cancel || task.direction !== "upload" && task.direction !== "download" ||
    !["queued", "admitted", "transferring", "verifying", "paused", "disconnected"].includes(task.state)) return null;
  const label = task.direction === "upload" ? "取消上传" : "取消下载";
  return <button type="button" aria-label={label} title={label} disabled={busy}
    onClick={onCancel} {...effectAttributes("press_feedback")}><Square size={15} /></button>;
}

function LegacyTransferCenterSource({ personId, sourceSelector }: Readonly<{ personId: string | null; sourceSelector: ReactNode }>) {
  const [jobs, setJobs] = useState<ReadonlyArray<JobRecord>>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [busyJob, setBusyJob] = useState<string | null>(null);
  const mounted = useRef(false);
  const titleId = useId();
  const load = useCallback(async () => {
    if (personId === null) return;
    setLoading(true);
    try {
      const page = await jobRuntime.list({ limit: 200 });
      if (mounted.current) { setJobs(legacyTransferJobs(page.jobs)); setError(null); }
    } catch {
      if (mounted.current) setError("早期传输记录暂时无法读取。");
    } finally { if (mounted.current) setLoading(false); }
  }, [personId]);
  useEffect(() => { mounted.current = true; void load(); return () => { mounted.current = false; }; }, [load]);
  async function control(job: JobRecord, action: JobControlAction) {
    setBusyJob(job.job_id);
    try {
      await jobRuntime.control({ job_id: job.job_id, expected_revision: job.revision, action });
      if (mounted.current) await load();
    } catch { if (mounted.current) setError("作业状态已经变化，请刷新后再操作。"); }
    finally { if (mounted.current) setBusyJob(null); }
  }
  return <section className="transfer-center" aria-labelledby={titleId}>
    <header className="transfer-center__header"><div><h1 id={titleId}>上传与下载</h1>{sourceSelector}</div>
      <button type="button" title="刷新早期传输记录" aria-label="刷新早期传输记录" disabled={loading}
        onClick={() => void load()}><RefreshCw size={17} aria-hidden="true" /></button></header>
    {error === null ? null : <p className="surface-error" role="alert">{error}</p>}
    {loading ? <p className="transfer-center__empty" role="status">正在读取早期传输记录...</p> : jobs.length === 0 && error === null ?
      <p className="transfer-center__empty">没有早期传输记录。</p> : null}
    <JobRows jobs={jobs} busyJob={busyJob} onControl={(job, action) => { void control(job, action); }} />
  </section>;
}
