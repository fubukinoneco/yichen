import { Archive, Clapperboard, File, FileText, Folder, HardDrive, Image, Music2, Package, Presentation, Shapes, Sheet, type LucideIcon } from "lucide-react";
import "./workspace-item-icon.css";

export type WorkspaceItemKind = "folder" | "drive" | "file" | "document" | "workbook" | "presentation" | "canvas" | "image" | "audio" | "video" | "archive" | "package";

const icons: Record<WorkspaceItemKind, LucideIcon> = {
  folder: Folder,
  drive: HardDrive,
  file: File,
  document: FileText,
  workbook: Sheet,
  presentation: Presentation,
  canvas: Shapes,
  image: Image,
  audio: Music2,
  video: Clapperboard,
  archive: Archive,
  package: Package,
};

// Callers supply their existing presentation kind; this is not a file classifier.
export function WorkspaceItemIcon({ kind, size = 22, className = "" }: Readonly<{
  kind: WorkspaceItemKind;
  size?: number;
  className?: string;
}>) {
  const Icon = icons[kind];
  return <Icon aria-hidden="true" size={size} strokeWidth={1.65}
    className={`workspace-item-symbol workspace-item-symbol--${kind} ${className}`} />;
}
