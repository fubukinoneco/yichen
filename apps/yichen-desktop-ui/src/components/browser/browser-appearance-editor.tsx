import { Save } from "lucide-react";
import { useEffect, useMemo, useState } from "react";
import { effectAttributes } from "../../design/effects.js";
import {
  browserVisualPreferencesStorage,
  instanceVisualOwnerRef,
  migrateBrowserVisualPreferences,
} from "../../design/instance-visual-preferences.js";
import { AppearanceOpacityField } from "../appearance/appearance-controls.js";

export function BrowserAppearanceEditor({
  personId,
  browserInstanceId,
  disabled,
}: Readonly<{
  personId: string;
  browserInstanceId: string;
  disabled: boolean;
}>) {
  const ownerRef = useMemo(
    () => instanceVisualOwnerRef("browser", browserInstanceId),
    [browserInstanceId],
  );
  const stored = useMemo(
    () => browserVisualPreferencesStorage.load(personId, ownerRef),
    [ownerRef, personId],
  );
  const [baseline, setBaseline] = useState(stored);
  const [draft, setDraft] = useState(stored);
  const [saving, setSaving] = useState(false);
  const [message, setMessage] = useState<string | null>(null);
  const [migrationState, setMigrationState] = useState<
    "failed" | "pending" | "ready"
  >("pending");

  useEffect(() => {
    let active = true;
    setMigrationState("pending");
    setMessage(null);
    void migrateBrowserVisualPreferences(personId, browserInstanceId)
      .then(() => {
        if (!active) return;
        const migrated = browserVisualPreferencesStorage.load(
          personId,
          ownerRef,
        );
        setBaseline(migrated);
        setDraft(migrated);
        setMigrationState("ready");
      })
      .catch(() => {
        if (active) {
          setMigrationState("failed");
          setMessage("旧版浏览器外观缓存尚未清理，请关闭后重试。");
        }
      });
    return () => {
      active = false;
    };
  }, [browserInstanceId, ownerRef, personId]);

  const dirty = draft.windowOpacity !== baseline.windowOpacity;

  function save() {
    if (!dirty || disabled || saving || migrationState !== "ready") return;
    setSaving(true);
    setMessage(null);
    try {
      browserVisualPreferencesStorage.save(personId, ownerRef, draft);
      const saved = browserVisualPreferencesStorage.load(personId, ownerRef);
      setBaseline(saved);
      setDraft(saved);
      setMessage("浏览器视窗透明度已保存。");
    } catch {
      setMessage("浏览器视窗透明度未保存。");
    } finally {
      setSaving(false);
    }
  }

  return (
    <fieldset
      className="browser-appearance-editor"
      disabled={disabled || migrationState !== "ready"}
    >
      <legend>视窗显示</legend>
      <p>浏览器页面不接受自定义底色、背景图片或字体颜色。</p>
      <AppearanceOpacityField
        label="视窗整体透明度"
        value={draft.windowOpacity}
        minimum={0.2}
        onChange={(windowOpacity) => {
          setDraft((current) => ({ ...current, windowOpacity }));
          setMessage(null);
        }}
      />
      <footer>
        <span>{message ?? (dirty ? "透明度尚未保存" : "透明度已保存")}</span>
        <button
          type="button"
          disabled={!dirty || disabled || saving || migrationState !== "ready"}
          onClick={save}
          {...effectAttributes("press_feedback")}
        >
          <Save size={14} aria-hidden="true" />
          {saving ? "正在保存" : "保存"}
        </button>
      </footer>
    </fieldset>
  );
}
