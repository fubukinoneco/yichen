import { useEffect, useState } from "react";
import { isTauri } from "@tauri-apps/api/core";

import {
  componentRuntime,
  type ComponentActivationProjection,
} from "../platform/component-runtime.js";
import { DesktopRuntimeError } from "../platform/ipc-client.js";
import { interactiveConversationRuntime } from "../platform/interactive-conversation-runtime.js";
import type { InteractivePlugin, InteractivePluginRuntime } from "../platform/interactive-plugin-runtime.js";
import "./component-activation-settings.css";

type Item = ComponentActivationProjection["components"][number];

const trustLabel: Record<Item["trust_level"], string> = {
  system: "内置", trusted_local: "可信本地", declarative: "声明式",
};

export function installedComponentRelations(componentId: string, plugins: readonly InteractivePlugin[]) {
  return plugins.flatMap((plugin) => {
    const pages = (plugin.pages ?? []).filter((page) => page.component_id === componentId);
    const depends = (plugin.dependencies ?? []).some((dependency) => dependency.kind === "component" && dependency.ref_id === componentId);
    if (!pages.length && !depends) return [];
    const state = pages.length ? (pages.some((page) => page.effective_state === "available") ? "available" : pages[0]?.effective_state)
      : plugin.effective_state;
    return [{ id: plugin.plugin_id, name: plugin.display_name, projection: pages.length > 0, state }];
  });
}

function ComponentPluginRelations({ componentId, installed }: Readonly<{
  componentId: string; installed: readonly InteractivePlugin[] | null;
}>) {
  if (installed === null) return <small>插件关联暂未确认</small>;
  const links = installedComponentRelations(componentId, installed);
  if (links.length === 0) return <small>未关联已安装插件</small>;
  return <div className="component-plugin-relations">{links.map((link) => (
    <small key={link.id}>{link.name} · {link.projection ? "附属呈现" : "依赖"} · {
      link.state === "available" ? "可用" : link.state === "disabled" ? "已停用" :
        link.state === "blocked" || link.state === "failed" ? "不可用" : "状态未确认"
    }</small>
  ))}</div>;
}

function activationLabel(item: Item): string {
  if (item.effective_enabled) return "可用";
  switch (item.reason) {
    case "component.disabled_by_user": return "已停用";
    case "component.registration_disabled": return "注册不可用";
    case "component.dependencies_unavailable": return "依赖不可用";
    default: return "不可用";
  }
}

function activationError(cause: unknown): string {
  if (cause instanceof DesktopRuntimeError) {
    switch (cause.code) {
      case "component.activation_revision_conflict":
      case "component.catalog_stale": return "组件状态已变化，已尝试重新读取。";
      case "component.activation_write_outcome_unknown": return "保存结果暂无法确认，请核对重新读取的状态。";
    }
  }
  return "无法更改组件状态，请稍后重试。";
}

export function ComponentActivationSettings({
  onChanged,
  refreshVersion = 0,
  pluginRuntime = isTauri() ? interactiveConversationRuntime.plugins : undefined,
}: Readonly<{ onChanged: () => Promise<void>; refreshVersion?: number; pluginRuntime?: InteractivePluginRuntime }>) {
  const [projection, setProjection] = useState<ComponentActivationProjection | null>(null);
  const [loading, setLoading] = useState(true);
  const [pending, setPending] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [installed, setInstalled] = useState<readonly InteractivePlugin[] | null>(null);

  useEffect(() => {
    let active = true;
    setLoading(true);
    setError(null);
    void componentRuntime.activation().then((current) => {
      if (active) setProjection(current);
    }).catch(() => {
      if (active) setError("无法读取组件状态。");
    }).finally(() => {
      if (active) setLoading(false);
    });
    return () => { active = false; };
  }, [refreshVersion]);

  useEffect(() => {
    let current = 0;
    let active = true;
    if (!pluginRuntime) { setInstalled(null); return; }
    const refreshRelations = () => {
      const attempt = ++current;
      void pluginRuntime.catalog().then((catalog) => {
        if (active && attempt === current) setInstalled(catalog.plugins);
      }, () => { if (active && attempt === current) setInstalled(null); });
    };
    refreshRelations();
    const unsubscribe = pluginRuntime.subscribeCatalog?.(refreshRelations);
    return () => { active = false; unsubscribe?.(); };
  }, [pluginRuntime, projection?.revision]);

  async function refresh() {
    setLoading(true);
    setError(null);
    try {
      setProjection(await componentRuntime.activation());
      await onChanged();
    } catch {
      setProjection(null);
      setError("无法读取组件状态。");
    } finally {
      setLoading(false);
    }
  }

  async function setEnabled(item: Item, enabled: boolean) {
    if (projection === null || pending !== null) return;
    setPending(item.component_id);
    setError(null);
    try {
      setProjection(await componentRuntime.setActivation(projection, item.component_id, enabled));
    } catch (cause) {
      setError(activationError(cause));
      try {
        setProjection(await componentRuntime.activation());
      } catch {
        setProjection(null);
      }
    } finally {
      void onChanged();
      setPending(null);
    }
  }

  return (
    <section className="component-activation-settings" aria-labelledby="component-activation-title" aria-busy={loading || pending !== null}>
      <header><h2 id="component-activation-title">组件设置</h2></header>
      {error === null ? null : <p role="alert">{error}</p>}
      {loading ? <p role="status">正在读取组件状态</p> : projection === null ? (
        <button type="button" className="sidebar-primary-command" onClick={() => void refresh()}>重新读取</button>
      ) : projection.components.length === 0 ? <p>没有可管理的组件。</p> : (
        <ul>
          {projection.components.map((item) => (
            <li key={item.component_id}>
              <div>
                <strong>{item.display_name}</strong>
                <small>{trustLabel[item.trust_level]} · {item.provider_id} · {item.component_version}</small>
                <ComponentPluginRelations componentId={item.component_id} installed={installed} />
              </div>
              <span>{pending === item.component_id ? "保存中" : activationLabel(item)}</span>
              <input type="checkbox" role="switch" checked={item.desired_enabled}
                aria-label={`启用${item.display_name}`} disabled={pending !== null}
                onChange={(event) => void setEnabled(item, event.currentTarget.checked)} />
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}
