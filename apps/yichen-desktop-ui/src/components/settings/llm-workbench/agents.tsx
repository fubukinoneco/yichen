import { RefreshCw, X } from "lucide-react";
import type { LlmWorkbenchModelOption } from "../../../platform/llm-workbench-runtime.js";
import type { ChildModelNotesEditor } from "./child-model-notes.js";
import type { WorkbenchControlFieldsProps } from "./execution.js";
import { optionDisplayName, ROLE_DEFINITIONS, roleSupportsOption } from "./shared.js";

function modelChannelLabel(label: string) {
  // The catalog's public label includes the shared channel in brackets; neither label is an ID for writes.
  const parts = /^(.+) \[([!-~]+)\]( \(\d+\))?$/u.exec(label);
  return parts === null ? { model: label, channel: "暂未收到连接信息" } : {
    model: `${parts[1]}${parts[3] ?? ""}`, channel: parts[2],
  };
}

export function ChildModelPermissions({ draft, saving, onUpdate, options, catalogAvailable, permissionsDisabled, notes }: WorkbenchControlFieldsProps & Readonly<{
  options: readonly LlmWorkbenchModelOption[];
  catalogAvailable: boolean;
  permissionsDisabled: boolean;
  notes?: ChildModelNotesEditor | undefined;
}>) {
  const children = options.filter((option) => roleSupportsOption(option, ROLE_DEFINITIONS[0]));
  const available = new Set(children.map((option) => option.model_option_ref));
  const missing = draft.allowedChildModelRefs.filter((ref) => !available.has(ref));
  const remove = (ref: string) => onUpdate({
    allowedChildModelRefs: draft.allowedChildModelRefs.filter((value) => value !== ref),
  });
  return (
    <div className="llm-settings__choice-fieldset">
      {notes === undefined ? null : <label className="llm-settings__child-switch">
        <input type="checkbox" role="switch" checked={notes.enabled} disabled={!notes.editable || saving}
          onChange={(event) => notes.toggle(event.target.checked)} />
        <span>启用子智能体</span>
      </label>}
      {children.length === 0 ? <p className="llm-settings__muted">{catalogAvailable ? "当前没有可选的对话模型。" : "暂不可读取模型目录。"}</p> : null}
      {children.length > 0 || (catalogAvailable && missing.length > 0) ? <table className="llm-settings__child-models">
        <thead><tr><th scope="col">许可</th><th scope="col">模型</th><th scope="col">服务连接</th>
          {notes === undefined ? null : <th scope="col">模型备注</th>}</tr></thead>
        <tbody>
          {children.map((option) => {
            const ref = option.model_option_ref;
            const name = optionDisplayName(option);
            const { model, channel } = modelChannelLabel(name);
            return <tr key={ref}>
              <td><input type="checkbox" aria-label={`许可使用 ${name}`} checked={draft.allowedChildModelRefs.includes(ref)}
                disabled={permissionsDisabled} onChange={(event) => {
                  if (event.target.checked) onUpdate({ allowedChildModelRefs: [...draft.allowedChildModelRefs, ref] });
                  else remove(ref);
                }} /></td>
              <th scope="row" title={ref}><strong>{model}</strong></th>
              <td>{channel}</td>
              {notes === undefined ? null : <td><input type="text" className="llm-settings__child-model-note"
                aria-label={`${name}的子智能体备注`} placeholder="用途备注" value={notes.value(ref)} disabled={!notes.editable || saving}
                onChange={(event) => notes.edit(ref, event.target.value)} /></td>}
            </tr>;
          })}
          {catalogAvailable ? missing.map((ref) => <tr key={ref}>
            <td><button type="button" className="settings-icon-button" title="移除" aria-label={`移除子模型 ${ref}`} disabled={permissionsDisabled}
              onClick={() => remove(ref)}><X size={15} aria-hidden="true" /></button></td>
            <th scope="row" title={ref}>{ref}<small>（不可用）</small></th>
            <td>暂未收到连接信息</td>{notes === undefined ? null : <td />}
          </tr>) : null}
        </tbody>
      </table> : null}
      {children.length > 0 && !draft.allowedChildModelRefs.some((ref) => available.has(ref)) ?
        <p className="llm-settings__muted">请先为子智能体选择可用模型，再启动子任务。</p> : null}
      {notes?.message == null ? null : <div className="settings-savebar llm-settings__child-notes-actions" aria-busy={notes.busy}>
        <span role="status">{notes.message}</span>
        <button type="button" className="settings-icon-button" aria-label="重新读取模型备注" title="重新读取子智能体设置"
          disabled={notes.busy || saving} onClick={notes.reload}><RefreshCw size={15} aria-hidden="true" /></button>
      </div>}
    </div>
  );
}

export function AgentsSection({ draft, saving, onUpdate }: WorkbenchControlFieldsProps) {
  return <section className="settings-group llm-settings__section">
    <header><h3>智能体显示</h3></header>
    <label className="settings-field llm-settings__field">
      <span>名称显示语言</span>
      <select value={draft.agentNameDisplayLocale} disabled={saving} onChange={(event) =>
        onUpdate({ agentNameDisplayLocale: event.target.value === "en" ? "en" : "zh-CN" })}>
        <option value="zh-CN">中文</option>
        <option value="en">English</option>
      </select>
    </label>
  </section>;
}
