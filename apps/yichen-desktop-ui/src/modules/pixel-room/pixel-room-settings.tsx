import { MessageCircle, Play, Power, Users } from "lucide-react";
import { useEffect, useState } from "react";
import type { PixelRoomSettings as PixelRoomSettingsValue } from "./contracts.js";
import {
  loadPixelRoomSettings,
  normalizePixelRoomSettings,
  PIXEL_ROOM_SETTINGS_EVENT,
  type PixelRoomSettingsEventDetail,
  savePixelRoomSettings,
} from "./settings.js";
import { usePixelRoomStyleSheet } from "./style.js";

export type PixelRoomSettingsPanelProps = Readonly<{
  personId: string;
  value?: PixelRoomSettingsValue;
  onChange?: (settings: PixelRoomSettingsValue) => void;
  compact?: boolean;
}>;

type SettingsPanelState = Readonly<{
  personId: string;
  settings: PixelRoomSettingsValue;
}>;

export function PixelRoomSettingsPanel({
  personId,
  value,
  onChange,
  compact = false,
}: PixelRoomSettingsPanelProps) {
  usePixelRoomStyleSheet();
  const [saveError, setSaveError] = useState<string | null>(null);
  const [state, setState] = useState<SettingsPanelState>(() => ({
    personId,
    settings: value ?? loadPixelRoomSettings(personId),
  }));
  const settings =
    value ??
    (state.personId === personId
      ? state.settings
      : loadPixelRoomSettings(personId));

  useEffect(() => {
    setState({ personId, settings: value ?? loadPixelRoomSettings(personId) });
    setSaveError(null);
  }, [personId, value]);

  useEffect(() => {
    if (value !== undefined || typeof window === "undefined") return;
    const listen = (event: Event) => {
      const detail = (event as CustomEvent<PixelRoomSettingsEventDetail>)
        .detail;
      if (detail?.personId === personId.trim()) {
        setState({
          personId,
          settings: normalizePixelRoomSettings(detail.settings),
        });
      }
    };
    window.addEventListener(PIXEL_ROOM_SETTINGS_EVENT, listen);
    return () => window.removeEventListener(PIXEL_ROOM_SETTINGS_EVENT, listen);
  }, [personId, value]);

  const update = (next: PixelRoomSettingsValue) => {
    setSaveError(null);
    const normalized = normalizePixelRoomSettings(next);
    if (value !== undefined) {
      onChange?.(normalized);
      return;
    }
    const saved = savePixelRoomSettings(personId, normalized);
    if (JSON.stringify(loadPixelRoomSettings(personId)) !== JSON.stringify(saved)) {
      setSaveError("未能确认像素房间设置已保存。请检查本机存储并重新读取后再试。");
      return;
    }
    setState({ personId, settings: saved });
    onChange?.(saved);
  };

  return (
    <section
      className={`pixel-room-settings ${compact ? "pixel-room-settings--compact" : "settings-group"}`}
      aria-label="像素房间设置"
    >
      {compact ? null : <h2>房间显示</h2>}
      <div className="pixel-room-settings__rows">
      <SettingToggle
        icon={<Power size={16} aria-hidden="true" />}
        label="启用像素房间"
        checked={settings.enabled}
        onChange={(enabled) => update({ ...settings, enabled })}
      />

      <SettingToggle
        icon={<MessageCircle size={16} aria-hidden="true" />}
        label="显示状态气泡"
        checked={settings.showStatusBubbles}
        onChange={(showStatusBubbles) =>
          update({ ...settings, showStatusBubbles })
        }
      />
      <SettingToggle
        icon={<Users size={16} aria-hidden="true" />}
        label="显示在线成员"
        checked={settings.showRemoteMembers}
        onChange={(showRemoteMembers) =>
          update({ ...settings, showRemoteMembers })
        }
      />
      <SettingToggle
        icon={<Play size={16} aria-hidden="true" />}
        label="播放角色动画"
        checked={settings.animateActors}
        onChange={(animateActors) => update({ ...settings, animateActors })}
      />
      </div>
      {saveError ? <p className={compact ? "surface-error" : "settings-status"} data-tone="error" role="alert">{saveError}</p> : null}
    </section>
  );
}

function SettingToggle({
  icon,
  label,
  checked,
  onChange,
}: Readonly<{
  icon: React.ReactNode;
  label: string;
  checked: boolean;
  onChange: (checked: boolean) => void;
}>) {
  return (
    <label className="pixel-room-settings__row">
      <span className="pixel-room-settings__row-label">
        {icon}
        {label}
      </span>
      <span className="pixel-room-settings__toggle">
        <input
          type="checkbox"
          checked={checked}
          onChange={(event) => onChange(event.target.checked)}
        />
        <span aria-hidden="true" />
      </span>
    </label>
  );
}
