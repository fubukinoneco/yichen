import { LoaderCircle, Plus, RefreshCw } from "lucide-react";
import { useEffect, useRef, useState, useSyncExternalStore } from "react";
import { effectAttributes } from "../../../design/effects.js";
import { beichenChannelsRuntime, type ChannelManagementPort } from "../../../platform/beichen-channels-runtime.js";
import type { LlmWorkbenchProviderChannelProjection } from "../../../platform/llm-workbench-runtime.js";
import { LocalConfirmationLayer } from "../../../ui/confirmation-layer.js";
import { CHANNEL_ROLE_OPTIONS, type ProviderChannelRole } from "../llm-workbench/provider-draft.js";
import { ProviderChannelEditor } from "../llm-workbench/provider-editor.js";
import { ProviderChannelEditSession, beichenRoleChannels } from "../llm-workbench/provider-session.js";
import { LlmSettingsNotice, modelRoleDefinition } from "../llm-workbench/shared.js";
import { SettingsGroup } from "../shared/settings-primitives.js";
import "../llm-workbench-settings.css";

type ChannelDecision = Readonly<{ title: string; summary: string; label: string; destructive?: boolean; run: () => void }>;

function channelState(row: LlmWorkbenchProviderChannelProjection): string {
  if (row.unavailable_reason === "credential-missing") return "缺少密钥";
  if (row.unavailable_reason === "deployment-deferred") return "暂不部署";
  if (row.channel.models.length === 0) return "未配置模型";
  return row.routable ? "可用" : "当前不可用";
}

export function BeichenChannelSettings({ role, runtime = beichenChannelsRuntime }: Readonly<{
  role: ProviderChannelRole;
  runtime?: ChannelManagementPort;
}>) {
  const [editor] = useState(() => new ProviderChannelEditSession(undefined, "beichen", role));
  const state = useSyncExternalStore(editor.subscribe, editor.getSnapshot, editor.getSnapshot);
  const [loading, setLoading] = useState(true);
  const [decision, setDecision] = useState<ChannelDecision | null>(null);
  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    void editor.load(runtime).finally(() => { if (mounted.current) setLoading(false); });
    return () => { mounted.current = false; };
  }, [editor, runtime]);
  const ocr = role === "ocr";
  const definition = ocr ? { key: "ocr", operation: "ocr", label: "文字识别模型（OCR）" } : modelRoleDefinition(role);
  const serviceLabel = ocr ? "文字识别服务（OCR）" : CHANNEL_ROLE_OPTIONS.find(([key]) => key === role)?.[1] ?? "模型服务";
  const activeRole = role === "vision" ? { ...definition, operation: "image_understanding" } : definition;
  const channels = beichenRoleChannels(state.catalog, role);
  const { busy, locked, dirty, editingNew, projection, draft } = state;
  const probe = role === "image_generation" || role === "video_generation" || projection?.routable !== true ||
    projection.channel.system_managed ? undefined : runtime.providerManagementTest;

  const refresh = () => {
    if (loading || busy || locked) return;
    setLoading(true);
    void editor.load(runtime).finally(() => { if (mounted.current) setLoading(false); });
  };
  const afterDiscard = (run: () => void, reloading = false) => {
    if (busy || locked && !reloading) return;
    if (!dirty && !locked) run();
    else setDecision({
      title: "放弃未保存的修改？",
      summary: locked ? "重新读取已保存的设置不会撤销已经写入的内容。" : "此服务连接中未保存的修改将被放弃。",
      label: reloading ? "放弃并重新读取" : "放弃连接修改",
      run,
    });
  };
  const remove = () => {
    if (!projection || busy || locked || projection.channel.system_managed) return;
    setDecision({
      title: "删除服务连接？", summary: `连接“${projection.channel.channel_id}”将从北辰中枢的服务连接列表移除。`,
      label: "删除服务连接", destructive: true, run: () => { void editor.remove(runtime); },
    });
  };

  return <div className="beichen-channel-settings" data-settings-dirty={dirty || editingNew} data-settings-pending={busy || locked}>
    <SettingsGroup title={serviceLabel} actions={
      <button type="button" className="settings-icon-button" title="刷新服务连接列表" aria-label="刷新服务连接列表"
        disabled={loading || busy || locked} aria-busy={loading} onClick={refresh} {...effectAttributes("press_feedback")}>
        {loading ? <LoaderCircle size={16} className="spin" aria-hidden="true" /> : <RefreshCw size={16} aria-hidden="true" />}
      </button>
    }>
      {state.error === null ? null : <LlmSettingsNotice kind="error" code={state.diagnosticCode}>{state.error}</LlmSettingsNotice>}
      {state.notice === null ? null : <LlmSettingsNotice kind="success">{state.notice}</LlmSettingsNotice>}
      {state.catalog === null ? <p className="settings-status" role="status">{loading ? "正在读取北辰中枢的服务连接" : "无法读取北辰中枢的服务连接"}</p>
        : ocr ? <OcrChannelRows channels={channels} />
          : <div className="llm-settings__channel-layout">
            <aside className="llm-settings__channel-list" aria-label={`${serviceLabel}的连接列表`}>
              <div className="llm-settings__channel-list-header">
                <span>{channels.length} 个连接</span>
                <button type="button" className="settings-button" aria-label="新增服务连接" title="新增服务连接"
                  disabled={busy || locked} onClick={() => afterDiscard(() => editor.create())}>
                  <Plus size={15} aria-hidden="true" />新增
                </button>
              </div>
              {channels.length === 0 ? <p className="settings-status">尚未配置此类服务连接。</p> : (
                <div className="llm-settings__channel-items">
                  {channels.map((row) => <button key={row.channel.channel_id} type="button" className="llm-settings__channel-item"
                    aria-current={!editingNew && row.channel.channel_id === projection?.channel.channel_id ? "true" : undefined}
                    disabled={busy || locked} onClick={() => {
                      if (row.channel.channel_id !== projection?.channel.channel_id) afterDiscard(() => editor.select(role, row.channel.channel_id));
                    }} {...effectAttributes("press_feedback")}>
                    <span><strong>{row.channel.channel_id}</strong><small>{row.channel.provider_id} · {row.channel.adapter}</small></span>
                    <small>{row.channel.system_managed ? "系统 · " : ""}{channelState(row)}</small>
                  </button>)}
                </div>
              )}
            </aside>
            {draft === null ? <p className="llm-settings__provider-empty">选择或新增服务连接。</p> : (
              <ProviderChannelEditor key={projection?.channel.channel_id ?? "new"} profile="beichen" activeRole={activeRole}
                draft={draft} projection={projection} busy={busy} locked={locked} reconciliationRequired={state.reconciliationRequired}
                dirty={dirty} clearCredential={state.clearCredential} editingNew={editingNew} credentialValue={state.credentialValue}
                onChange={(next) => editor.edit(next)} onCredentialValue={(value) => editor.editCredential(value)}
                onSave={() => void editor.save(runtime)} onDelete={remove} onClearCredential={() => editor.toggleClearCredential()}
                onReload={() => afterDiscard(() => void editor.discardAndReload(runtime), true)}
                onCancelNew={() => afterDiscard(() => editor.select(role))} {...(probe === undefined ? {} : { onTest: probe })} />
            )}
          </div>}
    </SettingsGroup>
    {decision === null ? null : <LocalConfirmationLayer
      model={{ title: decision.title, summary: decision.summary, details: [], risk: decision.destructive ? "destructive" : "consequential",
        cancelLabel: "取消", confirmLabel: decision.label }}
      busy={false} error={null} onCancel={() => setDecision(null)} onConfirm={() => { setDecision(null); decision.run(); }} />}
  </div>;
}

function OcrChannelRows({ channels }: Readonly<{ channels: readonly LlmWorkbenchProviderChannelProjection[] }>) {
  if (channels.length === 0) return <p className="settings-status" role="status">尚无已登记的文字识别服务（OCR）。</p>;
  return <div className="settings-table-scroll"><table aria-label="文字识别服务（OCR）">
    <thead><tr><th scope="col">本机模型</th><th scope="col">设备</th><th scope="col">模型校验</th><th scope="col">状态</th></tr></thead>
    <tbody>{channels.map((row) => <tr key={row.channel.channel_id}>
      <td>{row.channel.models.map((model) => model.provider_model).join("、") || "未登记模型"}</td>
      <td>{typeof row.channel.options.device === "string" ? row.channel.options.device : "未读取"}</td>
      <td>{row.channel.options.model_presence === "verified" ? "已校验" : "未校验"}</td>
      <td>{channelState(row)}</td>
    </tr>)}</tbody>
  </table></div>;
}
