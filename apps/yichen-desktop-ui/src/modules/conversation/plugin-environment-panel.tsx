import { RefreshCw } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import type { EnvironmentMode, EnvironmentReview, EnvironmentRuntime, InteractivePlugin, PluginEnvironment } from "../../platform/interactive-plugin-runtime.js";

export function PluginEnvironmentPanel({ plugin, runtime, onPending }: {
  plugin: InteractivePlugin; runtime: EnvironmentRuntime; onPending: (busy: boolean) => void;
}) {
  const [state, setState] = useState<PluginEnvironment | null>(null);
  const [error, setError] = useState(false);
  const [reload, setReload] = useState(0);
  const [busy, setBusy] = useState(false);
  const generation = useRef(0);
  const writing = useRef(false);
  useEffect(() => {
    const stamp = ++generation.current;
    setState(null);
    setError(false);
    void runtime(plugin).then(next => { if (generation.current === stamp) setState(next); },
      () => { if (generation.current === stamp) setError(true); });
    return () => { ++generation.current; };
  }, [runtime, plugin, reload]);
  useEffect(() => {
    onPending(busy);
    return () => onPending(false);
  }, [busy, onPending]);
  async function change(action: EnvironmentMode | EnvironmentReview) {
    if (!state || writing.current || error) return;
    const stamp = generation.current;
    writing.current = true;
    setBusy(true);
    try {
      const next = await runtime(plugin, { expected_token: state.token, action });
      if (generation.current === stamp) setState(next);
    } catch {
      if (generation.current === stamp) setError(true);
    } finally {
      writing.current = false;
      setBusy(false);
    }
  }
  return <section className="interactive-plugins__body" aria-label="插件运行环境" data-settings-pending={busy}>
    <header className="interactive-plugins__toolbar"><h2>运行环境</h2>
      <button type="button" title="重新读取环境设置" aria-label="重新读取环境设置" disabled={busy} onClick={() => setReload(n => n + 1)}>
        <RefreshCw size={16} aria-hidden="true" /></button></header>
    {error ? <p role="alert">环境设置未能核实，请重新读取。</p> : null}
    {state ? <fieldset disabled={busy || error}><legend>独立脚本</legend>
      <p>尚无通过验收的通用插件脚本运行器。脚本不运行，已有静态页面不受影响。</p>
      <label>运行策略 <select value={state.mode} onChange={e => {
        const mode = e.target.value;
        if (mode === "sandbox_only" || mode === "sandbox_with_host_review") void change(mode);
      }}><option value="sandbox_only">仅限隔离环境</option><option value="sandbox_with_host_review">隔离优先，允许审阅使用电脑环境的申请</option></select></label>
      {state.proposal_invalid ? <p role="alert">插件环境申请格式无效。</p>
        : state.proposal ? <section aria-label="插件声明的申请"><h3>{state.proposal.kind === "isolated_install" ? "申请在隔离环境安装" : "申请使用电脑环境"}</h3>
          <p>{state.proposal.requirement}</p><p>{state.proposal.reason}</p>
          <p>处理状态：{({ pending: "待处理", declined: "已拒绝", noted: "已阅，未授权执行" })[state.review]}</p>
          {state.review !== "noted" && (state.mode !== "sandbox_only" || state.proposal.kind === "isolated_install") ?
            <button type="button" onClick={() => void change("noted")}>标为已阅</button> : null}
          {state.review !== "declined" ? <button type="button" onClick={() => void change("declined")}>拒绝申请</button> : null}
          {state.review !== "pending" ? <button type="button" onClick={() => void change("pending")}>重新待审</button> : null}
        </section> : <p>插件未声明环境申请。</p>}
    </fieldset> : !error ? <p role="status">正在读取环境设置</p> : null}
  </section>;
}
