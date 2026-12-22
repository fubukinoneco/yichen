import { Box, Boxes, FileText, RefreshCw, Save } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";

import type {
  YichenCapabilityKind,
  YichenCapabilityPromptPreview,
  YichenCapabilityRegistryEntry,
  YichenCapabilityRegistrySnapshot,
} from "../../../../../.tmp/yichen-contracts/index.js";
import { effectAttributes } from "../../design/effects.js";
import { gateAiAvatarSettingsByRuntime, readAiAvatarRuntimeActivation, subscribeAiAvatarRuntimeActivation } from "../../modules/ai-avatar/runtime-activation.js";
import { AI_AVATAR_SETTINGS_EVENT, type AiAvatarSettingsEventDetail, loadAiAvatarSettings } from "../../modules/ai-avatar/settings.js";
import { visionControlStorageKey } from "../../modules/vision-control/settings.js";
import {
  type CapabilityRegistryRuntimePort,
  capabilityRegistryRuntime,
  resolveCapabilityPromptPreview,
} from "../../platform/capability-registry-runtime.js";
import { YichenPromptPreview } from "./yichen-prompt-preview.js";
import { SettingsDiagnostic, settingsDiagnosticCode } from "./settings-diagnostic.js";
import { SettingsGroup, SettingsPageActions } from "./shared/settings-primitives.js";

type RegistryState =
  | Readonly<{ phase: "loading" }>
  | Readonly<{ phase: "ready"; value: YichenCapabilityRegistrySnapshot }>
  | Readonly<{ phase: "failed"; message: string; code: string | null }>;

const tabs: ReadonlyArray<
  Readonly<{
    kind: YichenCapabilityKind | "prompt";
    label: string;
    icon: typeof Boxes;
  }>
> = [
  { kind: "module", label: "模块", icon: Boxes },
  { kind: "component", label: "组件", icon: Box },
  { kind: "prompt", label: "查看易辰提示词", icon: FileText },
];

export function CapabilityRegistryView({
  personId = null,
  runtime = capabilityRegistryRuntime,
  initialSnapshot = null,
}: Readonly<{
  personId?: string | null;
  runtime?: CapabilityRegistryRuntimePort;
  initialSnapshot?: YichenCapabilityRegistrySnapshot | null;
}>) {
  const [state, setState] = useState<RegistryState>(() =>
    initialSnapshot === null
      ? { phase: "loading" }
      : { phase: "ready", value: initialSnapshot },
  );
  const [kind, setKind] = useState<YichenCapabilityKind | "prompt">("module");
  const [rawPreview, setPreview] = useState<YichenCapabilityPromptPreview | null>(
    null,
  );
  const [avatarRevision, setAvatarRevision] = useState(0);
  const [visionRevision, setVisionRevision] = useState(0);
  useEffect(() => {
    const invalidate = () => setVisionRevision((value) => value + 1);
    const storageChanged = (event: StorageEvent) => {
      if (event.key === visionControlStorageKey) invalidate();
    };
    globalThis.addEventListener("vision-control:changed", invalidate);
    globalThis.addEventListener("storage", storageChanged);
    return () => {
      globalThis.removeEventListener("vision-control:changed", invalidate);
      globalThis.removeEventListener("storage", storageChanged);
    };
  }, []);
  useEffect(() => {
    const invalidate = (changedPersonId: string) => {
      if (changedPersonId === personId) setAvatarRevision((value) => value + 1);
    };
    const settingsChanged = (event: Event) => {
      const detail = (event as CustomEvent<AiAvatarSettingsEventDetail>).detail;
      if (detail) invalidate(detail.personId);
    };
    globalThis.addEventListener(AI_AVATAR_SETTINGS_EVENT, settingsChanged);
    const unsubscribe = subscribeAiAvatarRuntimeActivation(invalidate);
    return () => {
      globalThis.removeEventListener(AI_AVATAR_SETTINGS_EVENT, settingsChanged);
      unsubscribe();
    };
  }, [personId]);
  const preview = useMemo(() => {
    if (rawPreview === null || personId === null) return null;
    const settings = loadAiAvatarSettings(personId);
    return resolveCapabilityPromptPreview(
      rawPreview,
      gateAiAvatarSettingsByRuntime(personId, settings),
      { enabled: settings.enabled, runtimePhase: readAiAvatarRuntimeActivation(personId)?.phase ?? "inactive" },
    );
  }, [rawPreview, personId, avatarRevision]);
  const [previewLoading, setPreviewLoading] = useState(false);
  const [previewError, setPreviewError] = useState<string | null>(null);
  const [busyEntryId, setBusyEntryId] = useState<string | null>(null);
  const [refreshing, setRefreshing] = useState(false);
  const [saving, setSaving] = useState(false);
  const [savedGeneration, setSavedGeneration] = useState<number | null>(null);
  const [operationError, setOperationError] = useState<Readonly<{
    message: string;
    code: string | null;
  }> | null>(null);
  const operationInFlight = useRef(false);
  const previewSource = useRef<Readonly<{
    generation: number;
    personId: string;
    visionRevision: number;
    runtime: CapabilityRegistryRuntimePort;
  }> | null>(null);

  useEffect(() => {
    if (initialSnapshot !== null) return;
    let active = true;
    void runtime.snapshot({}).then(
      (value) => {
        if (active) setState({ phase: "ready", value });
      },
      (cause) => {
        if (active) setState({ phase: "failed", message: errorMessage(cause), code: settingsDiagnosticCode(cause) });
      },
    );
    return () => {
      active = false;
    };
  }, [initialSnapshot, runtime]);

  const snapshot = state.phase === "ready" ? state.value : null;
  const generation = snapshot?.generation;
  useEffect(() => {
    if (kind !== "prompt" || !generation || personId === null) return;
    const source = previewSource.current;
    if (source?.generation === generation && source.personId === personId &&
      source.visionRevision === visionRevision && source.runtime === runtime) return;
    let active = true;
    setPreviewLoading(true);
    setPreviewError(null);
    void runtime
      .promptPreview({})
      .then(
        (value) => {
          if (!active) return;
          setPreview(value);
          previewSource.current = { generation, personId, visionRevision, runtime };
          setPreviewLoading(false);
        },
        (cause) => {
          if (!active) return;
          const code = settingsDiagnosticCode(cause);
          setPreviewError(code === null ? "暂时无法读取易辰提示词，请刷新后重试。" : `暂时无法读取易辰提示词：${code}`);
          setPreviewLoading(false);
        },
      );
    return () => {
      active = false;
    };
  }, [generation, kind, personId, runtime, visionRevision]);
  const entriesByKind = useMemo(() => {
    const result: Record<YichenCapabilityKind, YichenCapabilityRegistryEntry[]> = { module: [], component: [] };
    for (const entry of snapshot?.entries ?? []) result[entry.kind].push(entry);
    return result;
  }, [snapshot]);
  const entries = kind === "prompt" ? [] : entriesByKind[kind];

  async function refresh() {
    if (operationInFlight.current) return;
    operationInFlight.current = true;
    setRefreshing(true);
    setSavedGeneration(null);
    try {
      setState({ phase: "ready", value: await runtime.refresh({}) });
      setOperationError(null);
    } catch (cause) {
      if (snapshot === null) {
        setState({ phase: "failed", message: errorMessage(cause), code: settingsDiagnosticCode(cause) });
      } else {
        setOperationError({ message: errorMessage(cause), code: settingsDiagnosticCode(cause) });
      }
    } finally {
      operationInFlight.current = false;
      setRefreshing(false);
    }
  }

  async function save() {
    if (operationInFlight.current || operationError !== null) return;
    operationInFlight.current = true;
    setSaving(true);
    setSavedGeneration(null);
    try {
      const value = await runtime.save({});
      setState({ phase: "ready", value });
      setSavedGeneration(value.generation);
    } catch (cause) {
      setOperationError({ message: errorMessage(cause), code: settingsDiagnosticCode(cause) });
    } finally {
      operationInFlight.current = false;
      setSaving(false);
    }
  }

  async function updateExposure(entry: YichenCapabilityRegistryEntry) {
    if (snapshot === null || !entry.exposure_configurable || operationInFlight.current || operationError !== null) return;
    operationInFlight.current = true;
    setBusyEntryId(entry.entry_id);
    setSavedGeneration(null);
    try {
      setState({
        phase: "ready",
        value: await runtime.updateExposure({
          entry_id: entry.entry_id,
          exposed_to_beichen: !entry.exposed_to_beichen,
          expected_generation: snapshot.generation,
        }),
      });
    } catch (cause) {
      setOperationError({ message: errorMessage(cause), code: settingsDiagnosticCode(cause) });
    } finally {
      operationInFlight.current = false;
      setBusyEntryId(null);
    }
  }

  return (
    <section className="capability-registry" aria-label="能力注册表"
      data-settings-pending={saving || busyEntryId !== null}>
      <SettingsPageActions>
        <button
          className="settings-button"
          type="button"
          onClick={() => void refresh()}
          disabled={refreshing || saving || busyEntryId !== null}
          title="手动刷新注册表"
          {...effectAttributes("press_feedback")}
        >
          <RefreshCw aria-hidden="true" size={17} />
          <span>{refreshing ? "刷新中" : "手动刷新"}</span>
        </button>
        <button
          className="settings-button"
          type="button"
          onClick={() => void save()}
          disabled={
            saving ||
            refreshing ||
            busyEntryId !== null ||
            operationError !== null ||
            !snapshot?.refreshed_at_unix_ms
          }
          title="将能力注册表的当前清单存为固定提示词"
          {...effectAttributes("press_feedback")}
        >
          <Save aria-hidden="true" size={17} />
          <span>{saving ? "保存中" : "将当前清单存为固定提示词"}</span>
        </button>
      </SettingsPageActions>

      {snapshot !== null ? <RegistryStatus snapshot={snapshot} /> : null}
      {refreshing && snapshot !== null ? (
        <p className="settings-status" role="status">正在刷新，以下为上次读取的注册表。</p>
      ) : null}
      {operationError === null ? null : (
        <div className="capability-registry__error" role="alert">
          <div>
            <strong>{operationError.message}</strong>
            <p>保留上次读取的目录；此次操作尚未确认完成，请先刷新核对，再进行修改。</p>
            <SettingsDiagnostic code={operationError.code} />
          </div>
        </div>
      )}
      {savedGeneration !== null ? (
        <p className="settings-status" data-tone="success" role="status">
          已保存第 {savedGeneration} 版清单。易辰会在后续通信中附上这份内容。
        </p>
      ) : null}

      <div
        className="settings-subtabs"
        role="tablist"
        aria-label="注册类型"
      >
        {tabs.map((tab) => {
          const Icon = tab.icon;
          return (
            <button
              key={tab.kind}
              type="button"
              role="tab"
              aria-selected={kind === tab.kind}
              onClick={() => setKind(tab.kind)}
              {...effectAttributes("press_feedback")}
            >
              <Icon aria-hidden="true" size={16} />
              <span>{tab.label}</span>
              {tab.kind === "prompt" || snapshot === null ? null : (
                <span className="capability-registry__tab-count">
                  {entriesByKind[tab.kind].length}
                </span>
              )}
            </button>
          );
        })}
      </div>

      <SettingsGroup title={kind === "prompt" ? "注册表提示词" : `${kindLabel(kind)}登记`}>
        {state.phase === "loading" ? <p className="settings-empty" role="status">正在读取注册表…</p> : null}
        {state.phase === "failed" ? (
          <div className="capability-registry__error" role="alert">
            <div><span>{state.message}</span><SettingsDiagnostic code={state.code} /></div>
            <button
              type="button"
              className="settings-button"
              onClick={() => void refresh()}
              {...effectAttributes("press_feedback")}
            >
              重试
            </button>
          </div>
        ) : null}
        {state.phase === "ready" && snapshot?.refreshed_at_unix_ms === null ? (
          <p className="settings-empty">
            尚未完成启动刷新。
          </p>
        ) : null}
        {state.phase === "ready" &&
        kind !== "prompt" &&
        snapshot?.refreshed_at_unix_ms !== null &&
        entries.length === 0 ? (
          <p className="settings-empty">当前分类没有登记项。</p>
        ) : null}
        {kind === "prompt" && state.phase === "ready" ? (
          <YichenPromptPreview
            preview={preview}
            loading={previewLoading || refreshing}
            error={previewError}
          />
        ) : null}
        {kind !== "prompt" && entries.length > 0 ? (
          <div className="capability-registry__list">
            {entries.map((entry) => (
              <RegistryEntry
                key={entry.entry_id}
                entry={entry}
                busy={busyEntryId !== null || refreshing || saving || operationError !== null}
                onToggle={() => void updateExposure(entry)}
              />
            ))}
          </div>
        ) : null}
      </SettingsGroup>
    </section>
  );
}

function RegistryStatus({
  snapshot,
}: Readonly<{ snapshot: YichenCapabilityRegistrySnapshot }>) {
  return (
    <div
      className="capability-registry__status"
      role="status"
      aria-label="注册表来源状态"
    >
      <span>
        {snapshot.refreshed_at_unix_ms === null
          ? "启动刷新未完成"
          : `上次刷新 ${new Date(snapshot.refreshed_at_unix_ms).toLocaleString()}`}
      </span>
      <span>第 {snapshot.generation} 版</span>
      {snapshot.sources.map((source) => (
        <span key={source.kind} data-state={source.state}>
          {kindLabel(source.kind)}：{sourceLabel(source.state)}
        </span>
      ))}
    </div>
  );
}

function RegistryEntry({
  entry,
  busy,
  onToggle,
}: Readonly<{
  entry: YichenCapabilityRegistryEntry;
  busy: boolean;
  onToggle: () => void;
}>) {
  const details = `${entry.tool_package_ids.length} 个工具包`;
  return (
    <article className="capability-registry-entry">
      <div className="capability-registry-entry__body">
        <div className="capability-registry-entry__title">
          <strong>{entry.display_name}</strong>
          <span data-availability={entry.availability}>
            {availabilityLabel(entry.availability)}
          </span>
        </div>
        <p>{entry.summary}</p>
        <div className="capability-registry-entry__meta">
          <code>{entry.source_id}</code>
          <span>{workspaceScopeLabel(entry.workspace_scope)}</span>
          <span>{details}</span>
        </div>
      </div>
      <label
        className="capability-registry-entry__toggle"
        title={
          entry.exposure_configurable
            ? "允许北辰中枢（AI）查看并调用这些工具。这个开关不会启动或停止对应功能。"
            : "该项没有可调用工具"
        }
      >
        <input
          type="checkbox"
          checked={entry.exposed_to_beichen}
          disabled={!entry.exposure_configurable || busy}
          onChange={onToggle}
        />
        <span>{entry.exposure_configurable ? "向北辰中枢（AI）开放" : "没有可供北辰中枢（AI）调用的工具"}</span>
      </label>
    </article>
  );
}

function kindLabel(kind: YichenCapabilityKind): string {
  return kind === "module" ? "模块" : "组件";
}

function sourceLabel(state: string): string {
  if (state === "fresh") return "已更新";
  if (state === "stale") return "沿用上次结果";
  if (state === "unavailable") return "不可用";
  return "未读取";
}

function availabilityLabel(state: string): string {
  if (state === "available") return "可用";
  if (state === "disabled") return "已停用";
  return "不可用";
}

function workspaceScopeLabel(scope: string): string {
  if (scope === "server") return "服务器模式";
  if (scope === "personal_and_server") return "个人与服务器模式";
  return "个人模式";
}

function errorMessage(cause: unknown): string {
  const text = cause instanceof Error ? cause.message : String(cause);
  if (text.includes("stale")) return "注册表已变化，请刷新后重试。";
  if (text.includes("refresh_required"))
    return "启动刷新尚未完成，请手动刷新注册表。";
  if (text.includes("not_callable")) return "该项没有可供北辰中枢（AI）调用的工具。";
  return "注册表暂时不可用，请稍后重试。";
}
