import { Link2, Pencil, Plus, RefreshCw, Save, Trash2, Unlink2 } from "lucide-react";
import { useLayoutEffect, useRef, useState } from "react";
import type { InteractiveConversationRef } from "../../platform/interactive-conversation-runtime.js";
import {
  validInteractivePluginValue, type InteractivePlugin, type InteractivePluginChange, type InteractivePluginCollection,
  type InteractivePluginField, type InteractivePluginInstance, type InteractivePluginPageRuntime, type InteractivePluginRecord,
  type InteractivePluginPageContribution, type InteractivePluginSelection, type InteractivePluginSession, type InteractivePluginValue,
} from "../../platform/interactive-plugin-runtime.js";
import { LocalConfirmationForm } from "../../ui/confirmation-layer.js";
import { interactiveErrorCode } from "./interactive-session-state.js";
import "./interactive-plugin-page.css";

type PageProps = Readonly<{
  plugin: InteractivePlugin; runtime: InteractivePluginPageRuntime; pageId?: string;
  slot?: InteractivePluginPageContribution["slot"];
  scope: InteractiveConversationRef | null; scopeIdentity: string;
  readSelection: (scope: InteractiveConversationRef) => Promise<InteractivePluginSelection>;
}>;
type Draft = Readonly<{ recordId: string | null; fields: Readonly<Record<string, string | boolean>> }>;
type Lifetime = { instance: InteractivePluginInstance | null; writing: boolean };
const control = "interactive-session__control";
const pluginError = (code: string) => `conversation.framework.plugin_${code}`;
const instanceErrors = new Set([
  "access_denied", "not_enabled", "interactive_instance_unavailable", "interactive_page_unavailable",
  "dependency_not_enabled", "dependency_missing", "dependency_version_mismatch", "dependency_cycle",
  "dependency_check_limit", "dependency_unavailable", "dependency_component_owner_unavailable", "dependency_channel_owner_unavailable",
  "dependency_tool_group_owner_unavailable", "dependency_mcp_owner_unavailable", "dependency_skill_owner_unavailable",
  "component_adapter_unavailable", "compatibility_unverified", "compatibility_incompatible", "data_schema_unsupported",
].map(pluginError));
const inactiveMessage = "交互页面已失效。重新打开以确认当前状态。";

export function InteractivePluginPage(props: PageProps) {
  const [attempt, setAttempt] = useState(0);
  const { plugin, pageId } = props;
  const page = plugin.pages?.find((item) => item.page_id === pageId);
  const unavailable = !plugin.enabled || plugin.effective_state !== undefined && plugin.effective_state !== "available" ||
    (plugin.pages === undefined ? pageId !== undefined || props.slot !== undefined :
      page === undefined || page.slot !== (props.slot ?? "workbench_plugin") ||
      page.presentation_kind !== "declarative" || page.effective_state !== "available");
  if (unavailable) return <p role="status">交互页面不可用：{plugin.effective_reason ?? page?.effective_reason ?? "页面未接纳或已移除"}</p>;
  // Own the whole UI lifetime by page identity, not just the opening effect.
  // Switching pages discards drafts, filters, projections and pending result ownership.
  const key = JSON.stringify([plugin.plugin_id, plugin.package_digest, pageId ?? null, attempt]);
  return <PluginPageInstance key={key} {...props} reopen={() => setAttempt((value) => value + 1)} />;
}

function PluginPageInstance({ plugin, runtime, pageId, scope, scopeIdentity, readSelection, reopen, slot }: PageProps & Readonly<{ reopen: () => void }>) {
  const life = useRef<Lifetime | null>(null);
  const [instance, setInstance] = useState<InteractivePluginInstance | null>(null);
  const [failure, setFailure] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [collectionId, setCollectionId] = useState<string | null>(null);
  const [query, setQuery] = useState("");
  const [draft, setDraft] = useState<Draft | null>(null);
  const [remove, setRemove] = useState<string | null>(null);

  useLayoutEffect(() => {
    const lifetime: Lifetime = { instance: null, writing: false };
    life.current = lifetime;
    // A StrictMode effect replay releases the first mount before issuing IPC.
    void Promise.resolve().then(async () => {
      if (life.current !== lifetime) return;
      try {
        const opened = await (pageId === undefined ? runtime.open(plugin) : runtime.open(plugin, pageId));
        if (life.current !== lifetime) { void runtime.close(opened.instance_id).catch(() => {}); return; }
        lifetime.instance = opened;
        setInstance(opened);
      } catch (cause) {
        if (life.current === lifetime) setFailure(`无法打开交互页面（${interactiveErrorCode(cause)}）。`);
      }
    });
    return () => {
      if (life.current === lifetime) life.current = null;
      const owned = lifetime.instance;
      lifetime.instance = null;
      if (owned !== null) void runtime.close(owned.instance_id).catch(() => {});
    };
  }, [runtime, plugin.plugin_id, plugin.package_digest, pageId]);

  function invalidate(lifetime: Lifetime, message: string) {
    if (life.current !== lifetime) return;
    life.current = null;
    if (lifetime.instance !== null) void runtime.close(lifetime.instance.instance_id).catch(() => {});
    lifetime.instance = null;
    setInstance(null);
    setDraft(null);
    setRemove(null);
    setBusy(false);
    setFailure(message);
  }

  async function write(change: InteractivePluginChange) {
    const lifetime = life.current;
    if (instance === null || lifetime === null || lifetime.instance !== instance || lifetime.writing) return;
    lifetime.writing = true;
    setBusy(true);
    setError(null);
    try {
      const result = await runtime.update(instance, change);
      if (life.current !== lifetime) return;
      const current = { ...instance, ...result };
      lifetime.instance = current;
      setInstance(current);
      setDraft(null);
    } catch (cause) {
      if (life.current !== lifetime) return;
      const code = interactiveErrorCode(cause);
      if (code === pluginError("interactive_change_invalid")) setError("记录内容未通过校验。");
      else if (code === pluginError("interactive_data_capacity")) setError("插件数据已达到容量上限。");
      else if (code === pluginError("revision_conflict")) invalidate(lifetime, "记录已在别处更新。重新打开以读取当前记录。");
      else if (code === pluginError("interactive_data_unavailable")) invalidate(lifetime, "插件数据暂不可用。重新打开以确认当前状态。");
      else if (instanceErrors.has(code)) invalidate(lifetime, `${inactiveMessage}（${code}）`);
      else invalidate(lifetime, "保存结果未确认。重新打开核对当前记录，不要重复提交。");
    } finally {
      lifetime.writing = false;
      if (life.current === lifetime) setBusy(false);
    }
  }

  if (failure !== null) return <div className="interactive-plugins__body interactive-plugin-page">
    <p role="alert">{failure}</p>
    <button type="button" className={control} onClick={reopen}><RefreshCw size={15} aria-hidden="true" />重新打开页面</button>
  </div>;
  if (instance === null) return <p role="status">正在打开交互页面</p>;
  const { page } = instance;
  const collection = page.collections.find((item) => item.id === collectionId) ?? page.collections[0];
  if (collection === undefined) return <div className="interactive-plugins__body interactive-plugin-page">
    <header className="interactive-plugins__toolbar"><h2>{page.title}</h2></header>
    {page.description ? <p>{page.description}</p> : null}
  </div>;
  const filter = query.trim().toLocaleLowerCase();
  const records = instance.records.filter((row) => row.collection_id === collection.id);
  const visible = records.filter((row) => filter === "" || collection.fields.some((field) => {
    const value = valueOf(row, field.id);
    return value !== undefined && displayValue(field, value).toLocaleLowerCase().includes(filter);
  }));

  function edit(target?: InteractivePluginRecord) {
    if (life.current?.writing) return;
    const fields: [string, string | boolean][] = [];
    for (const field of collection!.fields) {
      const value = target === undefined ? undefined : valueOf(target, field.id);
      if (value !== undefined) fields.push([field.id, typeof value === "boolean" ? value : String(value)]);
      else if (field.kind === "checkbox" && field.required) fields.push([field.id, false]);
    }
    setError(null);
    setDraft({ recordId: target?.record_id ?? null, fields: Object.fromEntries(fields) });
  }

  function submit(currentDraft: Draft, target: InteractivePluginCollection) {
    const values: [string, InteractivePluginValue][] = [];
    for (const field of target.fields) {
      const input = Object.hasOwn(currentDraft.fields, field.id) ? currentDraft.fields[field.id] : undefined;
      const value = field.kind !== "number" ? input : input === "" || input === undefined ? undefined : Number(input);
      if (value === undefined || field.kind === "select" && value === "") {
        if (!field.required) continue;
      } else if (validInteractivePluginValue(field, value)) {
        values.push([field.id, value]);
        continue;
      }
      setError(`请核对「${field.label}」。`);
      return;
    }
    const next = Object.fromEntries(values);
    void write(currentDraft.recordId === null ? { kind: "create", collection_id: target.id, values: next }
      : { kind: "replace", record_id: currentDraft.recordId, values: next });
  }

  return <div className="interactive-plugins__body interactive-plugin-page"
    data-settings-pending={slot === undefined ? undefined : busy}
    data-settings-dirty={slot === undefined ? undefined : draft !== null || remove !== null}>
    <header className="interactive-plugins__toolbar"><h2>{page.title}</h2></header>
    {page.description ? <p>{page.description}</p> : null}
    {page.allow_conversation_context && scope !== null ? <PluginSessionProjection
      key={JSON.stringify([instance.instance_id, pageId ?? null, scopeIdentity, scope.project_id, scope.conversation_id])} instanceId={instance.instance_id}
      pluginId={plugin.plugin_id} scope={scope} runtime={runtime} readSelection={readSelection} onInvalid={() => {
        const lifetime = life.current;
        if (lifetime?.instance?.instance_id === instance.instance_id) invalidate(lifetime, inactiveMessage);
      }} /> : null}
    <section aria-label={collection.title}>
      <div className="interactive-plugins__toolbar interactive-plugin-page__tools">
        {page.collections.length > 1 ? <label className="interactive-dialog-field">记录集合
          <select value={collection.id} disabled={busy || draft !== null} onChange={(event) => {
            setCollectionId(event.currentTarget.value); setQuery(""); setError(null);
          }}>{page.collections.map((item) => <option key={item.id} value={item.id}>{item.title}</option>)}</select>
        </label> : <h2>{collection.title}</h2>}
        <label className="interactive-dialog-field">筛选记录<input type="search" value={query} maxLength={128}
          onChange={(event) => setQuery(event.currentTarget.value)} /></label>
        <button type="button" className={control} disabled={busy || draft !== null || instance.records.length >= 128}
          onClick={() => edit()}><Plus size={15} aria-hidden="true" />新建{collection.item_label}</button>
      </div>
      {error !== null ? <p role="alert">{error}</p> : null}
      {draft !== null ? <form className="interactive-plugin-page__form" onSubmit={(event) => { event.preventDefault(); submit(draft, collection); }}>
        <h3>{draft.recordId === null ? "新建" : "编辑"}{collection.item_label}</h3>
        {collection.fields.map((field) => <PluginField key={field.id} field={field} disabled={busy}
          value={Object.hasOwn(draft.fields, field.id) ? draft.fields[field.id] : undefined} onChange={(value) => {
            setDraft((current) => current === null ? null : { ...current, fields: { ...current.fields, [field.id]: value } });
          }} />)}
        <div className="interactive-plugins__actions">
          <button type="submit" className={control} disabled={busy} aria-busy={busy}><Save size={15} aria-hidden="true" />{busy ? "保存中" : "保存"}</button>
          <button type="button" className={control} disabled={busy} onClick={() => { setDraft(null); setError(null); }}>取消</button>
        </div>
      </form> : null}
      <p role="status" className="interactive-plugin-page__count">{filter === "" ? `${records.length} 条记录` : `${visible.length} / ${records.length} 条记录`}</p>
      <ul className="interactive-plugins__list">
        {visible.map((row, index) => <li key={row.record_id}>
          <div><dl className="interactive-plugin-page__record">
            {collection.fields.map((field) => {
              const value = valueOf(row, field.id);
              return <div key={field.id}><dt>{field.label}</dt><dd>{value === undefined ? "未填写" : displayValue(field, value)}</dd></div>;
            })}
          </dl></div>
          <div className="interactive-plugins__actions">
            <button type="button" className={control} title="编辑记录" aria-label={`编辑第 ${index + 1} 条记录`} disabled={busy || draft !== null}
              onClick={() => edit(row)}><Pencil size={15} aria-hidden="true" /></button>
            <button type="button" className={control} title="删除记录" aria-label={`删除第 ${index + 1} 条记录`} disabled={busy || draft !== null}
              onClick={() => { setError(null); setRemove(row.record_id); }}><Trash2 size={15} aria-hidden="true" /></button>
          </div>
        </li>)}
      </ul>
      {remove !== null ? <LocalConfirmationForm title="删除记录" icon={Trash2} busy={busy} disabled={false} error={null}
        onCancel={() => setRemove(null)} onConfirm={() => { setRemove(null); void write({ kind: "remove", record_id: remove }); }}>
        <p>删除此条{collection.item_label}？</p>
      </LocalConfirmationForm> : null}
    </section>
  </div>;
}

function valueOf(row: InteractivePluginRecord, fieldId: string): InteractivePluginValue | undefined {
  return Object.hasOwn(row.values, fieldId) ? row.values[fieldId] : undefined;
}

function displayValue(field: InteractivePluginField, value: InteractivePluginValue): string {
  if (field.kind === "select") return field.options.find((option) => option.value === value)?.label ?? "";
  return typeof value === "boolean" ? (value ? "是" : "否") : String(value);
}

function PluginField({ field, value, disabled, onChange }: Readonly<{
  field: InteractivePluginField; value: string | boolean | undefined; disabled: boolean; onChange: (value: string | boolean) => void;
}>) {
  const text = typeof value === "string" ? value : "";
  if (field.kind === "checkbox") return <label className="interactive-plugin-page__checkbox">
    <input type="checkbox" checked={value === true} disabled={disabled} onChange={(event) => onChange(event.currentTarget.checked)} />{field.label}
  </label>;
  return <label className="interactive-dialog-field">{field.label}
    {field.kind === "select" ? <select required={field.required} disabled={disabled} value={text} onChange={(event) => onChange(event.currentTarget.value)}>
      <option value="">未选择</option>{field.options.map((option) => <option key={option.value} value={option.value}>{option.label}</option>)}
    </select> : field.kind === "textarea" ? <textarea rows={4} maxLength={4096} required={field.required}
      disabled={disabled} value={text} onChange={(event) => onChange(event.currentTarget.value)} />
    : <input type={field.kind} maxLength={field.kind === "text" ? 4096 : undefined}
      step={field.kind === "number" ? "any" : undefined} required={field.required} disabled={disabled}
      value={text} onChange={(event) => onChange(event.currentTarget.value)} />}
  </label>;
}

function PluginSessionProjection({ instanceId, pluginId, scope, runtime, readSelection, onInvalid }: Readonly<{
  instanceId: string; pluginId: string; scope: InteractiveConversationRef; runtime: InteractivePluginPageRuntime;
  readSelection: PageProps["readSelection"]; onInvalid: () => void;
}>) {
  const [context, setContext] = useState<InteractivePluginSession | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const request = useRef<object | null>(null);
  useLayoutEffect(() => () => { request.current = null; }, []);

  async function projectSession() {
    if (request.current !== null) return;
    const token = {};
    request.current = token;
    setBusy(true);
    setError(null);
    try {
      const selection = await readSelection(scope);
      if (request.current !== token) return;
      if (!selection.plugin_ids.includes(pluginId)) { setError("当前对话未选用此插件。"); return; }
      try {
        const result = await runtime.session(instanceId, scope);
        if (request.current === token) setContext(result);
      } catch (cause) {
        if (request.current !== token) return;
        if (instanceErrors.has(interactiveErrorCode(cause))) onInvalid();
        else setError("无法关联当前对话。");
      }
    } catch {
      if (request.current === token) setError("无法核对当前对话的插件选用状态。");
    } finally {
      if (request.current === token) { request.current = null; setBusy(false); }
    }
  }

  return <div className="interactive-plugin-page__session">
    {context === null ? <button type="button" className={control} disabled={busy} aria-busy={busy} onClick={() => void projectSession()}>
      <Link2 size={15} aria-hidden="true" />{busy ? "关联中" : "关联当前对话"}
    </button> : <div className="interactive-plugins__actions">
      <span>当前对话：{context.project_title === null ? context.title : `${context.project_title} / ${context.title}`}</span>
      <button type="button" className={control} title="清除对话投影" aria-label="清除对话投影" onClick={() => setContext(null)}>
        <Unlink2 size={15} aria-hidden="true" />
      </button>
    </div>}
    {error === null ? null : <p role="alert">{error}</p>}
  </div>;
}
