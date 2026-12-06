import { useState, type FormEvent } from "react";
import { Link, LogIn, LogOut, RefreshCw, Trash2, Unplug } from "lucide-react";
import { native, selection, type Snapshot, type Source } from "./native.js";

export const statusText = { disconnected: "未连接", connecting: "连接中", connected: "已连接", offline: "离线", login_required: "请登录", rejected: "访问被拒绝", effect_unknown: "结果待确认" };

export function SourcesView({ snapshot, source, busy, choose, run }: {
  snapshot: Snapshot; source: Source | undefined; busy: boolean; choose: (workspace: string) => void; run: (call: () => Promise<unknown>) => void;
}) {
  const [adding, setAdding] = useState(snapshot.sources.length === 0);
  function add(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const form = event.currentTarget; const invitation = String(new FormData(form).get("invitation") ?? ""); form.reset();
    run(async () => { const workspace = await native.addSource(snapshot.scope_epoch, invitation); choose(workspace); setAdding(false); });
  }
  return <aside className="sources-view">
    <div className="section-heading"><h2>连接来源</h2><button type="button" aria-label="添加来源" title="添加来源" disabled={busy} onClick={() => setAdding(!adding)}><Link size={16} /></button></div>
    {adding && <form onSubmit={add} className="field-stack">
      <label>服务器连接描述<textarea name="invitation" required maxLength={262144} disabled={busy} rows={4} /></label>
      <button type="submit" disabled={busy}>添加来源</button>
    </form>}
    <nav aria-label="服务器来源" className="source-list">{snapshot.sources.map((item) => <button key={item.workspace_id} type="button"
      aria-current={item.workspace_id === source?.workspace_id ? "true" : undefined} onClick={() => choose(item.workspace_id)}>
      <span>{item.name}</span><small>{statusText[item.status]}</small>
    </button>)}</nav>
    {source && <SourceControls key={`${snapshot.scope_epoch}:${source.workspace_id}:${source.source_revision}`} snapshot={snapshot} source={source} busy={busy} run={run} />}
  </aside>;
}

function SourceControls({ snapshot, source, busy, run }: { snapshot: Snapshot; source: Source; busy: boolean; run: (call: () => Promise<unknown>) => void }) {
  const target = selection(snapshot, source);
  const unavailable = busy || source.status === "connecting";
  const pendingLogout = source.logout_fact_status === "pending";
  const [confirmForget, setConfirmForget] = useState(false);
  function login(event: FormEvent<HTMLFormElement>) {
    event.preventDefault(); const form = event.currentTarget; const fields = new FormData(form); form.reset();
    run(() => native.login(target, String(fields.get("account") ?? ""), String(fields.get("password") ?? "")));
  }
  return <section className="source-controls" aria-label="来源操作">
    {pendingLogout && <p role="status">上次退出账号的结果待确认。</p>}
    {source.logout_fact_status === "superseded" && <p role="status">已重新登录；上次退出账号的原结果仍未知。</p>}
    <div className="command-row"><button type="button" disabled={unavailable || pendingLogout} onClick={() => run(() => native.connect(target))}><RefreshCw size={15} />重新连接</button>
      <button type="button" disabled={unavailable || source.status !== "connected"} aria-label="刷新来源模块" title="刷新来源模块" onClick={() => run(() => native.refreshPage(target))}><RefreshCw size={16} /></button>
      <button type="button" disabled={unavailable || source.status === "disconnected"} aria-label="断开" title="断开" onClick={() => run(() => native.disconnect(target))}><Unplug size={16} /></button></div>
    <form onSubmit={login} className="field-stack">
      <label>服务器账号<input name="account" autoComplete="username" required disabled={unavailable} maxLength={64} /></label>
      <label>服务器密码<input name="password" type="password" autoComplete="current-password" required disabled={unavailable} maxLength={128} minLength={8} /></label>
      <button type="submit" disabled={unavailable}><LogIn size={15} />登录服务器账号</button>
    </form>
    <div className="command-row"><button type="button" disabled={unavailable || pendingLogout || source.status !== "connected"} onClick={() => run(() => native.logout(target))}><LogOut size={15} />退出此设备账号</button>
      <button type="button" disabled={unavailable} aria-label="忘记此来源" title="忘记此来源" onClick={() => setConfirmForget(!confirmForget)}><Trash2 size={16} /></button></div>
    {confirmForget && <div className="field-stack"><p>移除此设备保存的来源与登录凭据？{pendingLogout && "服务器上的退出结果仍未确认。"}忘记来源不等于退出服务器账号。</p><div className="command-row">
      <button type="button" disabled={busy} onClick={() => run(() => native.forget(target))}>确认移除</button>
      <button type="button" onClick={() => setConfirmForget(false)}>取消</button></div></div>}
  </section>;
}
