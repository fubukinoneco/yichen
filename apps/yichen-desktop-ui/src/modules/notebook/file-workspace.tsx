import type { ReactNode } from "react";
import { Ellipsis, FileInput, FolderOpen, type LucideIcon } from "lucide-react";
import { WorkspaceItemIcon, type WorkspaceItemKind } from "../../components/workspace-item-icon.js";
import { IconButton } from "./ui-controls.js";

export interface NotebookFileAction {
  label: string;
  icon: LucideIcon;
  onClick: () => void;
  disabled?: boolean;
}

export function NotebookFileBar({
  title,
  kind = "document",
  home = false,
  onLibrary,
  onImportFile,
  actions = [],
  children,
}: {
  title: string;
  kind?: WorkspaceItemKind;
  home?: boolean;
  onLibrary?: () => void;
  onImportFile?: (() => void) | undefined;
  actions?: NotebookFileAction[];
  children?: ReactNode;
}) {
  const commands = onImportFile ? [{ icon: FileInput, label: "导入文件", onClick: onImportFile }, ...actions] : actions;
  return (
    <header className="notebook-file-bar" aria-label="文件与保存状态">
      {onLibrary && <IconButton icon={FolderOpen} label="文档库" active={home} onClick={onLibrary} />}
      <WorkspaceItemIcon kind={kind} size={22} />
      <strong className="notebook-file-title" title={title}>{title}</strong>
      <div className="notebook-file-status">{children}</div>
      {commands.length > 0 && (
        <details className="notebook-file-menu" onKeyDown={(event) => {
          if (event.key === "Escape") {
            event.currentTarget.open = false;
            event.currentTarget.querySelector("summary")?.focus();
          }
        }}>
          <summary title="文件与工具" aria-label="文件与工具"><Ellipsis size={18} /></summary>
          <div className="notebook-file-menu-items">
            {commands.map(({ label, icon: Icon, onClick, disabled }) => (
              <button key={label} type="button" disabled={disabled} onClick={(event) => {
                event.currentTarget.closest("details")?.removeAttribute("open");
                onClick();
              }}><Icon size={16} /><span>{label}</span></button>
            ))}
          </div>
        </details>
      )}
    </header>
  );
}
