import { ChevronDown, ClipboardPaste, Download, Ellipsis, FilePlus, FolderPlus, Pencil, Play, Plus, Scissors, Shield, Trash2, Upload, X } from "lucide-react";
import { Fragment, useEffect, useRef, type MouseEvent, type ReactNode } from "react";
import { fileNameValid } from "./local-files-actions-controller.js";
import type { LocalFileCommand } from "./local-files-presentation.js";

export const fileCommandLabels: Record<LocalFileCommand, string> = {
  create_file: "新建空文件", mkdir: "新建文件夹", rename: "重命名", delete: "移入应用回收区",
  upload: "上传文件", download: "下载文件", authorization: "文件夹授权",
  cut: "剪切", paste: "粘贴", cancel_cut: "取消剪切",
};
const commandIcons = { create_file: FilePlus, mkdir: FolderPlus, rename: Pencil, delete: Trash2,
  upload: Upload, download: Download, authorization: Shield, cut: Scissors, paste: ClipboardPaste, cancel_cut: X };

export function LocalFilesToolbar({ commands, disabled, onCommand, onOpenFile, openFileLabel, onDownloadOptions,
  navigation, location, presentation, search, more }: Readonly<{
  commands: ReadonlyArray<LocalFileCommand>;
  disabled: boolean;
  onCommand: (command: LocalFileCommand) => void;
  onOpenFile?: (() => void) | undefined;
  openFileLabel?: string | undefined;
  onDownloadOptions?: ((event: MouseEvent<HTMLButtonElement>) => void) | undefined;
  navigation?: ReactNode;
  location?: ReactNode;
  presentation?: ReactNode;
  search?: ReactNode;
  more?: ReactNode;
}>) {
  const toolbar = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (typeof document === "undefined") return;
    const close = (event: PointerEvent) => {
      if (!toolbar.current?.contains(event.target as Node)) toolbar.current?.querySelectorAll("details[open]").forEach(node => node.removeAttribute("open"));
    };
    document.addEventListener("pointerdown", close);
    return () => document.removeEventListener("pointerdown", close);
  }, []);
  const commandButton = (command: LocalFileCommand, menu = false) => {
    const Icon = commandIcons[command];
    return <Fragment key={command}><button type="button" title={fileCommandLabels[command]} aria-label={fileCommandLabels[command]}
      disabled={disabled && command !== "cancel_cut"} onClick={() => onCommand(command)}><Icon size={17} />{menu ? <span>{fileCommandLabels[command]}</span> : null}</button>
      {command !== "download" || onDownloadOptions === undefined ? null : <button type="button" title="下载选项" aria-label="下载选项"
        aria-haspopup="menu" disabled={disabled} onClick={onDownloadOptions}><ChevronDown size={15} /></button>}</Fragment>;
  };
  const creation = commands.filter(command => command === "mkdir" || command === "create_file");
  const primary = (["cut", "paste", "rename", "delete"] as const).filter(command => commands.includes(command));
  const transfers = commands.filter(command => command === "upload" || command === "download");
  const secondary = commands.filter(command => command === "authorization" || command === "cancel_cut");
  return <>
    {navigation === undefined && location === undefined && search === undefined ? null : <div className="local-files__address-row">
      <div className="local-files__tools">{navigation}</div>{location}{search}
    </div>}
    <div ref={toolbar} className="local-files__toolbar" role="toolbar" aria-label="文件操作" onClick={event => {
      const target = event.target as Element;
      if (target.closest("button")) target.closest("details")?.removeAttribute("open");
      if (target.closest("summary")) {
        const current = target.closest("details");
        toolbar.current?.querySelectorAll("details[open]").forEach(node => { if (node !== current) node.removeAttribute("open"); });
      }
    }} onKeyDown={event => {
      if (event.key !== "Escape") return;
      const opened = toolbar.current?.querySelectorAll<HTMLDetailsElement>("details[open]");
      if (opened?.length) {
        event.preventDefault(); event.stopPropagation();
        opened.forEach(node => {
          if (node.contains(event.target as Node)) node.querySelector<HTMLElement>("summary")?.focus();
          node.removeAttribute("open");
        });
      }
    }}>
      {creation.length === 0 ? null : <details className="local-files__menu"><summary title="新建" aria-label="新建"><Plus size={17} /><span>新建</span></summary>
        <div className="local-files__popup">{creation.map(command => commandButton(command, true))}</div></details>}
      <div className="local-files__tools">{primary.map(command => commandButton(command))}</div>
      <div className="local-files__tools local-files__transfer-tools">{transfers.map(command => commandButton(command))}</div>
      <div className="local-files__tools local-files__presentation">{presentation}</div>
      <details className="local-files__menu local-files__more"><summary title="更多操作" aria-label="更多操作"><Ellipsis size={17} /></summary>
        <div className="local-files__popup"><div className="local-files__menu-transfers">{transfers.map(command => commandButton(command, true))}</div>
          {secondary.map(command => commandButton(command, true))}{onOpenFile === undefined ? null : <button type="button" title={openFileLabel} aria-label={openFileLabel}
            disabled={disabled} onClick={onOpenFile}><Play size={17} /><span>{openFileLabel}</span></button>}{more}</div>
      </details>
    </div>
  </>;
}

export function LocalFileNameEditor({ kind, initialName, location, busy, onCancel, onSubmit }: Readonly<{
  kind: "create_file" | "mkdir" | "rename";
  initialName: string;
  location: string;
  busy: boolean;
  onCancel: () => void;
  onSubmit: (name: string) => void;
}>) {
  const input = useRef<HTMLInputElement>(null);
  useEffect(() => { input.current?.focus(); input.current?.select(); }, []);
  return <form className="local-files__name-editor" aria-label={fileCommandLabels[kind]} onSubmit={event => {
    event.preventDefault();
    const name = input.current?.value ?? "";
    if (fileNameValid(name)) onSubmit(name);
    else { input.current?.setCustomValidity("请输入一个文件或文件夹名称，不使用路径。"); input.current?.reportValidity(); }
  }}>
    <span className="local-files__editor-target" title={location}>{location}</span>
    <label><span>{fileCommandLabels[kind]}</span><input ref={input} defaultValue={initialName} disabled={busy}
      aria-label="名称" required maxLength={255} onChange={event => event.currentTarget.setCustomValidity("")} onKeyDown={event => {
        if (event.key === "Escape" && !busy) { event.preventDefault(); onCancel(); }
      }} /></label>
    <button type="submit" disabled={busy}>确认</button>
    <button type="button" aria-label="取消命名" title="取消" disabled={busy} onClick={onCancel}><X size={16} /></button>
  </form>;
}
