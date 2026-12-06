import {
  Check,
  Globe2,
  LoaderCircle,
  Pencil,
  Plus,
  Settings2,
  Trash2,
  X,
} from "lucide-react";
import { useEffect, useRef, useState } from "react";

import type {
  BrowserInstanceSnapshot,
  BrowserRuntimeSnapshot,
} from "../../../../../.tmp/yichen-contracts/index.js";
import { effectAttributes } from "../../design/effects.js";
import {
  destroyInstanceVisualPreferences,
  instanceVisualOwnerRef,
} from "../../design/instance-visual-preferences.js";
import { publishNotification } from "../../notifications/notification-center.js";
import {
  type BrowserSitePolicy,
  type BrowserSitePolicySnapshot,
  browserRuntime,
  browserServiceSettingsRuntime,
  normalizeBrowserAddress,
} from "../../platform/browser-runtime.js";
import {
  type InstanceManagementLayoutMode,
  InstanceManagementMenu,
  requestInstanceEdit,
} from "../../ui/instance-management-menu.js";
import { BrowserAppearanceEditor } from "./browser-appearance-editor.js";
import {
  BrowserInstanceDeletionError,
  deleteBrowserInstance,
} from "./browser-instance-deletion.js";

export function BrowserModuleMenu({
  x,
  y,
  layoutMode,
  personId,
  onClose,
  onOpen,
  onPersistInstanceRemoval,
  onInstanceRemovalCommitted,
  onRename,
  onEditUnavailable,
  labelForInstance,
}: Readonly<{
  x: number;
  y: number;
  layoutMode: InstanceManagementLayoutMode;
  personId: string | null;
  onClose: () => void;
  onOpen: (instance: BrowserInstanceSnapshot) => void;
  onPersistInstanceRemoval: (browserInstanceId: string) => Promise<number>;
  onInstanceRemovalCommitted: (
    browserInstanceId: string,
    revision: number,
  ) => void;
  onRename: (browserInstanceId: string, label: string) => void;
  onEditUnavailable: () => void;
  labelForInstance: (browserInstanceId: string) => string | null;
}>) {
  const [snapshot, setSnapshot] = useState<BrowserRuntimeSnapshot | null>(null);
  const [failed, setFailed] = useState(false);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [editingId, setEditingId] = useState<string | null>(null);
  const [editingSitePolicies, setEditingSitePolicies] = useState(false);
  const [draftLabel, setDraftLabel] = useState("");
  const [aliases, setAliases] = useState<Readonly<Record<string, string>>>({});
  const renameInput = useRef<HTMLInputElement>(null);

  useEffect(() => {
    let active = true;
    let unsubscribe: (() => void) | null = null;
    void browserRuntime
      .snapshot()
      .then((value) => {
        if (active) setSnapshot(value);
      })
      .catch(() => {
        if (active) setFailed(true);
      });
    void browserRuntime
      .subscribe((value) => {
        if (active) setSnapshot(value);
      })
      .then((stop) => {
        if (active) unsubscribe = stop;
        else stop();
      })
      .catch(() => undefined);
    return () => {
      active = false;
      unsubscribe?.();
    };
  }, []);

  useEffect(() => {
    if (editingId === null) return;
    renameInput.current?.focus();
    renameInput.current?.select();
  }, [editingId]);

  useEffect(() => {
    if (editingId === null) return;
    const close = () => onClose();
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") onClose();
    };
    window.addEventListener("pointerdown", close);
    window.addEventListener("blur", close);
    window.addEventListener("keydown", onKeyDown);
    return () => {
      window.removeEventListener("pointerdown", close);
      window.removeEventListener("blur", close);
      window.removeEventListener("keydown", onKeyDown);
    };
  }, [editingId, onClose]);

  async function createInstance() {
    if (busyId !== null) return;
    setBusyId("new");
    try {
      const existing = new Set(
        snapshot?.instances.map((instance) => instance.browser_instance_id) ??
          [],
      );
      const next = await browserRuntime.create(null);
      setSnapshot(next);
      const created =
        next.instances.find(
          (instance) =>
            instance.beichen_controlled !== true &&
            !existing.has(instance.browser_instance_id),
        ) ??
        next.instances
          .filter((instance) => instance.beichen_controlled !== true)
          .at(-1);
      if (created !== undefined) onOpen(created);
      onClose();
    } catch {
      publishNotification({
        source: "浏览器",
        message: "浏览器实例创建失败",
        level: "error",
      });
    } finally {
      setBusyId(null);
    }
  }

  async function removeInstance(instance: BrowserInstanceSnapshot) {
    if (busyId !== null) return;
    setBusyId(instance.browser_instance_id);
    try {
      const next = await deleteBrowserInstance(
        instance,
        browserRuntime,
        onPersistInstanceRemoval,
        onInstanceRemovalCommitted,
        async (browserInstanceId) => {
          if (personId === null) return;
          await destroyInstanceVisualPreferences(
            personId,
            instanceVisualOwnerRef("browser", browserInstanceId),
          );
        },
      );
      setSnapshot(next.snapshot);
      setEditingId(null);
      if (next.appearanceCleanupFailed) {
        publishNotification({
          source: "浏览器",
          message: "浏览器实例已删除，但外观缓存清理未完成",
          level: "warning",
        });
      }
    } catch (error) {
      const persistenceFailed =
        error instanceof BrowserInstanceDeletionError &&
        error.code === "projection_persistence_failed";
      publishNotification({
        source: "浏览器",
        message: persistenceFailed
          ? "实例投影未能持久清理，浏览器保持运行"
          : "实例视窗已清理，但浏览器运行实例关闭失败，请重试",
        level: "error",
      });
    } finally {
      setBusyId(null);
    }
  }

  function commitRename(instance: BrowserInstanceSnapshot) {
    if (!requestInstanceEdit(layoutMode, () => undefined, onEditUnavailable)) {
      setEditingId(null);
      return;
    }
    const label = [...draftLabel.trim()].slice(0, 96).join("");
    if (label.length === 0) return;
    setAliases((current) => ({
      ...current,
      [instance.browser_instance_id]: label,
    }));
    onRename(instance.browser_instance_id, label);
    setEditingId(null);
  }

  if (editingId !== null) {
    const instance = snapshot?.instances.find(
      (candidate) => candidate.browser_instance_id === editingId,
    );
    if (instance !== undefined) {
      const label =
        aliases[instance.browser_instance_id] ??
        labelForInstance(instance.browser_instance_id) ??
        instance.title;
      return (
        <div
          className="instance-management-menu browser-module-menu browser-module-rename"
          role="dialog"
          aria-label="编辑浏览器实例"
          style={{ left: x, top: y }}
          onPointerDown={(event) => event.stopPropagation()}
        >
          <form
            onSubmit={(event) => {
              event.preventDefault();
              commitRename(instance);
            }}
          >
            <input
              ref={renameInput}
              aria-label={`重命名 ${label}`}
              value={draftLabel}
              maxLength={96}
              onChange={(event) => setDraftLabel(event.target.value)}
            />
            <button
              type="submit"
              aria-label="保存实例名称"
              {...effectAttributes("press_feedback")}
            >
              <Check size={14} aria-hidden="true" />
            </button>
          </form>
          {personId === null ? null : (
            <BrowserAppearanceEditor
              personId={personId}
              browserInstanceId={instance.browser_instance_id}
              disabled={busyId !== null}
            />
          )}
        </div>
      );
    }
  }

  if (editingSitePolicies) {
    return (
      <BrowserSitePolicyEditor
        x={x}
        y={y}
        onClose={() => setEditingSitePolicies(false)}
      />
    );
  }

  return (
    <InstanceManagementMenu
      x={x}
      y={y}
      label="浏览器模组菜单"
      createLabel="创建新浏览器实例"
      createIcon={
        busyId === "new" ? (
          <LoaderCircle className="spin" size={15} aria-hidden="true" />
        ) : (
          <Plus size={15} aria-hidden="true" />
        )
      }
      createDisabled={busyId !== null}
      rows={[
        {
          instanceId: "browser-service-site-policies",
          label: "智能体站点权限",
          detail: "允许、只读或拒绝指定站点",
          icon: <Settings2 size={15} aria-hidden="true" />,
          disabled: busyId !== null,
          open: () => setEditingSitePolicies(true),
          actions: [],
        },
        ...(snapshot?.instances.map((instance) => {
          const label =
            aliases[instance.browser_instance_id] ??
            labelForInstance(instance.browser_instance_id) ??
            instance.title;
          return {
            instanceId: instance.browser_instance_id,
            label,
            detail: instance.beichen_controlled === true
              ? `北辰中枢控制实例 | ${instance.current_url ?? "空白页"}`
              : instance.current_url ?? "空白页",
            icon: <Globe2 size={15} aria-hidden="true" />,
            disabled: busyId !== null,
            open: () => {
              onOpen(instance);
              onClose();
            },
            actions: [
              {
                label: "编辑",
                icon: <Pencil size={14} aria-hidden="true" />,
                disabled: busyId !== null,
                run: (): void => {
                  requestInstanceEdit(
                    layoutMode,
                    () => {
                      setDraftLabel(label);
                      setEditingId(instance.browser_instance_id);
                    },
                    onEditUnavailable,
                  );
                },
              },
              {
                label: instance.beichen_controlled === true ? "结束控制实例" : "删除",
                tone: "danger" as const,
                icon:
                  busyId === instance.browser_instance_id ? (
                    <LoaderCircle
                      className="spin"
                      size={14}
                      aria-hidden="true"
                    />
                  ) : (
                    <X size={14} aria-hidden="true" />
                  ),
                disabled: busyId !== null,
                run: (): void => {
                  void removeInstance(instance);
                },
              },
            ],
          };
        }) ?? []),
      ]}
      emptyLabel="当前没有浏览器实例"
      loading={snapshot === null && !failed}
      failedLabel={failed ? "浏览器模组暂时不可用" : null}
      onCreate={() => void createInstance()}
      onClose={onClose}
    />
  );
}

function BrowserSitePolicyEditor({
  x,
  y,
  onClose,
}: Readonly<{ x: number; y: number; onClose: () => void }>) {
  const [snapshot, setSnapshot] = useState<BrowserSitePolicySnapshot | null>(
    null,
  );
  const [origin, setOrigin] = useState("");
  const [policy, setPolicy] = useState<BrowserSitePolicy>("observe_only");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let active = true;
    void browserServiceSettingsRuntime
      .snapshot()
      .then((value) => {
        if (active) setSnapshot(value);
      })
      .catch(() => {
        if (active) setError("站点权限暂时无法读取");
      });
    return () => {
      active = false;
    };
  }, []);

  useEffect(() => {
    const close = () => onClose();
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") onClose();
    };
    window.addEventListener("pointerdown", close);
    window.addEventListener("blur", close);
    window.addEventListener("keydown", onKeyDown);
    return () => {
      window.removeEventListener("pointerdown", close);
      window.removeEventListener("blur", close);
      window.removeEventListener("keydown", onKeyDown);
    };
  }, [onClose]);

  async function savePolicy() {
    if (busy || snapshot === null) return;
    let normalizedOrigin: string;
    try {
      normalizedOrigin = new URL(normalizeBrowserAddress(origin)).origin;
    } catch {
      setError("请输入有效的 HTTP 或 HTTPS 站点");
      return;
    }
    setBusy(true);
    setError(null);
    try {
      setSnapshot(
        await browserServiceSettingsRuntime.set(
          snapshot.generation,
          normalizedOrigin,
          policy,
        ),
      );
      setOrigin("");
    } catch {
      setError("站点权限未能保存，请重新打开后再试");
    } finally {
      setBusy(false);
    }
  }

  async function deletePolicy(policyOrigin: string) {
    if (busy || snapshot === null) return;
    setBusy(true);
    setError(null);
    try {
      setSnapshot(
        await browserServiceSettingsRuntime.delete(
          snapshot.generation,
          policyOrigin,
        ),
      );
    } catch {
      setError("站点权限未能删除，请重新打开后再试");
    } finally {
      setBusy(false);
    }
  }

  const policies = Object.entries(snapshot?.policies ?? {}).sort(
    ([left], [right]) => left.localeCompare(right),
  );
  return (
    <div
      className="instance-management-menu browser-site-policy-editor"
      role="dialog"
      aria-label="智能体站点权限"
      style={{ left: x, top: y }}
      onPointerDown={(event) => event.stopPropagation()}
      onContextMenu={(event) => event.preventDefault()}
    >
      <header>
        <strong>智能体站点权限</strong>
        <button
          type="button"
          aria-label="关闭站点权限"
          title="关闭"
          onClick={onClose}
          {...effectAttributes("press_feedback")}
        >
          <X size={14} aria-hidden="true" />
        </button>
      </header>
      <form
        onSubmit={(event) => {
          event.preventDefault();
          void savePolicy();
        }}
      >
        <input
          aria-label="站点地址"
          inputMode="url"
          placeholder="https://www.example.com"
          value={origin}
          onChange={(event) => setOrigin(event.currentTarget.value)}
        />
        <select
          aria-label="站点权限"
          value={policy}
          onChange={(event) =>
            setPolicy(event.currentTarget.value as BrowserSitePolicy)
          }
        >
          <option value="allowed">允许</option>
          <option value="observe_only">只读</option>
          <option value="denied">拒绝</option>
        </select>
        <button
          type="submit"
          aria-label="保存站点权限"
          title="保存"
          disabled={busy || snapshot === null || origin.trim() === ""}
          {...effectAttributes("press_feedback")}
        >
          {busy ? (
            <LoaderCircle className="spin" size={14} aria-hidden="true" />
          ) : (
            <Check size={14} aria-hidden="true" />
          )}
        </button>
      </form>
      <div className="browser-site-policy-list">
        {policies.map(([policyOrigin, value]) => (
          <div key={policyOrigin}>
            <span title={policyOrigin}>{policyOrigin}</span>
            <small>{browserSitePolicyLabel(value)}</small>
            <button
              type="button"
              aria-label={`删除 ${policyOrigin} 的站点权限`}
              title="删除"
              disabled={busy}
              onClick={() => void deletePolicy(policyOrigin)}
              {...effectAttributes("press_feedback")}
            >
              <Trash2 size={14} aria-hidden="true" />
            </button>
          </div>
        ))}
        {snapshot === null && error === null ? (
          <p role="status">正在读取</p>
        ) : null}
        {snapshot !== null && policies.length === 0 ? (
          <p>尚未设置站点权限</p>
        ) : null}
      </div>
      {error === null ? null : <p role="alert">{error}</p>}
    </div>
  );
}

function browserSitePolicyLabel(policy: BrowserSitePolicy): string {
  if (policy === "allowed") return "允许";
  if (policy === "observe_only") return "只读";
  if (policy === "user_action_required") return "未授权";
  return "拒绝";
}
