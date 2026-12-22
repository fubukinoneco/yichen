import { LoaderCircle, RefreshCw, Save } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { llmWorkbenchErrorText, runtimeErrorText } from "../../../core/runtime-error-text.js";
import type { LlmWorkbenchOcrCatalogSnapshot, LlmWorkbenchOcrModelDescriptor, LlmWorkbenchOcrSettings, LlmWorkbenchRuntimePort } from "../../../platform/llm-workbench-runtime.js";
import { LlmSettingsNotice } from "./shared.js";

export function useWorkbenchOcrSettings(runtime: LlmWorkbenchRuntimePort, active: boolean, refreshToken: number) {
  const [settings, setSettings] = useState<LlmWorkbenchOcrSettings | null>(null);
  const [catalog, setCatalog] = useState<LlmWorkbenchOcrCatalogSnapshot | null>(null);
  const [enabledEdit, setEnabledEdit] = useState<boolean | null>(null);
  const [savedModel, setSavedModel] = useState("");
  const [modelEdit, setModelEdit] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [needsRead, setNeedsRead] = useState(false);
  const epoch = useRef(0);
  const lastRevision = useRef(0);

  useEffect(() => {
    if (!active) return;
    const current = ++epoch.current;
    setLoading(true);
    void Promise.all([runtime.ocrSettings(), runtime.ocrCatalog(), runtime.ocrDefault()])
      .then(([next, nextCatalog, route]) => {
        if (current !== epoch.current) return;
        if (!Number.isSafeInteger(next.revision) || next.revision < lastRevision.current || typeof next.enabled !== "boolean" ||
            !route.default_engine_id) throw new Error("unconfirmed-ocr-settings");
        lastRevision.current = next.revision;
        setSettings(next);
        setEnabledEdit((old) => old === next.enabled ? null : old);
        setSavedModel(route.default_engine_id);
        setModelEdit((old) => old === route.default_engine_id ? null : old);
        setCatalog(nextCatalog);
        setNeedsRead(false);
        setError(null);
      })
      .catch((cause: unknown) => {
        if (current !== epoch.current) return;
        setNeedsRead(true);
        setError(runtimeErrorText(cause, "暂时无法读取文字识别设置"));
      })
      .finally(() => {
        if (current === epoch.current) setLoading(false);
      });
    return () => { epoch.current++; };
  }, [active, refreshToken, runtime]);

  const model = modelEdit ?? savedModel;
  const value = enabledEdit ?? settings?.enabled ?? null;
  const ready = settings !== null && !needsRead && !loading;
  const modelAvailable = catalog?.models.some((item) => item.model_id === model && item.availability === "available");
  async function write(change: "model" | "enabled") {
    if (!ready || (change === "model" ? modelEdit === null || !modelAvailable : enabledEdit === null)) return false;
    const current = epoch.current;
    setError(null);
    try {
      if (change === "model") {
        const route = await runtime.ocrDefault(model);
        if (current !== epoch.current) return false;
        if (route.default_engine_id !== model) throw new Error("unconfirmed-ocr-route");
        setSavedModel(route.default_engine_id);
        setModelEdit(null);
      } else {
        const next = await runtime.updateOcrSettings(settings.revision, enabledEdit!);
        if (current !== epoch.current) return false;
        if (next.protocol !== settings.protocol || next.revision !== settings.revision + 1 || next.enabled !== enabledEdit) {
          throw new Error("unconfirmed-ocr-settings");
        }
        lastRevision.current = next.revision;
        setSettings(next);
        setEnabledEdit(null);
      }
      return true;
    } catch (cause: unknown) {
      if (current === epoch.current) {
        setError(runtimeErrorText(cause, "还不能确认文字识别设置是否已保存，请刷新核对。"));
        setNeedsRead(true);
      }
      return false;
    }
  }
  return {
    settings, loading, catalog, error, value, model, modelDirty: modelEdit !== null, enabledDirty: enabledEdit !== null,
    canSaveModel: ready && modelEdit !== null && modelAvailable === true, canSaveEnabled: ready && enabledEdit !== null,
    saveModel: () => write("model"), saveEnabled: () => write("enabled"),
    editEnabled: (enabled: boolean) => { setEnabledEdit(enabled === settings?.enabled ? null : enabled); if (!needsRead) setError(null); },
    editModel: (id: string) => { setModelEdit(id === savedModel ? null : id); if (!needsRead) setError(null); },
    discard: () => { setEnabledEdit(null); setModelEdit(null); if (!needsRead) setError(null); },
  };
}

export function OcrSection({ editor, disabled }: Readonly<{ editor: ReturnType<typeof useWorkbenchOcrSettings>; disabled: boolean }>) {
  const { settings, loading, catalog, error, value, model } = editor;
  return (
    <div className="llm-settings__model-voice" role="group" aria-label="工作台文字识别（OCR）">
        {error === null ? null : (
          <LlmSettingsNotice kind="error">{error}</LlmSettingsNotice>
        )}
        {loading && settings === null ? (
          <div className="llm-settings__placeholder" role="status">
            <LoaderCircle size={17} className="spin" aria-hidden="true" />
            正在读取文字识别设置
          </div>
        ) : settings === null || value === null ? (
          <div className="llm-settings__placeholder" role="status">
            <strong>当前无法读取文字识别设置</strong>
            <span>请稍后刷新。</span>
          </div>
        ) : (
          <div className="llm-settings__ocr-control">
            <label className="llm-settings__choice">
              <input
                type="checkbox"
                checked={value}
                disabled={disabled || loading}
                onChange={(event) => editor.editEnabled(event.target.checked)}
              />
              <span>启用本地文字识别（OCR）</span>
            </label>
            <label className="settings-field llm-settings__field">
              <span>文字识别模型（OCR）</span>
              <select value={model} disabled={disabled || loading || !value}
                onChange={(event) => editor.editModel(event.target.value)}>
                {!catalog?.models.some((item) => item.model_id === model) ? <option value={model}>当前模型不可用</option> : null}
                {catalog?.models.map((item) => <option key={item.model_id} value={item.model_id} disabled={item.availability !== "available"}>
                  {item.display_name}{item.availability === "available" ? "" : "（当前不可用）"}
                </option>)}
              </select>
            </label>
          </div>
        )}
    </div>
  );
}

export function OcrModelPolicy({
  model,
  runtime,
  onUpdated,
}: Readonly<{
  model: LlmWorkbenchOcrModelDescriptor;
  runtime: LlmWorkbenchRuntimePort;
  onUpdated: (model: LlmWorkbenchOcrModelDescriptor) => void;
}>) {
  const [policy, setPolicy] = useState(model.policy);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const baseline = useRef(model.policy);
  const currentPolicy = useRef(policy);
  currentPolicy.current = policy;
  const [policyConflict, setPolicyConflict] = useState(false);
  const savingRef = useRef(false);
  useEffect(() => {
    if (savingRef.current) return;
    if (JSON.stringify(currentPolicy.current) !== JSON.stringify(baseline.current)) {
      setPolicyConflict(model.policy.policy_revision !== baseline.current.policy_revision);
      return;
    }
    baseline.current = model.policy;
    setPolicy(model.policy);
    setPolicyConflict(false);
  }, [model]);
  const save = async () => {
    if (savingRef.current || policyConflict) return;
    savingRef.current = true;
    setSaving(true);
    setError(null);
    try {
      const next = await runtime.updateOcrPolicy({
          model_id: model.model_id,
          expected_revision: baseline.current.policy_revision,
          timeout_ms: policy.timeout_ms,
          max_input_bytes: policy.max_input_bytes,
          max_output_bytes: policy.max_output_bytes,
          max_rss_bytes: policy.max_rss_bytes,
        });
      baseline.current = next.policy;
      setPolicy(next.policy);
      onUpdated(next);
    } catch (cause: unknown) {
      setError(runtimeErrorText(cause, "OCR 策略保存失败"));
    } finally {
      savingRef.current = false;
      setSaving(false);
    }
  };
  const dirty = JSON.stringify(policy) !== JSON.stringify(baseline.current);
  return (
    <article className="llm-settings__ocr-model" data-settings-dirty={dirty}>
      <header>
        <div>
          <strong>{model.display_name}</strong>
          <small>
            {model.device.toUpperCase()} · r{model.policy.policy_revision}
          </small>
        </div>
        <span data-state={model.availability}>
          {model.availability === "available"
            ? "可用"
            : model.availability === "degraded"
              ? "降级"
              : "不可用"}
        </span>
      </header>
      <p>{llmWorkbenchErrorText(model.reason_code, model.detail)}</p>
      {error === null ? null : (
        <LlmSettingsNotice kind="error">{error}</LlmSettingsNotice>
      )}
      {policyConflict ? <LlmSettingsNotice kind="info">OCR 策略版本已变化，未覆盖当前草稿。请重新读取后再保存。</LlmSettingsNotice> : null}
      <div className="settings-field-grid llm-settings__form-grid">
        <label className="settings-field llm-settings__field">
          <span>超时（毫秒）</span>
          <input
            type="number"
            min={1}
            max={model.config.max_timeout_ms}
            value={policy.timeout_ms}
            disabled={saving}
            onChange={(event) =>
              setPolicy({ ...policy, timeout_ms: Number(event.target.value) })
            }
          />
        </label>
        <label className="settings-field llm-settings__field">
          <span>最大输入（字节）</span>
          <input
            type="number"
            min={1}
            max={model.config.max_input_bytes}
            value={policy.max_input_bytes}
            disabled={saving}
            onChange={(event) =>
              setPolicy({
                ...policy,
                max_input_bytes: Number(event.target.value),
              })
            }
          />
        </label>
        <label className="settings-field llm-settings__field">
          <span>最大输出（字节）</span>
          <input
            type="number"
            min={1}
            max={model.config.max_output_bytes}
            value={policy.max_output_bytes}
            disabled={saving}
            onChange={(event) =>
              setPolicy({
                ...policy,
                max_output_bytes: Number(event.target.value),
              })
            }
          />
        </label>
        <label className="settings-field llm-settings__field">
          <span>最大内存（字节）</span>
          <input
            type="number"
            min={268435456}
            value={policy.max_rss_bytes}
            disabled={saving}
            onChange={(event) =>
              setPolicy({
                ...policy,
                max_rss_bytes: Number(event.target.value),
              })
            }
          />
        </label>
      </div>
      <div className="settings-actions llm-settings__action-row">
        <span>{model.license_spdx}</span>
        {dirty || policyConflict ? <button type="button" className="llm-settings__secondary-action" disabled={saving} onClick={() => {
          baseline.current = model.policy;
          setPolicy(model.policy);
          setPolicyConflict(false);
          setError(null);
        }}>重新读取策略</button> : null}
        <button
          type="button"
          disabled={saving || policyConflict}
          aria-busy={saving}
          onClick={() => void save()}
        >
          {saving ? (
            <LoaderCircle size={15} className="spin" aria-hidden="true" />
          ) : dirty ? (
            <Save size={15} aria-hidden="true" />
          ) : (
            <RefreshCw size={15} aria-hidden="true" />
          )}
          {saving
            ? "正在检测，可能需要一些时间"
            : dirty
              ? "保存并检测"
              : "重新检测"}
        </button>
      </div>
    </article>
  );
}
