import { useEffect, useId, useMemo, useState, useSyncExternalStore } from "react";
import { defaultDesignView, interactiveDesignSettingsRuntime, sameDesignSettings,
  type DesignSettingsRuntime, type DesignSettingsSnapshot, type DesignSettingsValues } from "../../../platform/interactive-design-settings.js";
import { DesktopRuntimeError } from "../../../platform/ipc-client.js";

type State = Readonly<{
  snapshot: DesignSettingsSnapshot | null;
  phase: "initial" | "reading" | "ready" | "saving" | "unavailable";
  notice: string | null;
  held: boolean;
}>;

function settingsStore(runtime: DesignSettingsRuntime) {
  let state: State = { snapshot: null, phase: "initial", notice: null, held: false };
  const listeners = new Set<() => void>();
  function update(change: Partial<State>) {
    state = { ...state, ...change };
    for (const listener of listeners) listener();
  }
  const busy = () => state.held || state.phase === "reading" || state.phase === "saving";

  async function read() {
    if (busy()) return;
    update({ phase: "reading", notice: null });
    try {
      update({ snapshot: await runtime.read(), phase: "ready" });
    } catch {
      update({ phase: "unavailable", notice: "暂时无法读取本机设计设置，请重新读取。" });
    }
  }

  async function save(expectedRevision: number, values: DesignSettingsValues): Promise<boolean> {
    const previous = state.snapshot?.settings;
    if (state.phase !== "ready" || state.held || previous?.revision !== expectedRevision) return false;
    if (sameDesignSettings(previous, values)) return true;
    update({ phase: "saving", notice: null });
    try {
      const snapshot = await runtime.save(expectedRevision, values);
      if (snapshot.settings.revision !== expectedRevision + 1) {
        throw new DesktopRuntimeError("conversation.framework.design_settings_response_unconfirmed", "");
      }
      update({ snapshot, phase: "ready" });
      return true;
    } catch (cause) {
      const code = cause instanceof DesktopRuntimeError ? cause.code : null;
      if (code === "conversation.framework.request_invalid") {
        update({ phase: "ready", notice: "这次修改未保存，请检查模板名称、提示词或视图设置。" });
        return false;
      }
      const conflict = code === "conversation.framework.settings_conflict";
      const notice = conflict ? "设计设置已有新版本，本次修改未覆盖已保存的版本。"
        : "保存结果未确认，已读取当前设计设置。";
      // Reconcile from the owner. Never retry a write or rebase a user's unsaved draft automatically.
      update({ phase: "reading" });
      try {
        const snapshot = await runtime.read();
        const confirmed = !conflict && snapshot.settings.revision > expectedRevision && sameDesignSettings(snapshot.settings, values);
        update({ snapshot, phase: "ready", notice: confirmed ? null : notice });
        return confirmed;
      } catch {
        update({ phase: "unavailable", notice: conflict ? "设计设置已有新版本，暂时无法读取。"
          : "保存结果未确认。请先重新读取，再使用模板。" });
        return false;
      }
    }
  }

  return {
    current: () => state,
    subscribe(listener: () => void) {
      listeners.add(listener);
      return () => { listeners.delete(listener); };
    },
    read, save,
    chooseTemplate(id: string) {
      const settings = state.snapshot?.settings;
      if (settings === undefined || !settings.templates.some((template) => template.id === id)) return Promise.resolve(false);
      return save(settings.revision, { ...settings, active_template_id: id });
    },
    holdTemplate() {
      if (state.phase !== "ready" || state.held) return null;
      update({ held: true });
      let released = false;
      return () => {
        if (released) return;
        released = true;
        update({ held: false });
      };
    },
  };
}

export function useDesignSettings(visible: boolean, workspaceId: string, runtime = interactiveDesignSettingsRuntime) {
  const store = useMemo(() => settingsStore(runtime), [runtime, workspaceId]);
  const state = useSyncExternalStore(store.subscribe, store.current, store.current);
  const [dialogOwner, setDialogOwner] = useState<typeof store | null>(null);
  const dialogId = useId();
  useEffect(() => {
    if (visible) void store.read();
  }, [store, visible]);
  const sendBlocked = state.phase === "ready" && !state.held ? null
    : state.held ? "正在确认上一次设计发送"
      : state.phase === "saving" ? "正在保存设计设置"
        : state.phase === "unavailable" ? "设计模板尚未核对，请重新读取设置"
          : "正在读取设计设置";
  return {
    ...state, view: state.snapshot?.settings.view ?? defaultDesignView,
    dialogId, dialogOpen: visible && dialogOwner === store,
    openDialog: () => { if (visible) setDialogOwner(store); },
    closeDialog: () => setDialogOwner((owner) => owner === store ? null : owner),
    reload: store.read, save: store.save,
    chooseTemplate: store.chooseTemplate,
    holdTemplate: () => visible ? store.holdTemplate() : null,
    sendBlocked,
  };
}

export type DesignSettingsController = ReturnType<typeof useDesignSettings>;
