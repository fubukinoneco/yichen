import { FileKey2, LoaderCircle, RotateCw, ShieldCheck, X } from "lucide-react";
import { useEffect, useRef, useState, type RefObject } from "react";
import { DesktopRuntimeError } from "../../../platform/ipc-client.js";
import { backupRepairRuntime, type ReferenceSummary, type RepairProposal } from "../../../platform/xingshi-backup-runtime.js";

const statusLabel = (status: string) => (({ awaiting_confirmation: "等待本机确认", applying: "负责原数据的模块正在处理", completed: "已确认处理结果",
  unknown: "还不能确认结果，不会自动重试", rejected: "修补方案已被拒绝", expired: "确认已过期", source_closed: "参考备份已关闭",
  row_error: "此条记录未恢复，需核对所依赖的内容", rebuild_required: "需由负责原数据的模块重建" } as Readonly<Record<string,string>>)[status] ?? status);
const repairErrorText = (code: string) => code === "xingshi.repair.password_required"
  ? "请填写当前用户登录密码后再确认。"
  : `还不能确认操作已成功（${code}）`;

export function BackupRepairConfirmationDialog({ detail, reviewed, busy, actor, errorCode = null, dialog, password, onClose, onReviewed, onConfirm }: Readonly<{
  detail: RepairProposal; reviewed: boolean; busy: boolean; actor: string | undefined;
  errorCode?: string | null;
  dialog: RefObject<HTMLDialogElement | null>; password: RefObject<HTMLInputElement | null>;
  onClose: () => void; onReviewed: (value: boolean) => void; onConfirm: () => void;
}>) {
  const pending = detail.status === "awaiting_confirmation";
  const needsActor = detail.kind === "maintenance" || detail.kind === "memory_restore";
  return <dialog ref={dialog} className="beichen-repair-confirmation" aria-labelledby="backup-repair-confirm-title"
    onCancel={event => { event.preventDefault(); onClose(); }}>
    <header><ShieldCheck size={20} aria-hidden="true" /><h2 id="backup-repair-confirm-title">核对修补内容</h2></header>
    <p>{statusLabel(detail.status)} · {detail.proposal_id}</p>
    <p>修补方案校验值（SHA-256）：{detail.candidate_sha256}</p>
    <pre style={{ whiteSpace: "pre-wrap", overflowWrap: "anywhere", maxHeight: "24rem", overflow: "auto" }}>{JSON.stringify(detail.candidate ?? detail.receipt ?? { status: detail.status, error_code: detail.error_code }, null, 2)}</pre>
    {pending ? <label><input type="checkbox" checked={reviewed} onChange={event => onReviewed(event.target.checked)} disabled={busy} />已核对目标、参考备份来源和修补差异。只执行此处核对的方案；原数据如有变化，本次操作会停止，需重新核对。</label> : null}
    {pending ? <label>当前用户登录密码<input ref={password} type="password" autoComplete="current-password" maxLength={1024} required disabled={busy} /></label> : null}
    {errorCode ? <p className="confirmation-error" role="alert">{repairErrorText(errorCode)}</p> : null}
    <footer><button type="button" disabled={busy} onClick={onClose}>取消</button>
      {pending ? <button type="button" disabled={busy || !reviewed || (needsActor && !actor)} onClick={onConfirm}>
        {busy ? <LoaderCircle size={16} className="spin" aria-hidden="true" /> : <ShieldCheck size={16} aria-hidden="true" />}确认此项修补</button> : null}
    </footer>
  </dialog>;
}

export function BackupRepairControls({ scopeKey, disabled = false }: Readonly<{ scopeKey: string; disabled?: boolean }>) {
  const [references, setReferences] = useState<ReferenceSummary[]>([]);
  const [proposals, setProposals] = useState<RepairProposal[]>([]);
  const [reference, setReference] = useState("");
  const [selected, setSelected] = useState("");
  const [detail, setDetail] = useState<RepairProposal | null>(null);
  const [confirming, setConfirming] = useState(false);
  const [reviewed, setReviewed] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [message, setMessage] = useState("");
  const generation = useRef(0);
  const dialog = useRef<HTMLDialogElement>(null);
  const password = useRef<HTMLInputElement>(null);

  useEffect(() => {
    generation.current += 1;
    setReferences([]); setProposals([]); setReference(""); setSelected(""); setDetail(null);
    setConfirming(false); setReviewed(false); setBusy(false); setError(null); setMessage("");
    if (password.current) password.current.value = "";
    return () => { generation.current += 1; if (password.current) password.current.value = ""; };
  }, [scopeKey]);
  useEffect(() => {
    if (confirming && !dialog.current?.open) dialog.current?.showModal();
    if (!confirming && dialog.current?.open) dialog.current.close();
  }, [confirming]);

  const load = async (epoch: number) => {
    const [nextReferences, nextProposals] = await Promise.all([backupRepairRuntime.references(), backupRepairRuntime.proposals()]);
    if (epoch !== generation.current) return;
    setReferences(nextReferences.references); setProposals(nextProposals.proposals);
    setReference(value => nextReferences.references.some(item => item.reference_id === value) ? value : "");
  };
  const perform = async (work: (epoch: number) => Promise<void>) => {
    if (busy || disabled) return;
    const epoch = generation.current; setBusy(true); setError(null);
    try { await work(epoch); }
    catch (cause) { if (epoch === generation.current) setError(cause instanceof DesktopRuntimeError ? cause.code : "xingshi.repair.operation_unconfirmed"); }
    finally { if (epoch === generation.current) setBusy(false); if (password.current) password.current.value = ""; }
  };
  const closeDialog = () => { if (!busy) { if (password.current) password.current.value = ""; setConfirming(false); setReviewed(false); } };
  const frozen = detail?.candidate?.owner_request as Readonly<Record<string, unknown>> | undefined;
  const actor = typeof frozen?.actor_person_id === "string" ? frozen.actor_person_id : undefined;

  return <section className="beichen-repair-channel" aria-label="加密参考备份与修补">
    <header><strong>加密参考备份与修补</strong></header>
    <div className="settingsSaveBar">
      <button type="button" disabled={busy || disabled} onClick={() => void perform(async epoch => {
        const opened = await backupRepairRuntime.openReference(); await load(epoch);
        if (epoch === generation.current) { setReference(opened.reference.reference_id); setMessage("参考备份已解密，可以查看。没有恢复或覆盖当前数据。"); }
      })}><FileKey2 size={16} aria-hidden="true" />解密并查看参考备份</button>
      <button type="button" aria-label="刷新参考备份与修补提案" title="刷新参考备份与修补提案" disabled={busy || disabled}
        onClick={() => void perform(load)}><RotateCw size={16} aria-hidden="true" /></button>
      {busy ? <LoaderCircle size={16} className="spin" aria-label="正在处理" /> : null}
    </div>
    <label>已打开的参考备份<select value={reference} disabled={busy || disabled} onChange={event => setReference(event.target.value)}>
      <option value="">请选择</option>{references.map(item => <option key={item.reference_id} value={item.reference_id}>
        {item.reference_id.slice(0, 12)} · {item.material_count} 项</option>)}</select></label>
    <button type="button" disabled={busy || disabled || !reference} onClick={() => void perform(async epoch => {
      const result = await backupRepairRuntime.closeReference(reference); await load(epoch);
      if (epoch === generation.current) { setDetail(null); setMessage(result.cleanup_complete ? "参考备份已关闭，相关未确认提案已失效。" : "参考备份已关闭，但还不能确认解密后的临时文件是否已清理。"); }
    })}><X size={16} aria-hidden="true" />关闭参考备份</button>
    <label>修补提案<select value={selected} disabled={busy || disabled} onChange={event => setSelected(event.target.value)}>
      <option value="">请选择</option>{proposals.map(item => <option key={item.proposal_id} value={item.proposal_id}>
        {item.proposal_id.slice(0, 18)} · {statusLabel(item.status)}</option>)}</select></label>
    <button type="button" disabled={busy || disabled || !selected} onClick={() => void perform(async epoch => {
      const next = await backupRepairRuntime.proposal(selected);
      if (epoch === generation.current) { setDetail(next); setReviewed(false); setConfirming(true); }
    })}><ShieldCheck size={16} aria-hidden="true" />查看修补内容</button>
    {message ? <p role="status">{message}</p> : null}
    {error ? <p role="alert">{repairErrorText(error)}</p> : null}
    {confirming && detail ? <BackupRepairConfirmationDialog detail={detail} reviewed={reviewed} busy={busy} actor={actor} errorCode={error}
      dialog={dialog} password={password} onClose={closeDialog} onReviewed={setReviewed} onConfirm={() => void perform(async epoch => {
          const value = password.current?.value ?? "";
          if (password.current) password.current.value = "";
          if (!value) { setError("xingshi.repair.password_required"); return; }
          const result = await backupRepairRuntime.confirm(detail.proposal_id, detail.candidate_sha256, actor, value);
          await load(epoch); if (epoch === generation.current) { setDetail(result); setReviewed(false); setMessage(statusLabel(result.status)); }
        })} /> : null}
  </section>;
}
