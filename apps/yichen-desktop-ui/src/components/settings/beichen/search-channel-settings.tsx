import { LoaderCircle, RefreshCw } from "lucide-react";
import { useEffect, useId, useRef, useState } from "react";
import {
  type BeichenChannelsRuntime,
  type BeichenSearchChannels,
  type BeichenSearchMutation,
  type SearchChannelId,
  type SearchChannelRow,
} from "../../../platform/beichen-channels-runtime.js";
import type { WorkbenchChannelCacheRuntime } from "../../../platform/llm-workbench-channel-cache.js";
import { LlmSettingsNotice } from "../llm-workbench/shared.js";
import { settingsDiagnosticCode } from "../settings-diagnostic.js";
import { SettingsSaveStatus } from "../shared/settings-primitives.js";

type SearchPort = Pick<BeichenChannelsRuntime, "searchSnapshot" | "searchApply">;
type SearchChange = Extract<BeichenSearchMutation, { mutation_kind: "set_primary" }>;
type Notice = Readonly<{ kind: "error" | "success"; text: string; code?: string | null }>;
const SEARCH_NAMES = {
  local_no_api: "360 搜索",
  deepseek_api: "DeepSeek Search API",
};
const SEARCH_STATUS = { available: "可用", disabled: "已停用", dormant: "待配置 API Key" };
const SEARCH_ERRORS = new Set(["hub.search.revision_conflict", "hub.search.invalid_request",
  "hub.search.configuration_invalid", "hub.search.configuration_write_failed",
  "hub.search.channel_in_use", "hub.search.channel_unavailable"]);
const isSearchId = (value: unknown): value is SearchChannelId => value === "local_no_api" || value === "deepseek_api";
const availability = ({ enabled, channel_id, credential_present }: Pick<SearchChannelRow, "enabled" | "channel_id" | "credential_present">) =>
  enabled ? channel_id === "local_no_api" || credential_present ? "available" : "dormant" : "disabled";

function checkedSnapshot(value: BeichenSearchChannels): BeichenSearchChannels {
  if (value?.schema_version !== "2.0" || !Number.isSafeInteger(value.revision) || value.revision < 0 ||
    !Array.isArray(value.channels) || value.channels.length !== 2 ||
    !isSearchId(value.primary?.beichen) || !isSearchId(value.primary?.workbench)) {
    throw new Error("beichen.search.response_unconfirmed");
  }
  const channels = value.channels.map(({ channel_id, enabled, default_limit, request_timeout_seconds, credential_present, availability: state }) => {
    if (!isSearchId(channel_id) || typeof enabled !== "boolean" || typeof credential_present !== "boolean" ||
      (channel_id === "local_no_api" && credential_present) ||
      !Number.isInteger(default_limit) || default_limit < 1 || default_limit > 10 ||
      !Number.isFinite(request_timeout_seconds) || request_timeout_seconds < 2 || request_timeout_seconds > 60 ||
      state !== availability({ channel_id, enabled, credential_present })) {
      throw new Error("beichen.search.response_unconfirmed");
    }
    return { channel_id, enabled, default_limit, request_timeout_seconds, credential_present, availability: state };
  });
  const primary = { beichen: value.primary.beichen, workbench: value.primary.workbench };
  if (new Set(channels.map(row => row.channel_id)).size !== 2 ||
    Object.values(primary).some(id => !channels.some(row => row.channel_id === id && row.enabled))) {
    throw new Error("beichen.search.response_unconfirmed");
  }
  return { schema_version: value.schema_version, revision: value.revision, channels, primary };
}

function checkedWrite(before: BeichenSearchChannels, mutation: SearchChange, response: BeichenSearchChannels) {
  const after = checkedSnapshot(response);
  const primary = { ...before.primary, [mutation.consumer]: mutation.channel_id };
  if (after.revision !== before.revision + 1 || after.primary.beichen !== primary.beichen || after.primary.workbench !== primary.workbench ||
    before.channels.some(row => {
      const actual = after.channels.find(item => item.channel_id === row.channel_id);
      return actual === undefined || actual.enabled !== row.enabled || actual.default_limit !== row.default_limit ||
        actual.request_timeout_seconds !== row.request_timeout_seconds || actual.credential_present !== row.credential_present;
    })) {
    throw new Error("beichen.search.response_unconfirmed");
  }
  return after;
}

function searchErrorCode(cause: unknown): string | null {
  const raw = typeof cause === "object" && cause !== null && "code" in cause ? cause.code
    : cause instanceof Error ? cause.message : cause;
  return typeof raw === "string" && SEARCH_ERRORS.has(raw) ? raw : settingsDiagnosticCode(cause);
}

function useSharedSearchCatalog(runtime: SearchPort, active: boolean) {
  const [snapshot, setSnapshot] = useState<BeichenSearchChannels | null>(null);
  const [busy, setBusy] = useState(true);
  const [locked, setLocked] = useState(false);
  const [notice, setNotice] = useState<Notice | null>(null);
  const generation = useRef(0);
  const inFlight = useRef(false);

  useEffect(() => {
    if (!active) return;
    const current = ++generation.current;
    inFlight.current = true;
    setBusy(true);
    setSnapshot(null);
    setLocked(false);
    setNotice(null);
    void (async () => {
      try {
        const next = checkedSnapshot(await runtime.searchSnapshot());
        if (generation.current === current) setSnapshot(next);
      } catch (error) {
        if (generation.current === current) setNotice({ kind: "error", text: "无法读取搜索设置。", code: searchErrorCode(error) });
      } finally {
        if (generation.current === current) {
          inFlight.current = false;
          setBusy(false);
        }
      }
    })();
    return () => { generation.current++; };
  }, [runtime, active]);

  async function reload(): Promise<BeichenSearchChannels | null> {
    if (inFlight.current) return null;
    const current = generation.current;
    inFlight.current = true;
    setBusy(true);
    try {
      const next = checkedSnapshot(await runtime.searchSnapshot());
      if (generation.current !== current) return null;
      if (snapshot !== null && next.revision < snapshot.revision) throw new Error("beichen.search.response_unconfirmed");
      setSnapshot(next);
      setLocked(false);
      setNotice(locked ? { kind: "success", text: "已读取当前设置，请核对保留的输入。" } : null);
      return next;
    } catch (error) {
      if (generation.current === current) setNotice({ kind: "error", text: "无法核对搜索设置，当前输入已保留。", code: searchErrorCode(error) });
      return null;
    } finally {
      if (generation.current === current) {
        inFlight.current = false;
        setBusy(false);
      }
    }
  }

  async function apply(mutation: SearchChange): Promise<BeichenSearchChannels | null> {
    if (inFlight.current || locked || snapshot === null) return null;
    const current = generation.current;
    inFlight.current = true;
    setBusy(true);
    setNotice(null);
    try {
      const next = checkedWrite(snapshot, mutation, await runtime.searchApply(snapshot.revision, mutation));
      if (generation.current !== current) return null;
      setSnapshot(next);
      setNotice({ kind: "success", text: "主搜索服务设置已保存" });
      return next;
    } catch (error) {
      if (generation.current !== current) return null;
      const code = searchErrorCode(error);
      const rejected = code !== null && SEARCH_ERRORS.has(code);
      setLocked(!rejected || code === "hub.search.revision_conflict");
      setNotice({ kind: "error", code, text: code === "hub.search.revision_conflict" ? "搜索设置已变化，请刷新核对。"
        : code === "hub.search.channel_unavailable" ? "此搜索服务当前不可用，请核对服务连接配置。"
        : rejected ? "搜索设置未保存，输入已保留。" : "提交结果尚未确认，请刷新核对。输入已保留，不会重复提交。" });
      return null;
    } finally {
      if (generation.current === current) {
        inFlight.current = false;
        setBusy(false);
      }
    }
  }

  return { snapshot, busy, locked, notice, reload, apply };
}

function SearchNotice({ notice }: Readonly<{ notice: Notice | null }>) {
  return notice === null ? null : <LlmSettingsNotice kind={notice.kind} code={notice.code ?? null}>{notice.text}</LlmSettingsNotice>;
}

function SearchRefresh({ busy, disabled, onClick }: Readonly<{ busy: boolean; disabled: boolean; onClick: () => void }>) {
  return <button type="button" className="settings-icon-button" aria-label="重新读取搜索服务设置" title="重新读取搜索服务设置" disabled={busy || disabled} onClick={onClick}>
    {busy ? <LoaderCircle size={16} className="spin" aria-hidden="true" /> : <RefreshCw size={16} aria-hidden="true" />}
  </button>;
}

export function useWorkbenchPrimarySearchSettings(
  runtime: SearchPort, channelCache: Pick<WorkbenchChannelCacheRuntime, "refresh">,
  active: boolean, readToken: number, onCacheRefreshed: () => void,
) {
  const settings = useSharedSearchCatalog(runtime, active);
  const { snapshot, busy, locked } = settings;
  const [draft, setDraft] = useState<SearchChannelId | null>(null);
  const [refreshing, setRefreshing] = useState(false);
  const [refreshTarget, setRefreshTarget] = useState<number | null>(null);
  const [refreshNotice, setRefreshNotice] = useState<Notice | null>(null);
  const [saving, setSaving] = useState(false);
  const saveInFlight = useRef(false);
  const refreshInFlight = useRef(false);
  const focus = useRef(0);
  const lastReadToken = useRef(readToken);
  const selection = draft ?? snapshot?.primary.workbench ?? "";
  const selected = snapshot?.channels.find(row => row.channel_id === selection);
  const dirty = draft !== null && draft !== snapshot?.primary.workbench;
  const pending = busy || saving || refreshing;
  const canSave = dirty && selected?.availability === "available" && !locked && !pending;
  useEffect(() => {
    focus.current++;
    saveInFlight.current = false;
    setSaving(false);
    refreshInFlight.current = false;
    setDraft(null);
    setRefreshing(false);
    setRefreshTarget(null);
    setRefreshNotice(null);
    return () => { focus.current++; };
  }, [runtime, channelCache]);
  useEffect(() => {
    if (!active || lastReadToken.current === readToken || pending) return;
    lastReadToken.current = readToken;
    void reload();
  }, [active, readToken, pending, settings.reload]);

  async function reload() {
    const next = await settings.reload();
    if (next) setDraft((old) => old === next.primary.workbench ? null : old);
  }

  async function refreshWorkbench(revision: number) {
    if (refreshInFlight.current) return;
    const current = focus.current;
    refreshInFlight.current = true;
    setRefreshing(true);
    setRefreshNotice(null);
    try {
      const next = await channelCache.refresh();
      if (focus.current !== current) return;
      if (next.status !== "ready" || next.stale || next.search_revision === null || next.search_revision < revision) {
        throw new Error("llm.workbench.channels.response_unconfirmed");
      }
      setRefreshTarget(null);
      setRefreshNotice(next.search_revision === revision ? { kind: "success", text: "主搜索服务设置已保存，并已同步到工作台。" }
        : { kind: "success", text: "工作台已读取更新的搜索服务设置。" });
      if (next.search_revision > revision) await reload();
      if (focus.current === current) onCacheRefreshed();
    } catch (error) {
      if (focus.current !== current) return;
      setRefreshTarget(revision);
      setRefreshNotice({ kind: "error", text: "主搜索服务设置已保存，但还不能确认是否已同步到工作台。", code: settingsDiagnosticCode(error) });
    } finally {
      if (focus.current === current) {
        refreshInFlight.current = false;
        setRefreshing(false);
      }
    }
  }

  async function save() {
    if (!selected || !canSave || saveInFlight.current || refreshInFlight.current) return false;
    const current = focus.current;
    saveInFlight.current = true;
    setSaving(true);
    setRefreshNotice(null);
    try {
      const result = await settings.apply({ mutation_kind: "set_primary", consumer: "workbench", channel_id: selected.channel_id });
      if (result && focus.current === current) {
        setDraft(null);
        // The owner has committed. Publishing its projection is retryable without another preference write.
        void refreshWorkbench(result.revision);
        return true;
      }
      return false;
    } finally {
      if (focus.current === current) {
        saveInFlight.current = false;
        setSaving(false);
      }
    }
  }

  return {
    snapshot, busy, saving, refreshing, pending, locked, dirty, canSave, selection, selected,
    notice: refreshNotice ?? settings.notice, refreshTarget, refreshWorkbench, reload, save,
    select: (id: string) => {
      if (!pending && !locked && isSearchId(id)) {
        setDraft(id === snapshot?.primary.workbench ? null : id);
        setRefreshNotice(null);
      }
    },
    discard: () => setDraft(null),
  };
}

export function WorkbenchPrimarySearchChannelSettings({ editor, disabled }: Readonly<{
  editor: ReturnType<typeof useWorkbenchPrimarySearchSettings>; disabled: boolean;
}>) {
  const id = useId();
  const { snapshot, pending, locked, dirty, refreshing, refreshTarget, selected } = editor;
  return <div className="llm-settings__model-search" data-workbench-primary-search="" data-settings-pending={editor.saving}
    data-settings-dirty={dirty || locked}>
    <div className="settings-field llm-settings__model-role">
      <label htmlFor={id}>搜索引擎</label>
      <div className="llm-settings__search-controls">
        <select id={id} value={editor.selection} disabled={snapshot === null || disabled || pending || locked}
          onChange={event => editor.select(event.currentTarget.value)}>
          {snapshot === null ? <option value="">{editor.busy ? "正在读取搜索服务设置" : "搜索设置不可用"}</option> :
            snapshot.channels.map(row => <option key={row.channel_id} value={row.channel_id} disabled={row.availability !== "available"}>
              {SEARCH_NAMES[row.channel_id]}{row.availability === "available" ? "" : ` · ${SEARCH_STATUS[row.availability]}`}
            </option>)}
        </select>
        <SearchRefresh busy={pending} disabled={disabled} onClick={() => void editor.reload()} />
      </div>
    </div>
    <SearchNotice notice={editor.notice} />
    {snapshot === null ? null : <SettingsSaveStatus message={refreshing ? "正在同步到工作台" : locked ? "需要核对" : dirty ? "尚未保存"
      : selected ? SEARCH_STATUS[selected.availability] : null}>
      {refreshTarget === null ? null : <button type="button" className="settings-button" disabled={disabled || pending || locked}
        onClick={() => void editor.refreshWorkbench(refreshTarget)}>
        <RefreshCw size={15} aria-hidden="true" />重试同步到工作台
      </button>}
    </SettingsSaveStatus>}
  </div>;
}

