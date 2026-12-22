import { LoaderCircle, Power, RotateCw, Save, ShieldAlert } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import { effectAttributes } from "../../../design/effects.js";
import { BackupRepairControls } from "./backup-repair-controls.js";
import {
  type BeichenRepairChannelCatalog,
  type BeichenRuntimeStatus,
  beichenRuntime,
  stableBeichenErrorCode,
} from "../../../platform/beichen-runtime.js";

export function BeichenRepairModeControl({
  disabled = false,
  onRequestRepair = async () => {
    await beichenRuntime.restart("repair");
  },
  onCompleted,
}: Readonly<{
  disabled?: boolean;
  onRequestRepair?: () => Promise<void>;
  onCompleted: () => void;
}>) {
  const [confirming, setConfirming] = useState(false);
  const [busy, setBusy] = useState(false);
  const [errorCode, setErrorCode] = useState<string | null>(null);
  const dialogRef = useRef<HTMLDialogElement>(null);

  useEffect(() => {
    const dialog = dialogRef.current;
    if (dialog === null) return;
    if (confirming && !dialog.open) dialog.showModal();
    if (!confirming && dialog.open) dialog.close();
  }, [confirming]);

  async function confirmRepairMode() {
    if (busy) return;
    setBusy(true);
    setErrorCode(null);
    try {
      await onRequestRepair();
      setConfirming(false);
      onCompleted();
    } catch (error: unknown) {
      setErrorCode(
        stableBeichenErrorCode(error, "beichen.repair_start_failed"),
      );
    } finally {
      setBusy(false);
    }
  }

  return (
    <>
      <button
        type="button"
        disabled={disabled || busy}
        onClick={() => {
          setErrorCode(null);
          setConfirming(true);
        }}
        {...effectAttributes("press_feedback")}
      >
        <ShieldAlert size={16} aria-hidden="true" />
        北辰安全修复模式
      </button>
      {confirming ? (
        <dialog
          ref={dialogRef}
          className="beichen-repair-confirmation"
          aria-labelledby="beichen-repair-confirmation-title"
          onCancel={(event) => {
            event.preventDefault();
            if (!busy) setConfirming(false);
          }}
        >
          <header>
            <ShieldAlert size={20} aria-hidden="true" />
            <h2 id="beichen-repair-confirmation-title">确认进入北辰安全修复模式</h2>
          </header>
          <p>
            北辰中枢会停止当前工作并进入临时修复环境。修复期间，正常对话、附件和语音功能不可用。
          </p>
          <p>仅在重新加载配置（热重载）无法恢复北辰中枢时使用此操作。</p>
          {errorCode === null ? null : (
            <p className="confirmation-error" role="alert">
              未能确认已进入北辰安全修复模式（错误码：{errorCode}）
            </p>
          )}
          <footer>
            <button
              type="button"
              disabled={busy}
              onClick={() => setConfirming(false)}
              {...effectAttributes("press_feedback")}
            >
              取消
            </button>
            <button
              type="button"
              disabled={busy}
              onClick={() => void confirmRepairMode()}
              {...effectAttributes("press_feedback")}
            >
              {busy ? (
                <LoaderCircle size={16} className="spin" aria-hidden="true" />
              ) : (
                <ShieldAlert size={16} aria-hidden="true" />
              )}
              确认进入修复模式
            </button>
          </footer>
        </dialog>
      ) : null}
    </>
  );
}

export function BeichenRepairStatus({
  status,
  restartState,
  restartErrorCode,
  disabled = false,
  onRefresh,
  onRestart,
}: Readonly<{
  status: BeichenRuntimeStatus;
  restartState: "idle" | "restarting" | "completed" | "failed";
  restartErrorCode: string | null;
  disabled?: boolean;
  onRefresh: () => void;
  onRestart: () => void;
}>) {
  const incident = status.incident;
  const diagnosticCode =
    incident?.diagnostic_code ??
    status.diagnostic_code ??
    "beichen.repair_mode_active";
  const [catalog, setCatalog] = useState<BeichenRepairChannelCatalog | null>(
    null,
  );
  const [catalogLoading, setCatalogLoading] = useState(true);
  const [catalogErrorCode, setCatalogErrorCode] = useState<string | null>(null);
  const [saveState, setSaveState] = useState<"idle" | "saving" | "saved">(
    "idle",
  );
  const [saveErrorCode, setSaveErrorCode] = useState<string | null>(null);
  const [templateId, setTemplateId] = useState("");
  const [baseUrl, setBaseUrl] = useState("");
  const [modelId, setModelId] = useState("");
  const [providerModel, setProviderModel] = useState("");
  const apiKeyRef = useRef<HTMLInputElement>(null);

  const applyCatalog = useCallback((next: BeichenRepairChannelCatalog) => {
    if (apiKeyRef.current !== null) {
      apiKeyRef.current.value = "";
    }
    setCatalog(next);
    const selected = next.selected_route;
    const template =
      next.templates.find(
        (candidate) => candidate.template_id === selected?.template_id,
      ) ?? next.templates[0];
    setTemplateId(selected?.template_id ?? template?.template_id ?? "");
    setBaseUrl(selected?.base_url ?? template?.default_base_url ?? "");
    setModelId(selected?.model_id ?? "");
    setProviderModel(selected?.provider_model ?? "");
  }, []);

  const loadCatalog = useCallback(async () => {
    setCatalogLoading(true);
    setCatalogErrorCode(null);
    try {
      applyCatalog(await beichenRuntime.repairChannelCatalog());
    } catch (error) {
      setCatalogErrorCode(
        stableBeichenErrorCode(
          error,
          "beichen.repair_channel_control_unavailable",
        ),
      );
    } finally {
      setCatalogLoading(false);
    }
  }, [applyCatalog]);

  useEffect(() => {
    let active = true;
    setCatalogLoading(true);
    setCatalogErrorCode(null);
    void beichenRuntime
      .repairChannelCatalog()
      .then((next) => {
        if (active) applyCatalog(next);
      })
      .catch((error) => {
        if (active) {
          setCatalogErrorCode(
            stableBeichenErrorCode(
              error,
              "beichen.repair_channel_control_unavailable",
            ),
          );
        }
      })
      .finally(() => {
        if (active) setCatalogLoading(false);
      });
    return () => {
      active = false;
      if (apiKeyRef.current !== null) apiKeyRef.current.value = "";
    };
  }, [applyCatalog]);

  const selectedTemplate = catalog?.templates.find(
    (template) => template.template_id === templateId,
  );
  const selectedKeyPresent =
    catalog?.selected_route?.template_id === templateId &&
    catalog.selected_route.api_key_present;

  const saveChannel = useCallback(async () => {
    const apiKeyInput = apiKeyRef.current;
    const apiKey = apiKeyInput?.value ?? "";
    setSaveState("saving");
    setSaveErrorCode(null);
    try {
      const next = await beichenRuntime.repairChannelSave({
        template_id: templateId,
        base_url: baseUrl,
        api_key: apiKey,
        model_id: modelId,
        provider_model: providerModel,
      });
      applyCatalog(next);
      setSaveState("saved");
    } catch (error) {
      setSaveState("idle");
      setSaveErrorCode(
        stableBeichenErrorCode(error, "beichen.repair_channel_save_failed"),
      );
    } finally {
      if (apiKeyInput !== null) apiKeyInput.value = "";
    }
  }, [applyCatalog, baseUrl, modelId, providerModel, templateId]);

  return (
    <section className="beichen-repair-panel" aria-label="北辰安全修复模式">
      <header>
        <div>
          <strong>已进入北辰安全修复模式</strong>
          <span>原始数据已隔离。临时修复环境本身不会覆盖原文件。</span>
        </div>
        <button
          type="button"
          aria-label="刷新北辰安全修复状态"
          data-tooltip="刷新状态"
          title="刷新北辰安全修复状态"
          onClick={() => {
            onRefresh();
            void loadCatalog();
          }}
          {...effectAttributes("press_feedback")}
        >
          <RotateCw size={16} aria-hidden="true" />
        </button>
      </header>
      <dl className="beichen-repair-diagnostics">
        <div>
          <dt>框架阶段</dt>
          <dd>{status.phase}</dd>
        </div>
        <div>
          <dt>启动阶段</dt>
          <dd>{status.bootstrap_stage ?? "暂未收到状态"}</dd>
        </div>
        <div>
          <dt>启动组件</dt>
          <dd>{status.bootstrap_component ?? "暂未收到状态"}</dd>
        </div>
        <div>
          <dt>进度序列</dt>
          <dd>{status.bootstrap_progress_sequence ?? "暂未收到状态"}</dd>
        </div>
        <div>
          <dt>错误码</dt>
          <dd>{diagnosticCode}</dd>
        </div>
        <div>
          <dt>故障组件</dt>
          <dd>{incident?.component ?? "未定位"}</dd>
        </div>
        <div>
          <dt>逻辑路径</dt>
          <dd>{incident?.logical_path ?? "未定位"}</dd>
        </div>
        <div>
          <dt>事件编号</dt>
          <dd>{incident?.incident_id ?? "尚未生成"}</dd>
        </div>
      </dl>
      <section
        className="beichen-repair-normal-retry"
        aria-label="验证原始数据并尝试退出修复模式"
      >
        <div>
          <strong>验证原始数据并尝试退出修复模式</strong>
          <span>
            系统会先停止临时修复环境，再加载并验证原始数据。只有正常启动成功后才清理临时环境；验证失败时保留隔离数据。
          </span>
        </div>
        <button
          type="button"
          disabled={disabled}
          onClick={onRestart}
          {...effectAttributes("press_feedback")}
        >
          {restartState === "restarting" ? (
            <LoaderCircle size={16} className="spin" aria-hidden="true" />
          ) : (
            <Power size={16} aria-hidden="true" />
          )}
          {restartState === "restarting"
            ? "正在验证原始数据"
            : "验证并尝试退出"}
        </button>
        {restartState === "failed" ? (
          <span role="alert">
            还不能确认是否已恢复正常模式（错误码：
            {restartErrorCode ?? "beichen.restart_failed"}）。请查看当前运行状态与事件。
          </span>
        ) : restartState === "completed" ? (
          <span role="status">重新启动请求已完成，正在读取最新状态</span>
        ) : null}
      </section>
      <BackupRepairControls scopeKey={`${status.person_id ?? ""}:${incident?.incident_id ?? ""}:${status.worker_generation ?? ""}`} disabled={disabled} />
      <section className="beichen-repair-channel" aria-label="修复用服务连接">
        <header>
          <strong>修复用服务连接</strong>
          <span>配置只保存到当前临时修复环境，密钥不会写入事件记录。</span>
        </header>
        {catalogLoading ? (
          <div className="beichen-repair-channel-status" role="status">
            <LoaderCircle size={16} className="spin" aria-hidden="true" />
            正在读取修复用服务连接
          </div>
        ) : catalogErrorCode !== null ? (
          <div className="beichen-repair-channel-status" role="alert">
            <strong>当前无法配置修复用服务连接</strong>
            <span>错误码：{catalogErrorCode}</span>
            <button
              type="button"
              onClick={() => void loadCatalog()}
              {...effectAttributes("press_feedback")}
            >
              <RotateCw size={16} aria-hidden="true" />
              重试
            </button>
          </div>
        ) : catalog === null || catalog.templates.length === 0 ? (
          <div className="beichen-repair-channel-status" role="alert">
            <strong>没有可用的修复用连接模板</strong>
            <span>
              错误码：
              {catalog?.diagnostic_code ??
                "beichen.repair_channel_resources_invalid"}
            </span>
          </div>
        ) : (
          <form
            className="beichen-repair-channel-form"
            onSubmit={(event) => {
              event.preventDefault();
              void saveChannel();
            }}
          >
            <label>
              <span>连接模板</span>
              <select
                value={templateId}
                disabled={saveState === "saving"}
                onChange={(event) => {
                  const nextId = event.currentTarget.value;
                  const template = catalog.templates.find(
                    (candidate) => candidate.template_id === nextId,
                  );
                  if (apiKeyRef.current !== null) {
                    apiKeyRef.current.value = "";
                  }
                  setSaveState("idle");
                  setSaveErrorCode(null);
                  setTemplateId(nextId);
                  setBaseUrl(template?.default_base_url ?? "");
                }}
              >
                {catalog.templates.map((template) => (
                  <option
                    key={template.template_id}
                    value={template.template_id}
                  >
                    {template.provider_id} ({template.adapter})
                  </option>
                ))}
              </select>
            </label>
            <label>
              <span>API 地址（Base URL）</span>
              <input
                type="url"
                value={baseUrl}
                required
                disabled={saveState === "saving"}
                autoComplete="off"
                onChange={(event) => setBaseUrl(event.currentTarget.value)}
              />
            </label>
            <label>
              <span>模型 ID</span>
              <input
                value={modelId}
                required
                maxLength={128}
                disabled={saveState === "saving"}
                autoComplete="off"
                onChange={(event) => setModelId(event.currentTarget.value)}
              />
            </label>
            <label>
              <span>服务商模型名</span>
              <input
                value={providerModel}
                required
                maxLength={256}
                disabled={saveState === "saving"}
                autoComplete="off"
                onChange={(event) =>
                  setProviderModel(event.currentTarget.value)
                }
              />
            </label>
            {selectedTemplate?.auth_kind === "bearer" ? (
              <label>
                <span>API 密钥</span>
                <input
                  ref={apiKeyRef}
                  type="password"
                  maxLength={8192}
                  required={!selectedKeyPresent}
                  disabled={saveState === "saving"}
                  autoComplete="new-password"
                  placeholder={
                    selectedKeyPresent ? "已保存；留空则保持不变" : ""
                  }
                />
              </label>
            ) : null}
            <div className="beichen-repair-channel-actions">
              <button
                type="submit"
                disabled={saveState === "saving"}
                {...effectAttributes("press_feedback")}
              >
                {saveState === "saving" ? (
                  <LoaderCircle size={16} className="spin" aria-hidden="true" />
                ) : (
                  <Save size={16} aria-hidden="true" />
                )}
                保存修复用连接
              </button>
              {saveErrorCode !== null ? (
                <span role="alert">还不能确认是否已保存。请先核对连接设置（错误码：{saveErrorCode}）。</span>
              ) : saveState === "saved" || catalog.conversation_available ? (
                <span role="status">修复用服务连接已配置</span>
              ) : null}
            </div>
          </form>
        )}
      </section>
      <p>
        配置连接后，北辰中枢（AI）可通过本机可用的工具调查。具体修补仍须在本机确认，并由负责原数据的模块执行。模块不可用时，仍可查看参考备份。
      </p>
    </section>
  );
}
