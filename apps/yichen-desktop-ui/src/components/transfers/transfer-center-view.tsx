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
  const [error, setError] = useState<string | null>(null);
  const [busyTask, setBusyTask] = useState<string | null>(null);
  const [detail, setDetail] = useState<WorkspaceTransferTaskView | null>(null);
  const generation = useRef(0);
  const mounted = useRef(false);
  const pending = useRef(false);
  const firstPageOnly = useRef(true);
  const titleId = useId();
  const readable = personId !== null;

  const load = useCallback(async (after = 0, manual = true) => {
    if (!readable || pending.current) return;
    pending.current = true;
    const ticket = ++generation.current;
    setLoading(true);
    try {
      const page = await runtime.queue({ workspace_id: workspace.workspace_id, after_sequence: after, limit: PAGE_SIZE });
      if (!mounted.current || ticket !== generation.current) return;
      setTasks((current) => after === 0 ? page.tasks : [...current, ...page.tasks]);
      setNextSequence(page.next_sequence);
      if (manual) firstPageOnly.current = after === 0;
      setError(null);
    } catch (cause) {
      if (mounted.current && ticket === generation.current) setError(transferErrorText(cause));
    } finally {
      if (mounted.current && ticket === generation.current) setLoading(false);
      pending.current = false;
    }
  }, [readable, runtime, workspace.workspace_id]);

  useEffect(() => {
    mounted.current = true;
    void load();
    return () => { mounted.current = false; generation.current += 1; };
  }, [load]);

  useEffect(() => {
    if (!readable || !tasks.some(transferIsActive)) return;
    const timer = window.setInterval(() => {
      if (firstPageOnly.current && document.visibilityState !== "hidden") void load(0, false);
    }, 2500);
    return () => window.clearInterval(timer);
  }, [load, readable, tasks]);

  async function readTask(task: TransferTaskStatus) {
    const ticket = generation.current;
    setBusyTask(transferIdentityKey(task));
    try {
      const actual = await runtime.query({ workspace_id: workspace.workspace_id, identity: task.identity });
      if (!mounted.current || ticket !== generation.current) return;
      setTasks((current) => replaceTask(current, actual.task));
      setDetail(actual);
      setError(null);
    } catch (cause) {
      if (mounted.current && ticket === generation.current) setError(transferErrorText(cause));
    } finally {
      if (mounted.current) setBusyTask(null);
    }
  }

  async function cancelTask(task: TransferTaskStatus) {
    const ticket = generation.current;
    setBusyTask(transferIdentityKey(task));
    try {
      const { view: actual, error: actionError } = await cancelDownloadAndReadOriginal(runtime, {
        workspace_id: workspace.workspace_id, identity: task.identity, expected_revision: task.revision,
      });
      if (!mounted.current || ticket !== generation.current) return;
      setTasks((current) => replaceTask(current, actual.task));
      setDetail(null);
      setError(actionError === null && actual.task.state === "cancelled" ? null :
        transferErrorText(actionError, "取消结果尚未确认，请读取原任务。"));
    } catch (cause) {
      if (mounted.current && ticket === generation.current) setError(transferErrorText(cause, "取消结果尚未确认，请读取原任务。"));
    } finally {
      if (mounted.current) setBusyTask(null);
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
      {error ? <p className="surface-error" role="alert">{error}</p> : null}
      {personId === null ? <p className="transfer-center__empty">请先完成本机身份认证。</p> : null}
      {loading && tasks.length === 0 ? <p className="transfer-center__empty" role="status">正在读取传输任务...</p> : null}
      {readable && !loading && tasks.length === 0 && error === null ? <p className="transfer-center__empty">当前没有获准查看的传输任务。</p> : null}
      {tasks.length > 0 ? <div className="transfer-center__scroll"><table className="transfer-center__table" aria-busy={loading}>
        <thead><tr><th>文件</th><th>状态</th><th>已核验</th>{showOwner ? <th>提交人</th> : null}<th><span className="visually-hidden">操作</span></th></tr></thead>
        <tbody>{tasks.map((task) => {
          const expanded = detail !== null && sameTransferIdentity(detail.task.identity, task.identity);
          const Direction = task.direction === "upload" ? Upload : Download;
          return <tr key={transferIdentityKey(task)}>
            <td><div className="transfer-center__name"><Direction size={16} aria-hidden="true" />
              <div><strong title={transferName(task)}>{transferName(task)}</strong><small>{task.direction === "local_copy" ? "移动" : task.direction === "upload" ? "上传" : "下载"} · #{task.accepted_sequence}</small></div>
            </div></td>
            <td><span className={`transfer-center__state transfer-center__state--${task.state}`}>{transferStateLabels[task.state]}</span>
              {expanded && detail ? <small className="transfer-center__receipt">{detail.receipt ? `SHA-256 ${detail.receipt.sha256}` : "尚无保存回执"}</small> : null}
            </td>
            <td><div className="transfer-center__progress"><progress aria-label={`${transferName(task)}已核验字节`}
              max={Math.max(1, task.total_bytes)} value={task.total_bytes === 0 && task.state === "completed" ? 1 : task.verified_bytes} />
              <small>{byteSize(task.verified_bytes)} / {byteSize(task.total_bytes)}</small></div></td>
            {showOwner ? <td className="transfer-center__owner">{task.owner?.display_name ?? task.owner?.member_id ?? "未公开"}</td> : null}
            <td><div className="transfer-center__actions">
              <button type="button" aria-label="读取原任务" title="读取原任务" disabled={busyTask !== null}
                onClick={() => expanded ? setDetail(null) : void readTask(task)} {...effectAttributes("press_feedback")}>
                {expanded ? <ChevronUp size={16} /> : <ChevronDown size={16} />}
              </button>
              <TransferCancelButton task={task} busy={busyTask !== null} onCancel={() => void cancelTask(task)} />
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
