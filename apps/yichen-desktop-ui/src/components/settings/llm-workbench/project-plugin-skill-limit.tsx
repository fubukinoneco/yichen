import { useEffect, useRef, useState } from "react";
import { RotateCcw, Save } from "lucide-react";
import type { ProjectPluginSkillLimit, ProjectPluginSkillLimitRuntime } from "../../../platform/project-plugin-skill-limit.js";

export function ProjectPluginSkillLimitSetting({ runtime }: Readonly<{ runtime: ProjectPluginSkillLimitRuntime }>) {
  const [stored, setStored] = useState<ProjectPluginSkillLimit | null>(null);
  const [draft, setDraft] = useState("");
  const [state, setState] = useState<"loading" | "ready" | "saving" | "unconfirmed" | "unavailable">("loading");
  const [load, setLoad] = useState(0);
  const generation = useRef(0);
  const writing = useRef(false);
  useEffect(() => {
    const current = ++generation.current;
    writing.current = false;
    setStored(null); setDraft(""); setState("loading");
    void runtime.read().then(value => {
      if (current !== generation.current) return;
      setStored(value); setDraft(String(value.limit)); setState("ready");
    }).catch(() => { if (current === generation.current) setState("unavailable"); });
    return () => { generation.current++; };
  }, [runtime, load]);

  const valid = stored !== null && /^[1-8]$/.test(draft) && Number(draft) >= stored.minimum && Number(draft) <= stored.maximum;
  const dirty = state === "ready" && stored !== null && draft !== String(stored.limit);
  async function save() {
    if (!stored || !dirty || !valid || writing.current) return;
    const current = generation.current;
    writing.current = true; setState("saving");
    try {
      const value = await runtime.write(Number(draft), stored.revision);
      if (generation.current !== current) return;
      setStored(value); setDraft(String(value.limit)); setState("ready");
    } catch {
      if (generation.current === current) setState("unconfirmed");
    } finally { if (generation.current === current) writing.current = false; }
  }
  return <section className="settings-group llm-settings__section" aria-label="项目插件绑定"
    data-project-plugin-limit data-settings-pending={state === "saving"} data-settings-dirty={dirty}>
    <header><h3>项目插件绑定</h3></header>
    {state === "loading" ? <p role="status">正在读取本机设置…</p> :
      state === "unavailable" || state === "unconfirmed" ? <>
        <p role="alert">{state === "unconfirmed" ? "未能确认保存结果，请核对当前上限。" : "未能读取当前绑定上限。"}</p>
        <button type="button" className="interactive-session__control" onClick={() => setLoad(value => value + 1)}>核对本机设置</button>
      </> : stored && <div className="settings-field-grid llm-settings__form-grid">
        <label className="settings-field llm-settings__field"><span>每个项目插件最多绑定的 Skill 数</span>
          <input type="number" min={stored.minimum} max={stored.maximum} step={1} value={draft} disabled={state === "saving"}
            aria-invalid={!valid || undefined} onChange={event => setDraft(event.currentTarget.value)} />
          <small>{valid ? "默认 1。降低上限不会移除已经绑定的 Skill。" : "请输入 1 到 8 的整数。"}</small>
        </label>
        <div className="settings-actions llm-settings__action-row">
          <button type="button" title="保存绑定上限" className="interactive-session__control" disabled={!dirty || !valid} onClick={() => void save()}>
            <Save size={15} aria-hidden="true" />保存</button>
          <button type="button" title="撤销未保存的修改" aria-label="撤销未保存的修改" className="llm-settings__secondary-action" disabled={!dirty} onClick={() => setDraft(String(stored.limit))}>
            <RotateCcw size={15} aria-hidden="true" /></button>
        </div>
      </div>}
  </section>;
}
