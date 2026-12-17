import type React from "react";
import { useEffect, useId, useRef } from "react";
import { X } from "lucide-react";

type IconComponent = React.ComponentType<{ size?: number; strokeWidth?: number; className?: string }>;

export function IconButton({ icon: Icon, label, onClick, disabled, active = false, className = "" }: {
  icon: IconComponent; label: string; onClick(): void; disabled?: boolean; active?: boolean; className?: string;
}) {
  return <button type="button" className={`icon-button ${active ? "active" : ""} ${className}`} title={label}
    aria-label={label} aria-pressed={active} disabled={disabled} onMouseDown={(event) => event.preventDefault()} onClick={onClick}><Icon size={17} /></button>;
}

export function CommandButton({ icon: Icon, children, onClick, disabled, primary = false }: {
  icon: IconComponent; children: React.ReactNode; onClick(): void; disabled?: boolean; primary?: boolean;
}) {
  return <button type="button" className={`command-button ${primary ? "primary" : ""}`} disabled={disabled}
    onMouseDown={(event) => event.preventDefault()} onClick={onClick}><Icon size={16} />{children}</button>;
}

export function Modal({ title, children, onClose, wide = false, className = "", closeDisabled = false }: {
  title: string; children: React.ReactNode; onClose(): void; wide?: boolean; className?: string; closeDisabled?: boolean;
}) {
  const ref = useRef<HTMLDialogElement>(null);
  const titleId = useId();
  const close = () => { if (!closeDisabled) onClose(); };
  useEffect(() => {
    const dialog = ref.current; if (!dialog) return;
    dialog.showModal(); dialog.querySelector<HTMLElement>("[data-initial-focus]")?.focus();
  }, []);
  return <dialog ref={ref} className={`dialog ${wide ? "wide" : ""} ${className}`} aria-labelledby={titleId}
    onCancel={(event) => { event.preventDefault(); event.stopPropagation(); close(); }}
    onKeyDown={(event) => { if (event.key === "Escape") event.stopPropagation(); }}
    onClick={(event) => { if (event.target === ref.current) close(); }}>
    <header><h2 id={titleId}>{title}</h2><IconButton icon={X} label="关闭" disabled={closeDisabled} onClick={close} /></header>{children}
  </dialog>;
}
