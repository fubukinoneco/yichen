import type React from "react";
import { useEffect, useRef } from "react";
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

export function Modal({ title, children, onClose, wide = false }: {
  title: string; children: React.ReactNode; onClose(): void; wide?: boolean;
}) {
  const ref = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    const dialog = ref.current; if (!dialog) return;
    dialog.showModal(); dialog.querySelector<HTMLElement>("[data-initial-focus]")?.focus();
  }, []);
  return <dialog ref={ref} className={`dialog ${wide ? "wide" : ""}`}
    onCancel={(event) => { event.preventDefault(); event.stopPropagation(); onClose(); }}
    onKeyDown={(event) => { if (event.key === "Escape") event.stopPropagation(); }}
    onClick={(event) => { if (event.target === ref.current) onClose(); }}>
    <header><h2>{title}</h2><IconButton icon={X} label="关闭" onClick={onClose} /></header>{children}
  </dialog>;
}
