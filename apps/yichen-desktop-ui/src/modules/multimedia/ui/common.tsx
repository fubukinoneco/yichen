import { useId, type KeyboardEvent, type ReactNode } from "react";
import type { LucideIcon } from "lucide-react";
import type { InstanceSnapshot } from "../contracts.js";

export function formatTime(value: number | null): string {
  if (value === null || !Number.isFinite(value)) return "--:--";
  const seconds = Math.max(0, Math.floor(value));
  return `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, "0")}`;
}

export function statusLabel(instance: InstanceSnapshot): string {
  if (instance.loading || instance.media.status === "loading") return "加载中";
  return {
    idle: "就绪", loading: "加载中", ready: "就绪", playing: "播放中",
    paused: "已暂停", ended: "播放结束", error: "播放失败", disposed: "已关闭",
  }[instance.media.status];
}

export function IconButton({ icon: Icon, label, onClick, active = false, disabled = false, className = "" }: {
  icon: LucideIcon; label: string; onClick: () => void; active?: boolean;
  disabled?: boolean | undefined; className?: string;
}) {
  return <button type="button" className={`mm-icon-button ${active ? "is-active" : ""} ${className}`}
    title={label} aria-label={label} aria-pressed={active || undefined}
    disabled={disabled} onClick={onClick}><Icon aria-hidden="true" /></button>;
}

export function Command({ icon: Icon, children, onClick, primary = false, disabled = false }: {
  icon: LucideIcon; children: ReactNode; onClick: () => void;
  primary?: boolean; disabled?: boolean;
}) {
  return <button type="button" className={`mm-button ${primary ? "is-primary" : ""}`}
    disabled={disabled} onClick={onClick}><Icon aria-hidden="true" /><span>{children}</span></button>;
}

export function Empty({ icon: Icon, title, children }: { icon: LucideIcon; title: string; children?: ReactNode }) {
  return <div className="mm-empty"><Icon aria-hidden="true" /><strong>{title}</strong>{children}</div>;
}

export function TabBar<T extends string>({ label, tabs, active, onSelect, className = "", idPrefix }: {
  label: string; tabs: { id: T; label: string; Icon: LucideIcon; count?: number }[];
  active: T; onSelect: (tab: T) => void; className?: string; idPrefix?: string;
}) {
  const generatedId = useId();
  const scope = idPrefix ?? generatedId;
  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    const index = tabs.findIndex((tab) => tab.id === active);
    let next: number;
    if (event.key === "ArrowRight") next = (index + 1) % tabs.length;
    else if (event.key === "ArrowLeft") next = (index + tabs.length - 1) % tabs.length;
    else if (event.key === "Home") next = 0;
    else if (event.key === "End") next = tabs.length - 1;
    else return;
    event.preventDefault();
    const target = tabs[next];
    if (!target) return;
    onSelect(target.id);
    event.currentTarget.querySelectorAll<HTMLButtonElement>('[role="tab"]')[next]?.focus();
  };
  return <div role="tablist" aria-label={label} className={`mm-tabs ${className}`} onKeyDown={onKeyDown}>
    {tabs.map(({ id, label: text, Icon, count }) => <button type="button" role="tab" key={id}
      id={`${scope}-tab-${id}`} aria-controls={`${scope}-panel-${id}`} aria-selected={active === id}
      tabIndex={active === id ? 0 : -1} className={active === id ? "is-active" : ""}
      onClick={() => onSelect(id)}><Icon aria-hidden="true" /><span>{text}</span>
      {count !== undefined && <span className="mm-count">{count}</span>}</button>)}
  </div>;
}
