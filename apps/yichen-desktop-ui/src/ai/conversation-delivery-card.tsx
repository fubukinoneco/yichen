import {
  ArrowUpRight, File, FileArchive, FileAudio, FileCode2, FileImage, FileSpreadsheet, FileText, FileVideo, Folder,
  type LucideIcon, Presentation,
} from "lucide-react";
import "./conversation-delivery-card.css";

const fileIcons = {
  archive: FileArchive, audio: FileAudio, code: FileCode2, directory: Folder, document: FileText, file: File,
  image: FileImage, presentation: Presentation, sheet: FileSpreadsheet, video: FileVideo,
};
type FileKind = keyof typeof fileIcons;

// A presentation preference only. The native owner validates the actual file and association.
export function preferAssociatedApplication(name: string) {
  return /\.(?:docx|xlsx|pptx|odt|ods|odp|pdf|csv|tsv)$/iu.test(name);
}

const extensionKinds: ReadonlyMap<string, FileKind> = new Map([
  ["zip", "archive"], ["7z", "archive"], ["rar", "archive"], ["tar", "archive"], ["gz", "archive"],
  ["wav", "audio"], ["mp3", "audio"], ["flac", "audio"], ["ogg", "audio"], ["m4a", "audio"],
  ["html", "code"], ["htm", "code"], ["js", "code"], ["ts", "code"], ["css", "code"], ["json", "code"],
  ["pdf", "document"], ["doc", "document"], ["docx", "document"], ["md", "document"], ["txt", "document"], ["rtf", "document"],
  ["png", "image"], ["jpg", "image"], ["jpeg", "image"], ["webp", "image"], ["gif", "image"],
  ["ppt", "presentation"], ["pptx", "presentation"], ["odp", "presentation"],
  ["xls", "sheet"], ["xlsx", "sheet"], ["ods", "sheet"], ["csv", "sheet"], ["tsv", "sheet"],
  ["mp4", "video"], ["mov", "video"], ["webm", "video"],
]);

function fileKind(mimeType: string | undefined, extension: string | undefined): FileKind {
  if (mimeType?.startsWith("image/")) return "image";
  if (mimeType?.startsWith("audio/")) return "audio";
  if (mimeType?.startsWith("video/")) return "video";
  return (extension === undefined ? undefined : extensionKinds.get(extension)) ?? "file";
}

export function conversationFileSize(sizeBytes: number): string {
  if (sizeBytes < 1024) return `${sizeBytes} B`;
  if (sizeBytes < 1024 * 1024) return `${(sizeBytes / 1024).toFixed(1)} KB`;
  return `${(sizeBytes / (1024 * 1024)).toFixed(1)} MB`;
}

// The caller supplies the action from an already scoped attachment or offer.
export function ConversationDeliveryCard({
  displayName, sizeBytes, mimeType, targetKind = "file", detail, onOpen, disabled, actionLabel, actionIcon: ActionIcon = ArrowUpRight,
}: Readonly<{
  displayName: string;
  sizeBytes?: number;
  mimeType?: string;
  targetKind?: "file" | "directory";
  detail?: string;
  onOpen?: () => void;
  disabled?: boolean;
  actionLabel?: string;
  actionIcon?: LucideIcon;
}>) {
  const isDirectory = targetKind === "directory";
  const extension = isDirectory ? undefined : /\.([A-Za-z0-9]{1,8})$/u.exec(displayName)?.[1]?.toLowerCase();
  const kind = isDirectory ? "directory" : fileKind(mimeType, extension);
  const Icon = fileIcons[kind];
  const metadata = [isDirectory ? "文件夹" : extension?.toUpperCase() ?? "文件",
    isDirectory || sizeBytes === undefined ? undefined : conversationFileSize(sizeBytes), detail]
    .filter((value) => value !== undefined).join(" · ");
  const body = <>
    <span className="conversation-delivery-card__type" aria-hidden="true"><Icon size={17} /></span>
    <span className="conversation-delivery-card__copy">
      <strong>{displayName}</strong>
      <small>{metadata}</small>
    </span>
  </>;
  if (onOpen === undefined) return <div className="conversation-delivery-card" data-file-kind={kind} title={displayName}>{body}</div>;
  const label = actionLabel ?? (isDirectory ? `打开文件夹：${displayName}` : `查看${displayName}`);
  return <button type="button" className="conversation-delivery-card" data-file-kind={kind}
    title={`${label} · ${metadata}`} aria-label={label} disabled={disabled} onClick={onOpen}>
    {body}
    <ActionIcon className="conversation-delivery-card__action" size={15} aria-hidden="true" />
  </button>;
}
