import { deleteProfileAvatarAsset } from "./profile-avatar-assets.js";
import { ProfileStore, validateProfilePersonId } from "./profile-store.js";

const CLEANUP_SCHEMA_VERSION = 1 as const;
const CLEANUP_STORAGE_PREFIX = "yichen.profile.avatar_cleanup.v1";
const MAX_CLEANUP_ENTRIES = 128;
const MAX_CLEANUP_RAW_LENGTH = 64_000;
const ASSET_ID_PATTERN = /^visual-[0-9a-f]{32}$/;

export type ProfileAvatarCleanupEntry = Readonly<{
  personId: string;
  assetId: string;
}>;

export type ProfileAvatarCleanupStorage = Pick<
  Storage,
  "getItem" | "setItem" | "removeItem"
>;

export type ProfileAvatarCleanupRetryPorts = Readonly<{
  currentAvatarAssetId: (personId: string) => string | null;
  remove: (entry: ProfileAvatarCleanupEntry) => Promise<void>;
}>;

type CleanupEnvelope = Readonly<{
  schema_version: typeof CLEANUP_SCHEMA_VERSION;
  generation: number;
  saved_at_utc: string;
  entries: readonly ProfileAvatarCleanupEntry[];
  checksum: string;
}>;

type CleanupSnapshot = Readonly<{
  generation: number;
  entries: readonly ProfileAvatarCleanupEntry[];
}>;

const cleanupMutationQueues = new Map<string, Promise<void>>();
let cleanupRetryInFlight: Promise<void> | null = null;
const defaultRetryPorts: ProfileAvatarCleanupRetryPorts = {
  currentAvatarAssetId: (personId) =>
    new ProfileStore(personId).load().profile.avatarAssetId,
  remove: (entry) => deleteProfileAvatarAsset(entry.personId, entry.assetId),
};

export function profileAvatarCleanupStorageKeys(): Readonly<{
  slotA: string;
  slotB: string;
}> {
  return {
    slotA: `${CLEANUP_STORAGE_PREFIX}:a`,
    slotB: `${CLEANUP_STORAGE_PREFIX}:b`,
  };
}

export function loadProfileAvatarCleanupJournal(
  storage: ProfileAvatarCleanupStorage | null = resolveCleanupStorage(),
): readonly ProfileAvatarCleanupEntry[] {
  return loadCleanupSnapshot(storage).entries;
}

export async function enqueueProfileAvatarCleanup(
  entry: ProfileAvatarCleanupEntry,
  storage: ProfileAvatarCleanupStorage | null = resolveCleanupStorage(),
): Promise<boolean> {
  const normalized = normalizeCleanupEntry(entry);
  if (storage === null) return false;
  return withCleanupMutationLock(async () => {
    try {
      const current = loadCleanupSnapshot(storage);
      const key = cleanupEntryKey(normalized);
      if (current.entries.some((item) => cleanupEntryKey(item) === key)) {
        return true;
      }
      writeCleanupSnapshot(
        storage,
        [...current.entries, normalized],
        current.generation,
      );
      return true;
    } catch {
      return false;
    }
  });
}

export async function dequeueProfileAvatarCleanup(
  entry: ProfileAvatarCleanupEntry,
  storage: ProfileAvatarCleanupStorage | null = resolveCleanupStorage(),
): Promise<boolean> {
  const normalized = normalizeCleanupEntry(entry);
  if (storage === null) return false;
  return withCleanupMutationLock(async () => {
    try {
      const current = loadCleanupSnapshot(storage);
      const key = cleanupEntryKey(normalized);
      const entries = current.entries.filter(
        (item) => cleanupEntryKey(item) !== key,
      );
      if (entries.length === current.entries.length) return true;
      writeCleanupSnapshot(storage, entries, current.generation);
      return true;
    } catch {
      return false;
    }
  });
}

export function retryProfileAvatarCleanupJournal(
  storage: ProfileAvatarCleanupStorage | null = resolveCleanupStorage(),
  ports: ProfileAvatarCleanupRetryPorts = defaultRetryPorts,
): Promise<void> {
  if (cleanupRetryInFlight !== null) return cleanupRetryInFlight;
  const operation = (async () => {
    for (const entry of loadProfileAvatarCleanupJournal(storage)) {
      try {
        if (ports.currentAvatarAssetId(entry.personId) !== entry.assetId) {
          await ports.remove(entry);
        }
        await dequeueProfileAvatarCleanup(entry, storage);
      } catch {
        // Keep the verified journal entry for the next startup retry.
      }
    }
  })();
  cleanupRetryInFlight = operation;
  const release = () => {
    if (cleanupRetryInFlight === operation) cleanupRetryInFlight = null;
  };
  void operation.then(release, release);
  return operation;
}

function loadCleanupSnapshot(
  storage: ProfileAvatarCleanupStorage | null,
): CleanupSnapshot {
  if (storage === null) return { generation: 0, entries: [] };
  const keys = profileAvatarCleanupStorageKeys();
  const valid: CleanupEnvelope[] = [];
  for (const key of [keys.slotA, keys.slotB]) {
    let raw: string | null;
    try {
      raw = storage.getItem(key);
    } catch {
      continue;
    }
    if (raw === null) continue;
    try {
      valid.push(parseCleanupEnvelope(raw));
    } catch {
      try {
        storage.removeItem(key);
      } catch {
        // A prior valid slot can still be used when storage is read-only.
      }
    }
  }
  valid.sort((left, right) => right.generation - left.generation);
  const latest = valid[0];
  return {
    generation: latest?.generation ?? 0,
    entries: latest?.entries ?? [],
  };
}

function writeCleanupSnapshot(
  storage: ProfileAvatarCleanupStorage,
  entries: readonly ProfileAvatarCleanupEntry[],
  previousGeneration: number,
): void {
  const normalizedEntries = normalizeCleanupEntries(entries);
  const generation = previousGeneration + 1;
  const unsigned = {
    schema_version: CLEANUP_SCHEMA_VERSION,
    generation,
    saved_at_utc: new Date().toISOString(),
    entries: normalizedEntries,
  } as const;
  const envelope: CleanupEnvelope = {
    ...unsigned,
    checksum: cleanupChecksum(unsigned),
  };
  const keys = profileAvatarCleanupStorageKeys();
  const target = generation % 2 === 0 ? keys.slotA : keys.slotB;
  storage.setItem(target, JSON.stringify(envelope));
  const confirmed = storage.getItem(target);
  if (
    confirmed === null ||
    parseCleanupEnvelope(confirmed).generation !== generation
  ) {
    throw new Error("profile.avatar_cleanup_write_failed");
  }
}

function parseCleanupEnvelope(raw: string): CleanupEnvelope {
  if (raw.length > MAX_CLEANUP_RAW_LENGTH) {
    throw new Error("profile.avatar_cleanup_too_large");
  }
  const source = JSON.parse(raw) as Partial<CleanupEnvelope>;
  if (
    source.schema_version !== CLEANUP_SCHEMA_VERSION ||
    !Number.isSafeInteger(source.generation) ||
    (source.generation ?? 0) < 1 ||
    typeof source.saved_at_utc !== "string" ||
    !Number.isFinite(Date.parse(source.saved_at_utc)) ||
    !Array.isArray(source.entries) ||
    typeof source.checksum !== "string"
  ) {
    throw new Error("profile.avatar_cleanup_invalid");
  }
  const entries = normalizeCleanupEntries(source.entries);
  const unsigned = {
    schema_version: CLEANUP_SCHEMA_VERSION,
    generation: source.generation as number,
    saved_at_utc: new Date(source.saved_at_utc).toISOString(),
    entries,
  } as const;
  if (cleanupChecksum(unsigned) !== source.checksum) {
    throw new Error("profile.avatar_cleanup_checksum_mismatch");
  }
  return { ...unsigned, checksum: source.checksum };
}

function normalizeCleanupEntries(
  entries: readonly unknown[],
): readonly ProfileAvatarCleanupEntry[] {
  if (!Array.isArray(entries) || entries.length > MAX_CLEANUP_ENTRIES) {
    throw new Error("profile.avatar_cleanup_capacity");
  }
  const unique = new Map<string, ProfileAvatarCleanupEntry>();
  for (const entry of entries) {
    const normalized = normalizeCleanupEntry(entry);
    unique.set(cleanupEntryKey(normalized), normalized);
  }
  return [...unique.values()].sort((left, right) =>
    cleanupEntryKey(left).localeCompare(cleanupEntryKey(right)),
  );
}

function normalizeCleanupEntry(value: unknown): ProfileAvatarCleanupEntry {
  if (typeof value !== "object" || value === null) {
    throw new Error("profile.avatar_cleanup_entry_invalid");
  }
  const entry = value as Partial<ProfileAvatarCleanupEntry>;
  if (
    typeof entry.personId !== "string" ||
    typeof entry.assetId !== "string" ||
    !ASSET_ID_PATTERN.test(entry.assetId)
  ) {
    throw new Error("profile.avatar_cleanup_entry_invalid");
  }
  return {
    personId: validateProfilePersonId(entry.personId),
    assetId: entry.assetId,
  };
}

function cleanupEntryKey(entry: ProfileAvatarCleanupEntry): string {
  return `${entry.personId}:${entry.assetId}`;
}

function cleanupChecksum(value: unknown): string {
  const source = JSON.stringify(value);
  let hash = 0x811c9dc5;
  for (let index = 0; index < source.length; index += 1) {
    hash ^= source.charCodeAt(index);
    hash = Math.imul(hash, 0x01000193) >>> 0;
  }
  return hash.toString(16).padStart(8, "0");
}

function resolveCleanupStorage(): ProfileAvatarCleanupStorage | null {
  try {
    return globalThis.localStorage ?? null;
  } catch {
    return null;
  }
}

async function withCleanupMutationLock<T>(
  action: () => Promise<T>,
): Promise<T> {
  const lockManager = globalThis.navigator?.locks;
  if (lockManager !== undefined) {
    return lockManager.request(
      "yichen.profile.avatar_cleanup.mutation",
      action,
    );
  }
  const key = "global";
  const previous = cleanupMutationQueues.get(key) ?? Promise.resolve();
  let release: () => void = () => undefined;
  const gate = new Promise<void>((resolve) => {
    release = resolve;
  });
  const queued = previous.catch(() => undefined).then(() => gate);
  cleanupMutationQueues.set(key, queued);
  await previous.catch(() => undefined);
  try {
    return await action();
  } finally {
    release();
    if (cleanupMutationQueues.get(key) === queued) {
      cleanupMutationQueues.delete(key);
    }
  }
}
