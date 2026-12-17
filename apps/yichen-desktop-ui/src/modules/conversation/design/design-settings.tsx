import { CircleAlert, Check, ChevronUp, LoaderCircle, Plus, RotateCcw, Settings, Trash2, X } from "lucide-react";
import { useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { designClassroomTemplateId, designRightWidthRange, designTemplateLimit, designTemplateNameLimit,
  designTemplateNameValid, designTemplatePromptBytes, designTemplatePromptLimit, designTemplatePromptValid,
  designZoomPercentages, isDesignZoomPercent, normalizeDesignTemplateName, sameDesignSettings,
  type DesignSettings, type DesignTemplate } from "../../../platform/interactive-design-settings.js";
import type { DesignSettingsController } from "./use-design-settings.js";

type ControlProps = Readonly<{ controller: DesignSettingsController }>;

export function DesignSettingsButton({ controller, onOpen }: ControlProps & Readonly<{ onOpen?: () => void }>) {
  return <button type="button" className="design-tool" title="设计设置" aria-label="设计设置"
    aria-haspopup="dialog" aria-expanded={controller.dialogOpen} aria-controls={controller.dialogOpen ? controller.dialogId : undefined}
    onClick={() => { onOpen?.(); controller.openDialog(); }}><Settings size={16} aria-hidden="true" /></button>;
}

export function DesignSettingsDialog({ controller }: ControlProps) {
  return controller.dialogOpen ? <SettingsForm controller={controller} /> : null;
}

const tabs = [ { id: "general", label: "通用设置" }, { id: "templates", label: "提示词" } ] as const;
type Tab = (typeof tabs)[number]["id"];

function SettingsForm({ controller }: ControlProps) {
  const dialog = useRef<HTMLDialogElement>(null);
  const general = useRef<HTMLButtonElement>(null);
  const nameInput = useRef<HTMLInputElement>(null);
  const keepEditing = useRef<HTMLButtonElement>(null);
  const id = useId();
  const [tab, setTab] = useState<Tab>("general");
  const [draft, setDraft] = useState<DesignSettings | null>(null);
  const [selection, setSelection] = useState<string | null>(null);
  const [newTemplate, focusNewTemplate] = useState<string | null>(null);
  const [discard, setDiscard] = useState(false);
  const saved = controller.snapshot?.settings ?? null;
  const original = controller.snapshot?.default_template;
  const values = draft ?? saved;
  const activeTemplate = values?.active_template_id;
  const selected = values?.templates.find((template) => template.id === selection) ??
    values?.templates.find((template) => template.id === activeTemplate);
  const normalized = draft && { ...draft, templates: draft.templates.map((template) => ({
    ...template, name: normalizeDesignTemplateName(template.name),
  })) };
  const valid = draft?.templates.every((template) => designTemplateNameValid(template.name) && designTemplatePromptValid(template.prompt)) ?? true;
  const dirty = draft !== null && saved !== null && !sameDesignSettings(draft, saved);
  const stale = dirty && draft?.revision !== saved?.revision;
  const busy = controller.phase === "saving" || controller.phase === "reading";
  const editing = values !== null && controller.phase === "ready";
  const canSave = editing && !controller.held && !discard && dirty && valid && !stale;

  useLayoutEffect(() => {
    const element = dialog.current;
    if (element === null) return;
    const previous = element.ownerDocument.activeElement;
    if (!element.open) element.showModal();
    general.current?.focus({ preventScroll: true });
    return () => {
      if (element.open) element.close();
      if (previous instanceof HTMLElement && previous.isConnected && !previous.closest("[inert], [hidden]")) {
        previous.focus({ preventScroll: true });
      }
    };
  }, []);
  useLayoutEffect(() => {
    if (tab === "templates" && selected?.id === newTemplate && newTemplate !== null && nameInput.current !== null) {
      nameInput.current.focus({ preventScroll: true });
      nameInput.current.select();
      focusNewTemplate(null);
    }
  }, [newTemplate, selected?.id, tab]);
  useLayoutEffect(() => { if (discard) keepEditing.current?.focus({ preventScroll: true }); }, [discard]);

  function close() {
    if (controller.phase === "saving") return;
    if (discard) resumeEditing();
    else if (dirty) setDiscard(true);
    else controller.closeDialog();
  }

  function resumeEditing() {
    setDiscard(false);
    dialog.current?.querySelector<HTMLButtonElement>('[role="tab"][aria-selected="true"]')?.focus({ preventScroll: true });
  }

  function change(update: (current: DesignSettings) => DesignSettings) {
    if (editing && !discard) setDraft((current) => {
      const source = current ?? saved;
      return source === null ? null : update(source);
    });
  }

  function updateTemplate(id: string, patch: Partial<Pick<DesignTemplate, "name" | "prompt">>) {
    change((current) => ({ ...current, templates: current.templates.map((template) =>
      template.id === id ? { ...template, ...patch } : template) }));
  }

  function addTemplate() {
    if (!editing || !values || values.templates.length >= designTemplateLimit) return;
    const key = globalThis.crypto.randomUUID();
    change((current) => ({ ...current, templates: [...current.templates, { id: key, name: "新模板", prompt: "" }] }));
    setSelection(key);
    focusNewTemplate(key);
  }

  function removeTemplate() {
    if (selected === undefined || selected.id === designClassroomTemplateId) return;
    change((current) => ({ ...current, templates: current.templates.filter((template) => template.id !== selected.id),
      active_template_id: current.active_template_id === selected.id ? designClassroomTemplateId : current.active_template_id }));
    setSelection(designClassroomTemplateId);
  }

  return <dialog id={controller.dialogId} ref={dialog} className="design-settings" aria-labelledby={`${id}-title`}
    onCancel={(event) => { event.preventDefault(); close(); }}
    onKeyDown={(event) => {
      if (event.key !== "Escape") return;
      event.preventDefault();
      event.stopPropagation();
      close();
    }}>
    <form className="design-settings__form" onSubmit={(event) => {
      event.preventDefault();
      if (canSave && normalized !== null) void controller.save(normalized.revision, normalized).then((ok) => {
        if (ok) controller.closeDialog();
      });
    }}>
      <header className="design-settings__header">
        <h2 id={`${id}-title`}>设计设置</h2>
        <button type="button" className="design-settings__icon" title="关闭设置" aria-label="关闭设置"
          disabled={controller.phase === "saving"} onClick={close}>
          <X size={17} aria-hidden="true" />
        </button>
      </header>
      <div className="design-settings__tabs" role="tablist" aria-label="设计设置分类" onKeyDown={(event) => {
        if (!["ArrowLeft", "ArrowRight", "Home", "End"].includes(event.key)) return;
        event.preventDefault();
        const next = event.key === "Home" ? "general" : event.key === "End" ? "templates" : tab === "general" ? "templates" : "general";
        setTab(next);
        event.currentTarget.querySelector<HTMLButtonElement>(`[data-tab="${next}"]`)?.focus();
      }}>
        {tabs.map(({ id: key, label }) => <button type="button" key={key} role="tab" id={`${id}-${key}`}
          data-tab={key} aria-selected={tab === key} aria-controls={`${id}-${key}-panel`} tabIndex={tab === key ? 0 : -1}
          ref={key === "general" ? general : undefined} onClick={() => setTab(key)}>{label}</button>)}
      </div>
      <div className="design-settings__body" aria-busy={busy}>
        {controller.phase === "initial" || controller.phase === "reading" ? <p role="status">正在读取设计设置。</p> : null}
        {controller.notice && <p className="design-settings__error" role="alert">{controller.notice}</p>}
        {controller.phase === "unavailable" && <button type="button" onClick={() => void controller.reload()}>重新读取</button>}
        {stale && controller.phase === "ready" && <div className="design-settings__reconcile">
          <p role="status">当前编辑未保存，需先载入已保存的版本。</p>
          <button type="button" onClick={() => setDraft(null)}>放弃编辑并载入</button>
        </div>}
        <div id={`${id}-general-panel`} role="tabpanel" aria-labelledby={`${id}-general`} hidden={tab !== "general"}>
          {values !== null && <fieldset disabled={!editing || discard}>
            <label className="design-settings__field" htmlFor={`${id}-width`}>
              <span className="design-settings__field-label">对话栏宽度<output htmlFor={`${id}-width`}>{values.view.right_width_percent}%</output></span>
              <input id={`${id}-width`} type="range" min={designRightWidthRange.min} max={designRightWidthRange.max} step={1}
                aria-valuetext={`${values.view.right_width_percent}%`} value={values.view.right_width_percent}
                onChange={(event) => {
                  const right_width_percent = event.currentTarget.valueAsNumber;
                  change((current) => ({ ...current, view: { ...current.view, right_width_percent } }));
                }} />
            </label>
            <label className="design-settings__setting-row">默认缩放
              <select value={values.view.default_zoom_percent} onChange={(event) => {
                const default_zoom_percent = Number(event.currentTarget.value);
                if (isDesignZoomPercent(default_zoom_percent)) change((current) => ({ ...current, view: { ...current.view, default_zoom_percent } }));
              }}>{designZoomPercentages.map((percent) => <option key={percent} value={percent}>{percent}%</option>)}</select>
            </label>
          </fieldset>}
        </div>
        <div id={`${id}-templates-panel`} role="tabpanel" aria-labelledby={`${id}-templates`} hidden={tab !== "templates"}>
          {values !== null && selected !== undefined && <fieldset disabled={!editing || discard}>
            <div className="design-settings__template-tools">
              <label className="design-settings__template-select">编辑模板
                <select value={selected.id} onChange={(event) => setSelection(event.currentTarget.value)}>
                  {values.templates.map((template) => <option key={template.id} value={template.id}>
                    {template.name || "未命名"}{template.id === values.active_template_id ? "（使用中）" : ""}
                  </option>)}
                </select>
              </label>
              <button type="button" className="design-settings__icon" title={values.templates.length < designTemplateLimit
                ? "新增模板" : `最多 ${designTemplateLimit} 份模板`} aria-label="新增模板"
                disabled={values.templates.length >= designTemplateLimit} onClick={addTemplate}>
                <Plus size={17} aria-hidden="true" />
              </button>
              {selected.id === designClassroomTemplateId ? <button type="button" className="design-settings__icon" title="还原内置模板"
                aria-label="还原内置模板" disabled={original === undefined || selected.name === original.name && selected.prompt === original.prompt}
                onClick={() => { if (original !== undefined) updateTemplate(selected.id, { name: original.name, prompt: original.prompt }); }}>
                <RotateCcw size={16} aria-hidden="true" />
              </button> : <button type="button" className="design-settings__icon" data-tone="danger" title="移除此模板"
                aria-label="移除此模板" onClick={removeTemplate}><Trash2 size={16} aria-hidden="true" /></button>}
            </div>
            <label className="design-settings__field">名称
              <input ref={nameInput} type="text" value={selected.name} aria-invalid={!designTemplateNameValid(selected.name) || undefined}
                onChange={(event) => updateTemplate(selected.id, { name: event.currentTarget.value })} />
            </label>
            <label className="design-settings__field">
              <span className="design-settings__field-label">提示词
                <span className="design-settings__capacity">{designTemplatePromptBytes(selected.prompt)} / {designTemplatePromptLimit} B</span>
              </span>
              <textarea rows={8} value={selected.prompt} aria-invalid={!designTemplatePromptValid(selected.prompt) || undefined}
                onChange={(event) => updateTemplate(selected.id, { prompt: event.currentTarget.value })} />
            </label>
          </fieldset>}
        </div>
        {!valid && <p className="design-settings__error" role="alert">请核对模板名称（1 至 {designTemplateNameLimit} 字）和提示词（最多 {designTemplatePromptLimit} 字节）。</p>}
      </div>
      <footer className="design-settings__actions">
        {discard ? <>
          <span role="status">放弃未保存的修改？</span>
          <button type="button" ref={keepEditing} onClick={resumeEditing}>继续编辑</button>
          <button type="button" onClick={controller.closeDialog}>放弃修改</button>
        </> : <>
          <button type="button" disabled={controller.phase === "saving"} onClick={close}>{dirty ? "取消" : "关闭"}</button>
          <button type="submit" data-confirm="true" disabled={!canSave} aria-busy={controller.phase === "saving"}>
            {controller.phase === "saving" ? "保存中" : "保存"}
          </button>
        </>}
      </footer>
    </form>
  </dialog>;
}

export function DesignTemplatePicker({ controller }: ControlProps) {
  const popupId = useId();
  const root = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const list = useRef<HTMLDivElement>(null);
  const [open, setOpen] = useState(false);
  const settings = controller.snapshot?.settings;
  const activeTemplate = settings?.active_template_id;
  const selected = settings?.templates.find((template) => template.id === activeTemplate);
  const label = selected?.name ?? (controller.phase === "unavailable" ? "未读取" : "读取中");
  const disabled = controller.sendBlocked !== null || selected === undefined;
  const visible = open && !disabled;
  const saving = controller.phase === "saving";

  function close(restoreFocus = false) {
    setOpen(false);
    if (restoreFocus) trigger.current?.focus({ preventScroll: true });
  }

  useLayoutEffect(() => {
    if (!visible) return;
    const popup = list.current;
    const button = trigger.current;
    if (!popup || !button) return;
    const surface = popup?.closest<HTMLElement>(".design-chat__body");
    const form = popup?.closest<HTMLFormElement>("form");
    const fit = () => {
      if (!surface || !form) return;
      const top = button.getBoundingClientRect().top;
      if (popup.offsetParent === form) popup.style.insetBlockEnd = `${form.getBoundingClientRect().bottom - top + 5}px`;
      else popup.style.removeProperty("inset-block-end");
      popup.style.maxBlockSize = `${Math.min(240, Math.max(46, top - surface.getBoundingClientRect().top - 10))}px`;
    };
    fit();
    const resize = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(fit);
    if (form) resize?.observe(form);
    if (surface) resize?.observe(surface);
    const option = popup.querySelector<HTMLButtonElement>('[role="option"][aria-selected="true"]');
    option?.focus({ preventScroll: true });
    option?.scrollIntoView?.({ block: "nearest" });
    return () => resize?.disconnect();
  }, [visible]);
  useEffect(() => {
    const element = root.current;
    if (!visible || element === null) return;
    const dismiss = (event: PointerEvent) => { if (!element.contains(event.target as Node)) setOpen(false); };
    element.ownerDocument.addEventListener("pointerdown", dismiss);
    return () => element.ownerDocument.removeEventListener("pointerdown", dismiss);
  }, [visible]);
  useEffect(() => { if (disabled) setOpen(false); }, [disabled]);

  return <div className="conversation-model-picker design-template-picker" ref={root} onBlur={(event) => {
    if (!event.currentTarget.contains(event.relatedTarget)) close();
  }}>
    <button ref={trigger} type="button" className="conversation-model-picker__trigger design-template-picker__trigger"
      aria-label={`使用模板：${label}`} aria-haspopup="listbox" aria-expanded={visible}
      aria-controls={visible ? popupId : undefined} aria-disabled={disabled || undefined} aria-busy={saving}
      aria-describedby={controller.notice === null ? undefined : `${popupId}-notice`}
      title={controller.notice ?? controller.sendBlocked ?? `使用模板：${label}`}
      onClick={() => { if (!disabled) setOpen((value) => !value); }} onKeyDown={(event) => {
        if (disabled || (event.key !== "ArrowUp" && event.key !== "ArrowDown")) return;
        event.preventDefault();
        setOpen(true);
      }}>
      <span className="design-template-picker__value"><span>使用模板</span><strong>{label}</strong></span>
      {saving ? <LoaderCircle className="spin" size={14} aria-hidden="true" /> : controller.notice !== null
        ? <CircleAlert size={14} aria-hidden="true" /> : <ChevronUp size={14} aria-hidden="true" />}
    </button>
    <span className="visually-hidden" role="status" id={`${popupId}-notice`}>{controller.notice}</span>
    {visible && <div ref={list} id={popupId} role="listbox" aria-label="使用模板" className="conversation-model-picker__list design-template-picker__list"
      onKeyDown={(event) => {
        if (event.key === "Escape") {
          event.preventDefault();
          event.stopPropagation();
          close(true);
          return;
        }
        if (!["ArrowUp", "ArrowDown", "Home", "End"].includes(event.key)) return;
        event.preventDefault();
        const options = Array.from(event.currentTarget.querySelectorAll<HTMLButtonElement>('[role="option"]'));
        const index = options.indexOf(event.target as HTMLButtonElement);
        const next = event.key === "Home" ? 0 : event.key === "End" ? options.length - 1
          : Math.max(0, Math.min(options.length - 1, index + (event.key === "ArrowDown" ? 1 : -1)));
        options[next]?.focus();
      }}>
      {settings?.templates.map((template) => {
        const current = selected?.id === template.id;
        return <button type="button" key={template.id} role="option" aria-selected={current} tabIndex={-1}
          onClick={() => { close(true); if (!current) void controller.chooseTemplate(template.id); }}>
          <span>{template.name}</span>{current ? <Check size={15} aria-hidden="true" /> : null}
        </button>;
      })}
    </div>}
  </div>;
}
