import { Download, LoaderCircle, RefreshCw, Terminal } from "lucide-react";
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { checkDependencies, pendingDependencyCheck, readDependencyCache, readDependencyJob, startDependencyUpdate,
  type DependencyArtifact, type DependencyJob, type DependencyView } from "../../platform/dependencies-runtime.js";
import { SettingsDiagnostic, settingsDiagnosticCode } from "./settings-diagnostic.js";
import { SettingsGroup } from "./shared/settings-primitives.js";
import { installHiyoriDependency, pendingHiyoriInstall, readHiyoriDependency } from "../../platform/dependencies-runtime.js";
import { refreshAiAvatarModelLibrary } from "../../modules/ai-avatar/model-library.js";
import "./dependencies.css";

const INSTALL_SHUTDOWN_UNCONFIRMED = "maintenance.dependencies.install_shutdown_unconfirmed";

const names: Record<string, string> = {
  "desktop-runtime": "易辰桌面", "beichen-runtime": "北辰中枢", "workbench-runtime": "对话工作台",
  "postgresql-runtime": "本地数据库", "webview2-runtime": "页面运行环境", "data-chart-runtime": "绘图环境",
  "windows-powershell": "PowerShell 7（易辰内置）",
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
  if (row.packaging_preference === "optional_external") return "可选 · 单独安装";
  return "当前发行文件";
}
function failure(error: unknown): { message: string; code: string | null } {
  const candidate = typeof error === "object" && error !== null && "code" in error ? String(error.code)
    : error instanceof Error ? error.message : typeof error === "string" ? error : "";
  const code = settingsDiagnosticCode(candidate.split(":", 1)[0]);
  const raw = code ?? (candidate === "identity.authentication_required" ? candidate : "");
  const message = /not_configured|lock_missing|plan_missing|control_not_sealed|not_admitted/.test(raw)
    ? "当前版本尚未提供可用的运行环境下载方案。现有环境不变。"
    : /unsealed_installation/.test(raw) ? "当前是开发运行目录，不能安装发行版的运行环境。"
    : /manifest_|catalog_|source_binding_invalid|package_|control_integrity_failed|program_file_changed/.test(raw)
      ? "无法核验当前发行文件。请使用对应版本的完整安装包修复。"
    : /state_create_failed|directory_failed|record_invalid|cache_invalid|path_unavailable/.test(raw)
      ? "无法读取或保存运行环境记录，请检查安装位置是否可读写。"
    : /program_(update|exit)_in_progress/.test(raw) ? "易辰正在退出或升级，无法开始安装运行环境。"
    : /busy|in_progress|locked/.test(raw) ? "已有运行环境任务正在处理，请稍后手动检查。"
    : /authentication|local_surface|owner/.test(raw) ? "请在本机工作区登录后操作。"
    : raw === INSTALL_SHUTDOWN_UNCONFIRMED ? "还不能确认安装进程已经结束。已保留原环境和本次安装留下的文件，请勿重试或清理。"
    : raw === "maintenance.dependencies.install_timeout_old_environment_preserved" ? "安装运行环境超时，已确认安装进程结束。原环境保留，可以重试。"
    : /launch_failed/.test(raw) ? "未能开始安装运行环境，请重试。"
    : "本次操作未完成。";
  return { message, code };
}

function DependencyProblem({ problem }: Readonly<{ problem: ReturnType<typeof failure> }>) {
  return <><p>{problem.message}</p>{problem.code ? <code className="deps-error-code">{problem.code}</code> : null}</>;
}

function DependencyTerminal({ job }: Readonly<{ job: DependencyJob }>) {
  const output = useRef<HTMLPreElement>(null);
  const follow = useRef(true);
  useLayoutEffect(() => {
    if (output.current && follow.current) output.current.scrollTop = output.current.scrollHeight;
  }, [job.output]);
  return <div className="deps-terminal">
    <div className="deps-terminal-head"><Terminal size={15} aria-hidden="true" /><span>运行日志</span>
      {job.exit_code !== null ? <small>退出代码 {job.exit_code}</small> : null}
    </div>
    <pre ref={output} tabIndex={0} aria-label="运行环境安装日志" onScroll={event => {
      const { scrollTop, clientHeight, scrollHeight } = event.currentTarget;
      follow.current = scrollHeight - scrollTop - clientHeight < 24;
    }}>{job.output || "尚无输出。"}</pre>
    {job.output_truncated ? <p className="settings-status">仅显示最近日志。</p> : null}
    {job.output_incomplete ? <p className="settings-status">
      {job.exit_code === null ? "未能读取完整日志。" : "进程已退出，部分日志未能读取。"}</p> : null}
  </div>;
}

export function DependencySettings({ personId }: Readonly<{ personId: string | null }>) {
  return <OwnerDependencySettings key={personId} personId={personId} />;
}

function OptionalHiyori({ person, disabled }: Readonly<{ person: string; disabled: boolean }>) {
  const [state, setState] = useState<"missing" | "installed" | "conflict" | "checking" | "downloading" | "error">("checking");
  const [accepted, setAccepted] = useState(false);
  const [problem, setProblem] = useState<string | null>(null);
  const [check, recheck] = useState(0);
  useEffect(() => {
    let active = true;
    const pending = pendingHiyoriInstall(person);
    setState(pending ? "downloading" : "checking");
    void (pending ?? readHiyoriDependency()).then(value => {
      if (active) { setState(value.state); setProblem(null); }
    }).catch(() => { if (active) { setState("error"); setProblem("无法确认本机模型状态，请重新检查。"); } });
    return () => { active = false; };
  }, [person, check]);
  async function download() {
    if (!accepted || disabled || state !== "missing") return;
    setState("downloading"); setProblem(null);
    try {
      const value = await installHiyoriDependency(person, accepted);
      setState(value.state);
      void refreshAiAvatarModelLibrary("live2d").catch(() => {});
    } catch {
      setState("error"); setProblem("安装未完成；已有模型不会被覆盖。请检查网络或模型目录后重试。");
    }
  }
  return <SettingsGroup title="Live2D 基础模型（桃濑日和）">
    <p className="settings-status deps-terms">可选模型，版权归 Live2D Inc. 所有。仅从
      <a href="https://www.live2d.com/en/learn/sample/momose-hiyori/" target="_blank" rel="noreferrer">Live2D 官方</a>
      下载，不可修改角色外观。使用受
      <a href="https://www.live2d.com/eula/live2d-free-material-license-agreement_en.html" target="_blank" rel="noreferrer">Free Material License</a>
      和<a href="https://www.live2d.com/en/learn/sample/model-terms/" target="_blank" rel="noreferrer">角色使用条件</a>约束；
      请留意协议第 4.1.7 条对输出文件与其他中间件搭配使用的限制。</p>
    {state === "missing" ? <>
      <label><input type="checkbox" checked={accepted} onChange={e => setAccepted(e.currentTarget.checked)} />
        我已阅读条款，确认有权在 Mochi2D 中使用本模型。</label>
      <button className="settings-button" type="button" disabled={!accepted || disabled} onClick={() => void download()}>
        <Download size={16} aria-hidden="true" />下载并安装</button></> : null}
    <p role="status" className="settings-status">{problem ?? ({
      checking: "正在检查模型", downloading: "正在从官方源下载并校验", installed: "已安装，可在形象模块选择桃濑日和。",
      conflict: "模型目录内已有其他内容，未覆盖。", missing: "尚未安装", error: "检查未完成",
    })[state]}</p>
    {state === "conflict" || state === "error" || state === "installed" ? <button type="button" className="settings-button"
      disabled={disabled} onClick={() => recheck(n => n + 1)}><RefreshCw size={15} />重新检查模型</button> : null}
  </SettingsGroup>;
}

function OwnerDependencySettings({ personId }: Readonly<{ personId: string | null }>) {
  const [view, setView] = useState<DependencyView | null>(null);
  const [busy, setBusy] = useState<"cache" | "check" | "start" | null>("cache");
  const [error, setError] = useState<ReturnType<typeof failure> | null>(null);
  const [job, setJob] = useState<DependencyJob | null>(null);
  const [jobError, setJobError] = useState<ReturnType<typeof failure> | null>(null);
  const generation = useRef(0);
  const inFlight = useRef(true);
  useEffect(() => {
    const current = ++generation.current;
    let active = true;
    const apply = (value: DependencyView) => { if (active && generation.current === current) setView(value); };
    setBusy("cache"); inFlight.current = true;
    void (async () => {
      if (!personId) throw new Error("identity.authentication_required");
      // The original check can settle while cache and job reads are in flight.
      const pending = pendingDependencyCheck(personId);
      const cached = await readDependencyCache().catch(cause => {
        if (active) setError(failure(cause));
        return null;
      });
      if (cached) apply(cached);
      if (cached?.mode !== "unsealed") {
        try { const value = await readDependencyJob(); if (active) setJob(value); }
        catch (cause) { if (active) setJobError(failure(cause)); }
      }
      if (pending) { if (active) setBusy("check"); apply(await pending); }
    })().catch(cause => { if (active) setError(failure(cause)); })
      .finally(() => { if (active) { inFlight.current = false; setBusy(null); } });
    return () => { active = false; generation.current++; };
  }, [personId]);

  const running = job?.phase === "running";
  const retryBlocked = job?.code === INSTALL_SHUTDOWN_UNCONFIRMED || jobError?.code === INSTALL_SHUTDOWN_UNCONFIRMED;
  useEffect(() => {
    if (!personId || !running) return;
    let active = true;
    let timer: ReturnType<typeof setTimeout>;
    const poll = async () => {
      try {
        const next = await readDependencyJob();
        if (!active) return;
        setJob(next); setJobError(null);
        if (next?.phase === "running") timer = setTimeout(poll, 1000);
      } catch (cause) {
        if (!active) return;
        setJobError(failure(cause));
        timer = setTimeout(poll, 2500);
      }
    };
    timer = setTimeout(poll, 1000);
    return () => { active = false; clearTimeout(timer); };
  }, [personId, running]);

  async function run(operation: "check" | "start") {
    if (inFlight.current || !personId || (operation === "start" && retryBlocked)) return;
    const current = generation.current;
    inFlight.current = true; setBusy(operation);
    if (operation === "check") setError(null); else setJobError(null);
    try {
      if (operation === "check") {
        const result = await checkDependencies(personId);
        if (generation.current === current) setView(result);
      } else {
        const result = await startDependencyUpdate();
        if (generation.current === current) setJob(result);
      }
    } catch (cause) { if (generation.current === current) (operation === "check" ? setError : setJobError)(failure(cause)); }
    finally { if (generation.current === current) { inFlight.current = false; setBusy(null); } }
  }
  const unsealed = view?.mode === "unsealed" ? view : null;
  const cache = view?.mode !== "unsealed" ? view : null;
  const last = cache?.last_success;
  const checkedAt = unsealed?.last_check?.checked_at_ms ?? last?.checked_at_ms;
  return <div className="dependencies-settings" aria-busy={busy !== null}>
    <SettingsGroup title="检查记录" actions={
      <button className="settings-button" type="button" disabled={busy !== null || running || !personId} onClick={() => void run("check")}>
        <RefreshCw size={16} aria-hidden="true" />{checkedAt ? "重新检查" : "检查运行环境"}
      </button>
    }>
    {unsealed ? <p className="settings-status">当前是开发运行目录，只检查关键文件是否存在，不验证发行包或推理环境。</p> : null}
    {checkedAt ? <p className="settings-status">最近检查：{new Date(checkedAt).toLocaleString()}</p> : null}
    {busy ? <p role="status" className="deps-progress"><LoaderCircle size={16} />
      {busy === "cache" ? "正在读取检查记录" : busy === "check" ? "正在检查，已有结果保留显示" : "正在准备安装运行环境"}</p> : null}
    {last && cache?.stale ? <p role="status" className="deps-warning">此记录属于之前的程序版本，请手动重新检查。</p> : null}
    {cache?.last_error ? <div role="alert" className="deps-warning">
      <p>{last ? "最近一次检查未完成，下方保留上次成功记录。" : "最近一次检查未完成，尚无可用检查记录。"}</p>
      <DependencyProblem problem={failure(cache.last_error.code)} />
    </div> : null}
    {error ? <div role="alert" className="deps-warning"><DependencyProblem problem={error} />
      {last && !cache?.last_error ? <p>下方保留上次成功记录。</p> : null}
    </div> : null}
    {last ? <div className="settings-table-scroll deps-list" tabIndex={0}>
      <table role="table" aria-label="运行环境检查记录">
        <thead><tr><th scope="col">检查项</th><th scope="col">版本</th><th scope="col">检查结果</th></tr></thead>
        <tbody>{last.report.artifacts.map(row => <tr key={row.id}>
          <th scope="row">{names[row.id] ?? row.id}<small>{policy(row)}</small></th>
          <td>{row.declared_version ?? "未声明"}{row.observed_version && row.observed_version !== row.declared_version ? <small>检测到 {row.observed_version}</small> : null}</td>
          <td><span className="settings-status" data-tone={row.state === "satisfied" ? "success" : undefined}>{statuses[row.state] ?? "未验证"}</span>
            {row.state !== "satisfied" && row.state !== "not_selected" ? <SettingsDiagnostic code={row.reason_code} /> : null}</td>
        </tr>)}</tbody>
      </table>
    </div> : unsealed?.last_check ? <div className="settings-table-scroll deps-list" tabIndex={0}>
      <table aria-label="开发文件检查记录">
        <thead><tr><th scope="col">检查项</th><th scope="col">文件状态</th></tr></thead>
        <tbody>{unsealed.last_check.artifacts.map(row => <tr key={row.id}>
          <th scope="row">{names[row.id] ?? row.id}</th>
          <td>{row.state === "present_unverified" ? "文件存在，未核验" : row.state === "missing" ? "未找到关键文件" : "状态未确认"}</td>
        </tr>)}</tbody>
      </table>
    </div> : !busy && !error && !cache?.last_error ? <p className="settings-empty">尚未检查运行环境。</p> : null}
    </SettingsGroup>
    {last && last.managed.length > 0 ? <SettingsGroup title="独立环境">
      <div className="settings-table-scroll deps-list" tabIndex={0}><table aria-label="独立环境记录">
        <thead><tr><th scope="col">环境</th><th scope="col">准备状态</th><th scope="col">待确认项</th></tr></thead>
        <tbody>{last.managed.map(environment => <tr key={environment.family}>
        <th scope="row">{environment.family === "shared-gpu" ? "SoVITS CPU / GPU 共用环境" : "旧版 SoVITS CPU 兼容环境"}</th>
        <td>{({ restart_required: "已准备，重启后启用", prepared_not_inference_verified: "环境已准备好，语音合成还没测试",
          not_configured: "下载方案尚未就绪", not_installed: "尚未安装", incompatible: "与当前程序不兼容",
          repair_required: "无法验证环境记录" } as Record<string, string>)[environment.state] ?? "状态未确认"}</td>
        <td>{environment.blockers.map(code => settingsDiagnosticCode(code)
          ? <SettingsDiagnostic key={code} code={code} /> : <small key={code}>{blockers[code] ?? "当前环境仍有待确认项"}</small>)}</td>
        </tr>)}</tbody>
      </table></div>
    </SettingsGroup> : null}
    {cache && personId ? <OptionalHiyori person={personId} disabled={busy !== null || running || retryBlocked} /> : null}
    <SettingsGroup title="安装缺少的运行环境">
      {unsealed ? <p className="settings-status">只有完整安装版能安装 SoVITS 的运行环境。CPU 和 GPU 使用同一套环境。</p> : <>
        <p>SoVITS CPU / GPU 共用环境</p>
        <p className="settings-status">环境包含 PyTorch CUDA 12.8 和 cuDNN 9.10.2（仅用 CPU 也会准备），不修改系统 Python 或显卡驱动。</p>
        <p className="settings-status deps-terms">安装前，请阅读并确认你有权且同意适用的第三方条款：
          <a href="https://github.com/pytorch/pytorch/blob/v2.10.0/LICENSE" target="_blank" rel="noreferrer">PyTorch</a>
          <a href="https://docs.nvidia.com/cuda/archive/12.8.0/eula/index.html" target="_blank" rel="noreferrer">CUDA</a>
          <a href="https://docs.nvidia.com/deeplearning/cudnn/backend/v9.10.2/reference/eula.html" target="_blank" rel="noreferrer">cuDNN</a>
        </p>
        <button className="settings-button" type="button" disabled={busy !== null || running || retryBlocked || !personId} onClick={() => void run("start")}>
          <Download size={16} aria-hidden="true" />{job?.phase === "failed" && !retryBlocked ? "重试安装" : "安装运行环境"}
        </button>
        {running ? <p role="status" className="deps-notice">正在后台安装运行环境，离开设置页不会中断任务。</p> : null}
        {job?.phase === "succeeded" ? <p role="status" className="deps-notice">运行环境已准备好，语音合成还没测试。如需启用新环境，请重启易辰。</p> : null}
        {job?.phase === "failed" ? <div role="alert" className="deps-warning">
          {job.code === "maintenance.dependencies.install_failed"
            ? <p>运行环境未安装完成。现有环境保留，可以根据日志处理后重试。</p>
            : <DependencyProblem problem={failure(job.code)} />}
        </div> : null}
        {jobError ? <div role="alert" className="deps-warning"><DependencyProblem problem={jobError} /></div> : null}
        {job ? <DependencyTerminal job={job} /> : null}
      </>}
    </SettingsGroup>
  </div>;
}
