import { LoaderCircle, RefreshCw, Save, Search, Trash2 } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { runtimeErrorText } from "../../../core/runtime-error-text.js";
import type { LlmWorkbenchRuntimePort, LlmWorkbenchWebManagementSnapshot } from "../../../platform/llm-workbench-runtime.js";
import { settingsDiagnosticCode } from "../settings-diagnostic.js";
import { LlmSettingsNotice } from "./shared.js";

type SearchDraft = Pick<
  LlmWorkbenchWebManagementSnapshot,
  | "backend"
  | "default_limit"
  | "default_region"
  | "default_safesearch"
  | "default_time_range"
  | "request_timeout_seconds"
>;

function searchDraft(snapshot: LlmWorkbenchWebManagementSnapshot): SearchDraft {
  return {
    backend: snapshot.backend,
    default_limit: snapshot.default_limit,
    default_region: snapshot.default_region,
    default_safesearch: snapshot.default_safesearch,
    default_time_range: snapshot.default_time_range,
    request_timeout_seconds: snapshot.request_timeout_seconds,
  };
}

const SEARCH_WRITE_REJECTIONS = new Set([
  "llm.workbench.web.settings_conflict",
  "llm.workbench.web.request_invalid",
  "llm.workbench.web.credential_conflict",
  "llm.workbench.web.credential_not_supported",
  "llm.workbench.web.active_tasks",
  "llm.workbench.web.rebuild_failed",
  "llm.workbench.web.unavailable",
]);

export function SearchSection({
  runtime,
  refreshToken,
}: Readonly<{
  runtime: LlmWorkbenchRuntimePort;
  refreshToken: number;
}>) {
  const [snapshot, setSnapshot] =
    useState<LlmWorkbenchWebManagementSnapshot | null>(null);
  const [draft, setDraft] = useState<SearchDraft | null>(null);
  const [credential, setCredential] = useState("");
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [notice, setNotice] = useState<Readonly<{
    kind: "error" | "success";
    text: string;
    code?: string | null;
  }> | null>(null);
  const [refreshRetainedDraft, setRefreshRetainedDraft] = useState(false);
  const [reconciliationRequired, setReconciliationRequired] = useState(false);
  const readEpoch = useRef(0);
  const applyInFlight = useRef(false);
  const mounted = useRef(true);
  const runtimeRef = useRef(runtime);
  runtimeRef.current = runtime;
  const currentSearch = useRef({ snapshot, draft, credential, reconciliationRequired });
  currentSearch.current = { snapshot, draft, credential, reconciliationRequired };
  const policyDirty = snapshot !== null && draft !== null &&
    JSON.stringify(draft) !== JSON.stringify(searchDraft(snapshot));
  const credentialDirty = draft?.backend === "deepseek_api" && credential.length > 0;

  useEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);

  useEffect(() => {
    void refreshToken;
    let active = true;
    const epoch = ++readEpoch.current;
    if (applyInFlight.current) return;
    setLoading(true);
    if (!currentSearch.current.reconciliationRequired) setNotice(null);
    void runtime
      .webManagementSnapshot()
      .then((next) => {
        if (!active || epoch !== readEpoch.current) return;
        const current = currentSearch.current;
        if (current.reconciliationRequired || current.credential || (current.draft !== null && current.snapshot !== null &&
          JSON.stringify(current.draft) !== JSON.stringify(searchDraft(current.snapshot)))) {
          setRefreshRetainedDraft(true);
          return;
        }
        setSnapshot(next);
        setDraft(searchDraft(next));
        setCredential("");
        setRefreshRetainedDraft(false);
      })
      .catch((cause: unknown) => {
        if (active && epoch === readEpoch.current) {
          setNotice({
            kind: "error",
            text: runtimeErrorText(cause, "搜索设置读取失败"),
            code: settingsDiagnosticCode(cause),
          });
        }
      })
      .finally(() => {
        if (active && epoch === readEpoch.current) setLoading(false);
      });
    return () => {
      active = false;
    };
  }, [refreshToken, runtime]);

  const saveSearch = async (clear = false) => {
    if (snapshot === null || draft === null || applyInFlight.current || reconciliationRequired) return;
    const submitted = { ...draft };
    const submittedCredential = submitted.backend === "deepseek_api" ? credential : "";
    if (!clear && (!Number.isInteger(submitted.default_limit) || submitted.default_limit < 1 ||
      submitted.default_limit > 20 || !Number.isFinite(submitted.request_timeout_seconds) ||
      submitted.request_timeout_seconds < 2 || submitted.request_timeout_seconds > 60)) {
      setNotice({ kind: "error", text: "请检查结果数（1 到 20）和超时（2 到 60 秒）。" });
      return;
    }
    if (!clear && submittedCredential.length > 0 && !submittedCredential.trim()) {
      setNotice({ kind: "error", text: "API Key 不能只包含空白字符。" });
      return;
    }
    if (!clear && !policyDirty && !submittedCredential) return;
    applyInFlight.current = true;
    readEpoch.current += 1;
    setLoading(false);
    setSaving(true);
    setNotice(null);
    const isCurrent = () => mounted.current && runtimeRef.current === runtime;
    let confirmed = snapshot;
    let policySaved = false;
    let stage: "policy" | "credential" = clear || !policyDirty ? "credential" : "policy";
    const applyMutation = async (mutation: Parameters<LlmWorkbenchRuntimePort["webManagementApply"]>[1]) => {
      const result = await runtime.webManagementApply(confirmed.revision, mutation);
      if (!isCurrent()) return false;
      const next = result.snapshot;
      const expectedPolicy = mutation.mutation_kind === "replace_policy" ? submitted : searchDraft(confirmed);
      if (result.schema_version !== "1.0" || result.operation !== "llm.management.web.apply.result" ||
        !["applied", "no-change"].includes(result.disposition) || result.effect_boundary !== "zero-active-rebuild" ||
        !next || !Number.isSafeInteger(next.revision) || next.revision < confirmed.revision ||
        JSON.stringify(searchDraft(next)) !== JSON.stringify(expectedPolicy) ||
        (mutation.mutation_kind !== "replace_policy" &&
          (next.credential_present !== (mutation.mutation_kind === "set_credential") ||
            !Number.isSafeInteger(next.credential_generation) || next.credential_generation < confirmed.credential_generation))) {
        throw new Error("search-save-unconfirmed");
      }
      confirmed = next;
      return true;
    };
    try {
      if (clear) {
        if (!await applyMutation({ mutation_kind: "clear_credential", expected_credential_generation: confirmed.credential_generation })) return;
      } else {
        if (policyDirty) {
          if (!await applyMutation({ mutation_kind: "replace_policy", ...submitted })) return;
          policySaved = true;
        }
        if (submittedCredential) {
          stage = "credential";
          if (!await applyMutation({
            mutation_kind: "set_credential",
            expected_credential_generation: confirmed.credential_generation,
            credential_value: submittedCredential,
          })) return;
        }
      }
      setSnapshot(confirmed);
      if (!clear) setDraft(searchDraft(confirmed));
      if (clear || submittedCredential) setCredential("");
      setRefreshRetainedDraft(false);
      setNotice(!clear && confirmed.backend === "deepseek_api" && !confirmed.credential_present
        ? { kind: "error", text: "搜索设置已保存，但尚未配置 API Key；请输入后再保存。" }
        : { kind: "success", text: clear ? "搜索凭据已清除" : "搜索设置已保存" });
    } catch (cause: unknown) {
      if (!isCurrent()) return;
      const code = settingsDiagnosticCode(cause);
      const rejected = code !== null && SEARCH_WRITE_REJECTIONS.has(code);
      setSnapshot(confirmed);
      setReconciliationRequired(!rejected || code === "llm.workbench.web.settings_conflict" || code === "llm.workbench.web.credential_conflict");
      const partial = policySaved && stage === "credential";
      setNotice({
        kind: "error",
        text: rejected
          ? `${partial ? "搜索设置已保存，但凭据未保存。" : ""}${runtimeErrorText(cause, "搜索设置未保存，输入已保留。")}`
          : `${partial ? "搜索设置已保存，但凭据提交结果尚未确认。" : "提交结果尚未确认。"}请先核对保存状态；输入已保留，不会自动重提。`,
        code: rejected || code === "llm.workbench.web.persisted_rebuild_failed" || code === "llm.workbench.web.apply_failed" ? code : null,
      });
    } finally {
      applyInFlight.current = false;
      if (isCurrent()) setSaving(false);
    }
  };

  const reconcile = async () => {
    if (applyInFlight.current) return;
    applyInFlight.current = true;
    readEpoch.current += 1;
    setLoading(false);
    setSaving(true);
    const isCurrent = () => mounted.current && runtimeRef.current === runtime;
    try {
      const next = await runtime.webManagementSnapshot();
      if (!isCurrent()) return;
      setSnapshot(next);
      setReconciliationRequired(false);
      setRefreshRetainedDraft(false);
      setNotice({ kind: "success", text: "已读取当前设置，请核对保留的输入后再保存。" });
    } catch {
      if (isCurrent()) setNotice({ kind: "error", text: "保存状态读取失败，输入已保留；尚未确认的提交不会自动重提。" });
    } finally {
      applyInFlight.current = false;
      if (isCurrent()) setSaving(false);
    }
  };

  const selectBackend = (backend: SearchDraft["backend"]) => {
    if (draft === null || applyInFlight.current) return;
    setDraft({ ...draft, backend });
    if (!reconciliationRequired) setNotice(null);
  };

  const clearCredential = () => {
    if (
      snapshot === null ||
      applyInFlight.current || reconciliationRequired ||
      draft?.backend !== snapshot.backend ||
      snapshot.backend !== "deepseek_api" ||
      !snapshot.credential_present ||
      (typeof window !== "undefined" &&
        !window.confirm("确定清除当前搜索凭据吗？"))
    ) {
      return;
    }
    void saveSearch(true);
  };

  return (
    <div className="llm-settings__sections llm-settings__simple-page" data-settings-dirty={policyDirty || credential.length > 0 || reconciliationRequired} data-settings-pending={saving}>
      <section className="settings-group llm-settings__section">
        <header>
          <div>
            <h3>联网搜索</h3>
            <p>没有正在运行的任务和 OCR 作业时才能保存。</p>
          </div>
          <Search size={19} aria-hidden="true" />
        </header>
        {notice === null ? null : (
          <LlmSettingsNotice kind={notice.kind} code={notice.code ?? null}>
            {notice.text}
          </LlmSettingsNotice>
        )}
        {refreshRetainedDraft ? (
          <LlmSettingsNotice kind="info">刷新没有替换未保存的搜索设置或密钥。保存时仍会校验原设置版本。</LlmSettingsNotice>
        ) : null}
        {loading && snapshot === null ? (
          <div className="llm-settings__placeholder" role="status">
            <LoaderCircle size={17} className="spin" aria-hidden="true" />
            正在读取搜索设置
          </div>
        ) : snapshot === null || draft === null ? null : (
          <div className="llm-settings__search-form">
            <fieldset className="llm-settings__choice-fieldset">
              <legend>搜索服务</legend>
              <div className="llm-settings__choice-grid">
                <label className="llm-settings__choice">
                  <input
                    type="radio"
                    name="search-backend"
                    checked={draft.backend === "local_no_api"}
                    disabled={saving}
                    onChange={() => selectBackend("local_no_api")}
                  />
                  <span>
                    <strong>360 搜索</strong>
                    <small>无需 API 密钥，默认使用</small>
                  </span>
                </label>
                <label className="llm-settings__choice">
                  <input
                    type="radio"
                    name="search-backend"
                    checked={draft.backend === "deepseek_api"}
                    disabled={saving}
                    onChange={() => selectBackend("deepseek_api")}
                  />
                  <span>
                    <strong>DeepSeek Search API</strong>
                    <small>使用自己的 API Key</small>
                  </span>
                </label>
              </div>
            </fieldset>
            <div className="settings-field-grid llm-settings__form-grid">
              <label className="settings-field llm-settings__field">
                <span>默认结果数</span>
                <input
                  type="number"
                  min={1}
                  max={20}
                  value={draft.default_limit}
                  disabled={saving}
                  onChange={(event) => {
                    if (applyInFlight.current) return;
                    if (!reconciliationRequired) setNotice(null);
                    setDraft({ ...draft, default_limit: Number(event.target.value) });
                  }}
                />
              </label>
              <label className="settings-field llm-settings__field">
                <span>请求超时（秒）</span>
                <input
                  type="number"
                  min={2}
                  max={60}
                  step={1}
                  value={draft.request_timeout_seconds}
                  disabled={saving}
                  onChange={(event) => {
                    if (applyInFlight.current) return;
                    if (!reconciliationRequired) setNotice(null);
                    setDraft({ ...draft, request_timeout_seconds: Number(event.target.value) });
                  }}
                />
              </label>
            </div>
            {draft.backend === "deepseek_api" ? (
              <div className="llm-settings__credential-row">
                <label className="settings-field llm-settings__field">
                  <span>DeepSeek API Key</span>
                  <input
                    type="password"
                    value={credential}
                    disabled={saving}
                    placeholder="留空保留已保存的密钥"
                    autoComplete="off"
                    onChange={(event) => {
                      if (applyInFlight.current) return;
                      setCredential(event.target.value);
                      if (!reconciliationRequired) setNotice(null);
                    }}
                  />
                  <small>留空保留已保存的密钥；尚未配置时需填写</small>
                </label>
                <button
                  type="button"
                  disabled={saving || reconciliationRequired || snapshot.backend !== "deepseek_api" || !snapshot.credential_present}
                  aria-busy={saving}
                  onClick={clearCredential}
                >
                  <Trash2 size={15} aria-hidden="true" />
                  清除凭据
                </button>
              </div>
            ) : null}
            <div className="settings-actions llm-settings__action-row">
              <span>
                设置版本 r{snapshot.revision} ·{" "}
                {reconciliationRequired ? "设置待核对" : policyDirty
                  ? draft.backend !== snapshot.backend ? "搜索服务尚未保存" : "搜索设置尚未保存"
                  : snapshot.availability === "available"
                    ? "可用"
                    : "待配置 API Key"}
              </span>
              {policyDirty || credential ? (
                <button type="button" className="llm-settings__secondary-action" disabled={saving}
                  onClick={() => {
                    setDraft(searchDraft(snapshot));
                    setCredential("");
                    if (!reconciliationRequired) setNotice(null);
                    setRefreshRetainedDraft(false);
                  }}>放弃搜索设置修改</button>
              ) : null}
              {reconciliationRequired ? (
                <button type="button" className="llm-settings__secondary-action" disabled={saving} onClick={() => void reconcile()}>
                  <RefreshCw size={15} aria-hidden="true" />
                  核对保存状态
                </button>
              ) : null}
              <button
                type="button"
                disabled={saving || reconciliationRequired || (!policyDirty && !credentialDirty)}
                onClick={() => void saveSearch()}
                aria-busy={saving}
              >
                <Save size={15} aria-hidden="true" />
                保存搜索设置
              </button>
            </div>
          </div>
        )}
      </section>
    </div>
  );
}
