export type LocalFileOperationReference = Readonly<{
  scope: string;
  operationId: string;
  label: string;
}>;

export interface LocalFileReferenceStorage {
  read(): string | null;
  write(value: string): void;
}

const STORAGE_KEY = "yichen.local-files.pending-references.v1";
const LABELS = ["创建文件", "创建文件夹", "重命名", "移动", "移入应用回收区", "文件夹目标", "恢复回收项目", "永久清理回收项目", "上传文件", "下载文件"];
const CAPACITY = 32;

function browserStorage(): LocalFileReferenceStorage | null {
  if (typeof localStorage === "undefined") return null;
  return { read: () => localStorage.getItem(STORAGE_KEY), write: value => localStorage.setItem(STORAGE_KEY, value) };
}

function valid(value: unknown): value is LocalFileOperationReference {
  if (typeof value !== "object" || value === null) return false;
  const item = value as Record<string, unknown>;
  return Object.keys(item).sort().join(",") === "label,operationId,scope" &&
    typeof item.scope === "string" && item.scope.length > 0 && item.scope.length <= 512 &&
    typeof item.operationId === "string" && /^[a-f0-9]{32}$/.test(item.operationId) &&
    typeof item.label === "string" && LABELS.includes(item.label);
}

let sharedReferences: LocalFilesPendingReferences | undefined;

export function localFilesPendingReferences(): LocalFilesPendingReferences {
  sharedReferences ??= new LocalFilesPendingReferences();
  return sharedReferences;
}

// Only bounded UI recovery references live here. No request, path, file handle,
// result or permission is persisted; every resolution comes from the owner.
export class LocalFilesPendingReferences {
  private references: LocalFileOperationReference[];
  private readonly invalidReferences: unknown[] = [];
  private readonly blockedScopes = new Set<string>();

  constructor(private readonly storage: LocalFileReferenceStorage | null = browserStorage()) {
    const raw = storage?.read();
    if (raw === null || raw === undefined) { this.references = []; return; }
    if (raw.length > 64 * 1024) throw new Error("local_files.recovery_reference_invalid");
    const values: unknown = JSON.parse(raw);
    if (!Array.isArray(values) || values.length > CAPACITY) throw new Error("local_files.recovery_reference_invalid");
    this.references = [];
    for (const value of values) {
      if (valid(value)) {
        if (this.references.some(item => item.scope === value.scope)) this.blockedScopes.add(value.scope);
        this.references.push(value);
      } else {
        // Keep malformed evidence, but do not disable unrelated valid sources.
        this.invalidReferences.push(value);
        if (typeof value === "object" && value !== null && typeof value.scope === "string") this.blockedScopes.add(value.scope);
      }
    }
    if (values.length > 0 && this.references.length === 0) throw new Error("local_files.recovery_reference_invalid");
  }

  get(scope: string): LocalFileOperationReference | null {
    if (this.blockedScopes.has(scope)) throw new Error("local_files.recovery_reference_invalid");
    return this.references.find(value => value.scope === scope) ?? null;
  }

  retain(value: LocalFileOperationReference): void {
    if (!valid(value)) throw new Error("local_files.recovery_reference_invalid");
    const previous = this.get(value.scope);
    if (previous !== null && previous.operationId !== value.operationId) throw new Error("local_files.effect_uncertain");
    if (previous === null && this.references.length + this.invalidReferences.length >= CAPACITY) throw new Error("local_files.recovery_reference_full");
    const next = [...this.references.filter(reference => reference.scope !== value.scope), value];
    this.write(next);
    this.references = next;
  }

  finish(scope: string, operationId: string): void {
    this.get(scope);
    const next = this.references.filter(reference => reference.scope !== scope || reference.operationId !== operationId);
    this.write(next);
    this.references = next;
  }

  private write(next: LocalFileOperationReference[]): void {
    if (this.storage === null) throw new Error("local_files.recovery_reference_unavailable");
    this.storage.write(JSON.stringify([...next, ...this.invalidReferences]));
  }
}
