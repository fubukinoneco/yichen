import { Download, LoaderCircle, RefreshCw } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { checkDependencies, launchDependencyUpdate, pendingDependencyCheck, readDependencyCache,
  type DependencyArtifact, type DependencyCache } from "../../platform/dependencies-runtime.js";
import { SettingsDiagnostic, settingsDiagnosticCode } from "./settings-diagnostic.js";
import "./dependencies.css";

const names: Record<string, string> = {
  "desktop-runtime": "易辰桌面", "beichen-runtime": "北辰中枢", "workbench-runtime": "LLM 工作台",
  "postgresql-runtime": "本地数据库", "webview2-runtime": "页面运行环境", "data-chart-runtime": "绘图环境",
  "vc-runtime": "基础运行库", "speech-runtime": "基础语音环境", "speech-tts": "基础语音合成模型",
  "speech-stt": "语音识别模型", "ocr-runtime": "文字识别环境", "sovits-runtime-cpu": "旧版 SoVITS CPU 环境",
  "sovits-weights": "SoVITS 内置模型", "llama-runtime": "本地语言模型环境", "local-llm-weights": "本地语言模型",
  "sovits-runtime-gpu": "SoVITS CPU / GPU 共用环境", "nvidia-driver": "NVIDIA 显卡驱动",
};
const statuses: Record<string, string> = {
  satisfied: "文件检查通过", missing: "缺失", integrity_error: "文件校验失败", incompatible: "版本不兼容",
  license_not_admitted: "许可待确认", user_action_required: "需要处理", unknown: "未验证", not_selected: "尚未检查",
};
const blockers: Record<string, string> = {
  reviewed_downloadable_cp310_base_required: "基础解释器下载方案待确认",
  complete_hashed_windows_wheel_lock_required: "依赖版本与校验清单待确认",
  joint_torch_cuda_cudnn_lock_and_license_required: "共享 GPU 版本与许可待确认",
  jieba_fast_windows_wheel_source_and_license_required: "语音分词依赖来源与许可待确认",
  gpu_synthesis_acceptance_required: "GPU 实际合成尚未验收",
};
function policy(row: DependencyArtifact): string {
  if (row.id === "ocr-runtime" || row.startup_required || row.required_for_core) return "启动必需 · 随包";
  if (row.kind === "driver_guidance") return "系统驱动 · 独立维护";
  if (row.packaging_preference === "must_bundle") return row.kind === "model_weights" ? "内置模型" : "随包环境";
  if (row.packaging_preference === "optional_external") return "可选 · 独立补全";
  return "当前发行文件";
}
function failure(error: unknown): { message: string; code: string | null } {
  const code = settingsDiagnosticCode(error);
  const raw = code ?? (error instanceof Error && error.message === "identity.authentication_required"
    ? error.message : "");
  const message = /not_configured|lock_missing|plan_missing/.test(raw)
    ? "当前发行尚未提供可用的依赖下载方案。现有环境不变。"
    : /busy|in_progress|locked/.test(raw) ? "已有依赖任务正在处理，请稍后手动检查。"
    : /authentication|local_surface|owner/.test(raw) ? "请在本机工作区登录后操作。"
    : "本次操作未完成，保留上次检查结果和现有环境。";
  return { message, code };
}

export function DependencySettings({ personId }: Readonly<{ personId: string | null }>) {
  const [cache, setCache] = useState<DependencyCache | null>(null);
  const [busy, setBusy] = useState<"cache" | "check" | "launch" | null>("cache");
  const [error, setError] = useState<ReturnType<typeof failure> | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const generation = useRef(0);
  const inFlight = useRef(true);
  useEffect(() => {
    const current = ++generation.current;
    let active = true;
    const apply = (value: DependencyCache) => { if (active && generation.current === current) setCache(value); };
    setCache(null); setError(null); setNotice(null); setBusy("cache"); inFlight.current = true;
    void (async () => {
      if (!personId) throw new Error("identity.authentication_required");
      apply(await readDependencyCache());
      const pending = pendingDependencyCheck(personId);
      if (pending) { if (active) setBusy("check"); apply(await pending); }
    })().catch(cause => { if (active) setError(failure(cause)); })
      .finally(() => { if (active) { inFlight.current = false; setBusy(null); } });
    return () => { active = false; generation.current++; };
  }, [personId]);

  async function run(operation: "check" | "launch") {
    if (inFlight.current || !personId) return;
    const current = generation.current;
    inFlight.current = true; setBusy(operation); setError(null); setNotice(null);
    try {
      if (operation === "check") {
        const result = await checkDependencies(personId);
        if (generation.current === current) setCache(result);
      } else {
        const result = await launchDependencyUpdate("shared-gpu");
        if (!result.started || result.installation_complete) throw new Error("maintenance.dependencies.launch_receipt_invalid");
        if (generation.current === current) setNotice("已打开独立依赖助手，尚未确认安装完成。完成后重启易辰才会使用新环境。");
      }
    } catch (cause) { if (generation.current === current) setError(failure(cause)); }
    finally { if (generation.current === current) { inFlight.current = false; setBusy(null); } }
  }
  const last = cache?.last_success;
  return <div className="settings-framework-section dependencies-settings" aria-busy={busy !== null}>
    <header className="framework-settings-page-header"><div><h2>依赖</h2>
      <p>{last ? `最近检查：${new Date(last.checked_at_ms).toLocaleString()}` : "尚无检查记录"}</p></div>
      <button type="button" disabled={busy !== null || !personId} onClick={() => void run("check")}>
        <RefreshCw size={16} />{last ? "重新检查" : "检查依赖"}</button></header>
    {busy ? <p role="status" className="deps-progress"><LoaderCircle size={16} />
      {busy === "cache" ? "正在读取检查记录" : busy === "check" ? "正在检查，已有结果保留显示" : "正在打开依赖助手"}</p> : null}
    {last && cache?.stale ? <p role="status" className="deps-warning">此记录属于之前的程序版本，请手动重新检查。</p> : null}
    {cache?.last_error ? <div role="alert" className="deps-warning"><p>最近一次检查未完成，下方保留上次成功记录。</p><SettingsDiagnostic code={cache.last_error.code} /></div> : null}
    {error ? <div role="alert" className="deps-warning"><p>{error.message}</p><SettingsDiagnostic code={error.code} /></div> : null}
    {notice ? <p role="status" className="deps-notice">{notice}</p> : null}
    {last ? <div className="deps-list" role="table" aria-label="依赖检查记录">
      <div className="deps-row deps-heading" role="row"><span role="columnheader">依赖</span><span role="columnheader">版本</span><span role="columnheader">检查结果</span></div>
      {last.report.artifacts.map(row => <div className="deps-row" role="row" key={row.id}>
        <div role="cell"><strong>{names[row.id] ?? row.id}</strong><small>{policy(row)}</small></div>
        <div role="cell"><span>{row.declared_version ?? "未声明"}</span>{row.observed_version && row.observed_version !== row.declared_version ? <small>检测到 {row.observed_version}</small> : null}</div>
        <div role="cell"><span className={row.state === "satisfied" ? "deps-ready" : "deps-status"}>{statuses[row.state] ?? "未验证"}</span>
          {row.state !== "satisfied" && row.state !== "not_selected" ? <SettingsDiagnostic code={row.reason_code} /> : null}</div>
      </div>)}
    </div> : !busy && !error ? <p className="deps-empty">尚未检查依赖。</p> : null}
    {last && last.managed.length > 0 ? <section aria-label="独立环境记录"><h3>独立环境</h3>
      {last.managed.map(environment => <div className="deps-row" key={environment.family}>
        <strong>{environment.family === "shared-gpu" ? "SoVITS CPU / GPU 共用环境" : "旧版 SoVITS CPU 兼容环境"}</strong>
        <span>{({ restart_required: "已准备，重启后启用", prepared_not_inference_verified: "环境已准备，推理未验证",
          not_configured: "下载方案尚未就绪", not_installed: "尚未补全", incompatible: "与当前程序不兼容" } as Record<string, string>)[environment.state] ?? "状态未确认"}</span>
        <div>{environment.blockers.map(code => <small key={code}>{blockers[code] ?? "当前环境仍有待确认项"}</small>)}</div>
      </div>)}
    </section> : null}
    <section className="deps-install" aria-label="补全可选依赖"><h3>补全依赖</h3>
      <div className="deps-actions"><span>SoVITS CPU / GPU 共用环境</span><button type="button" disabled={busy !== null || !personId} onClick={() => void run("launch")}><Download size={16} />补全依赖</button></div>
      <p>独立助手处理下载；下载失败不会切换现有环境。补全后重启生效，检查记录不会自动刷新。</p>
    </section>
  </div>;
}
