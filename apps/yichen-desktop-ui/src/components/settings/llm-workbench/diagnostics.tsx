import type { LlmWorkbenchControlSnapshot } from "../../../platform/llm-workbench-runtime.js";
import { ROLE_DEFINITIONS } from "./shared.js";

const nameStatus = {
  healthy: "正常",
  "main-exhausted": "主智能体名称已耗尽",
  "child-exhausted": "子智能体名称已耗尽",
  exhausted: "名称已耗尽",
} as const;

export function DiagnosticsSection({ snapshot }: Readonly<{ snapshot: LlmWorkbenchControlSnapshot }>) {
  const names = snapshot.name_catalog;
  const settings = snapshot.model_settings;
  return (
    <div className="llm-settings__sections">
      <section className="settings-group">
        <div className="settings-group-head"><h3>设置与模型目录</h3></div>
        <dl className="llm-settings__key-values">
          <div><dt>设置版本</dt><dd>{snapshot.settings.settings_revision}</dd></div>
          <div><dt>模型目录</dt><dd>{snapshot.model_options === null ? "未授权" : snapshot.model_options.catalog_revision}</dd></div>
        </dl>
      </section>
      <section className="settings-group llm-settings__section">
        <header><h3>智能体名称库</h3></header>
        <dl className="llm-settings__key-values">
          <div><dt>状态</dt><dd>{nameStatus[names.status] ?? "未知"}</dd></div>
          <div><dt>版本</dt><dd>{names.catalog_revision}</dd></div>
          <div><dt>可用的主智能体名称数</dt><dd>{names.available_main_names}</dd></div>
          <div><dt>可用的子智能体名称数</dt><dd>{names.available_child_names}</dd></div>
        </dl>
      </section>
      {settings === null ? null : (
        <details className="llm-settings__advanced">
          <summary>已保存但不用于当前任务选模的配置</summary>
          <dl className="llm-settings__key-values">
            {ROLE_DEFINITIONS.slice(1).map(({ key, label }) => (
              <div key={key}><dt>{label}</dt><dd>{settings.role_default_model_refs[key] ?? "未配置"}</dd></div>
            ))}
            <div><dt>默认推理选项标识</dt><dd>{settings.default_reasoning_option_ref}</dd></div>
            <div><dt>子模型选择策略</dt><dd>{settings.child_model_selection_policy}</dd></div>
          </dl>
        </details>
      )}
    </div>
  );
}
