import {
  createDefaultProfile,
  LEGACY_PROFILE_SCHEMA_VERSION,
  normalizeProfile,
  type PersonProfile,
  PROFILE_SCHEMA_VERSION,
} from "./profile-model.js";

const PROFILE_STORAGE_PREFIX = "yichen.profile.v1";
const PROFILE_QUARANTINE_PREFIX = "yichen.profile.quarantine.v1";
const PROFILE_CHANGE_EVENT = "yichen:profile-change";
const MAX_QUARANTINE_RECORDS = 5;
const MAX_QUARANTINE_RAW_LENGTH = 64_000;

export type ProfileStorage = Pick<
  Storage,
  "getItem" | "setItem" | "removeItem"
>;

export type ProfileSnapshot = Readonly<{
  personId: string;
  generation: number;
  savedAtUtc: string | null;
  profile: PersonProfile;
  recoveredFromCorruption: boolean;
}>;

type ProfileEnvelope = Readonly<{
  schema_version:
    | typeof PROFILE_SCHEMA_VERSION
    | typeof LEGACY_PROFILE_SCHEMA_VERSION;
  person_id: string;
  generation: number;
  saved_at_utc: string;
  profile: PersonProfile;
  checksum: string;
}>;

type ProfileQuarantineRecord = Readonly<{
  quarantined_at_utc: string;
  slot: "a" | "b";
  reason: string;
  raw: string;
}>;

export class ProfileStoreConflictError extends Error {
  readonly expectedGeneration: number;
  readonly actualGeneration: number;

  constructor(expectedGeneration: number, actualGeneration: number) {
    super("profile.storage_conflict");
    this.name = "ProfileStoreConflictError";
    this.expectedGeneration = expectedGeneration;
    this.actualGeneration = actualGeneration;
  }
}

const fallbackStorageValues = new Map<string, string>();
const profileMutationQueues = new Map<string, Promise<void>>();

export class ProfileStore {
  readonly personId: string;
  readonly storage: ProfileStorage;

  constructor(
    personId: string,
    storage: ProfileStorage = resolveProfileStorage(),
  ) {
    this.personId = validateProfilePersonId(personId);
    this.storage = storage;
  }

  load(): ProfileSnapshot {
    const keys = profileStorageKeys(this.personId);
    const valid: ProfileEnvelope[] = [];
    let recoveredFromCorruption = false;

    for (const [slot, key] of [
      ["a", keys.slotA],
      ["b", keys.slotB],
    ] as const) {
      const raw = this.storage.getItem(key);
      if (raw === null) continue;
      try {
        valid.push(parseProfileEnvelope(raw, this.personId));
      } catch (error) {
        recoveredFromCorruption = true;
        quarantineCorruptProfile(
          this.storage,
          keys.quarantine,
          slot,
          raw,
          error instanceof Error ? error.message : "profile.storage_invalid",
        );
        try {
          this.storage.removeItem(key);
        } catch {
          // A read-only store can still recover from the other slot in memory.
        }
      }
    }

    valid.sort((left, right) => right.generation - left.generation);
    const latest = valid[0];
    return {
      personId: this.personId,
      generation: latest?.generation ?? 0,
      savedAtUtc: latest?.saved_at_utc ?? null,
      profile: latest?.profile ?? createDefaultProfile(),
      recoveredFromCorruption,
    };
  }

  save(
    value: PersonProfile,
    expectedGeneration?: number,
    now?: Date,
  ): Promise<ProfileSnapshot> {
    return withProfileMutationLock(this.personId, () =>
      this.saveUnlocked(value, expectedGeneration, now ?? new Date()),
    );
  }

  private saveUnlocked(
    value: PersonProfile,
    expectedGeneration: number | undefined,
    now: Date,
  ): ProfileSnapshot {
    const current = this.load();
    if (
      expectedGeneration !== undefined &&
      expectedGeneration !== current.generation
    ) {
      throw new ProfileStoreConflictError(
        expectedGeneration,
        current.generation,
      );
    }
    const profile = normalizeProfile(value);
    const generation = current.generation + 1;
    const savedAtUtc = validNow(now).toISOString();
    const unsigned = {
      schema_version: PROFILE_SCHEMA_VERSION,
      person_id: this.personId,
      generation,
      saved_at_utc: savedAtUtc,
      profile,
    } as const;
    const envelope: ProfileEnvelope = {
      ...unsigned,
      checksum: profileChecksum(unsigned),
    };
    const keys = profileStorageKeys(this.personId);
    const targetKey = generation % 2 === 0 ? keys.slotA : keys.slotB;
    this.storage.setItem(targetKey, JSON.stringify(envelope));

    const confirmed = this.storage.getItem(targetKey);
    if (confirmed === null) {
      throw new Error("profile.storage_write_failed");
    }
    const parsed = parseProfileEnvelope(confirmed, this.personId);
    if (
      parsed.generation !== generation ||
      parsed.checksum !== envelope.checksum
    ) {
      throw new Error("profile.storage_write_failed");
    }

    dispatchProfileChange(this.personId);
    return {
      personId: this.personId,
      generation,
      savedAtUtc,
      profile,
      recoveredFromCorruption: false,
    };
  }

  saveExclusive(
    value: PersonProfile,
    expectedGeneration?: number,
    now?: Date,
  ): Promise<ProfileSnapshot> {
    return this.save(value, expectedGeneration, now);
  }

  clear(): Promise<void> {
    return withProfileMutationLock(this.personId, () => this.clearUnlocked());
  }

  private clearUnlocked(): void {
    const keys = profileStorageKeys(this.personId);
    this.storage.removeItem(keys.slotA);
    this.storage.removeItem(keys.slotB);
    this.storage.removeItem(keys.quarantine);
    dispatchProfileChange(this.personId);
  }
}

export function profileStorageKeys(personId: string): Readonly<{
  slotA: string;
  slotB: string;
  quarantine: string;
}> {
  const encoded = encodeURIComponent(validateProfilePersonId(personId));
  return {
    slotA: `${PROFILE_STORAGE_PREFIX}:${encoded}:a`,
    slotB: `${PROFILE_STORAGE_PREFIX}:${encoded}:b`,
    quarantine: `${PROFILE_QUARANTINE_PREFIX}:${encoded}`,
  };
}

export function profileChecksum(value: unknown): string {
  const source = JSON.stringify(value);
  let hash = 0x811c9dc5;
  for (let index = 0; index < source.length; index += 1) {
    hash ^= source.charCodeAt(index);
    hash = Math.imul(hash, 0x01000193) >>> 0;
  }
  return hash.toString(16).padStart(8, "0");
}

export function subscribeProfileChanges(
  personId: string,
  listener: () => void,
): () => void {
  const validatedPersonId = validateProfilePersonId(personId);
  const keys = profileStorageKeys(validatedPersonId);
  const target = globalThis as typeof globalThis & {
    addEventListener?: (type: string, listener: EventListener) => void;
    removeEventListener?: (type: string, listener: EventListener) => void;
  };
  const handleChange = (event: Event): void => {
    if ((event as CustomEvent<string>).detail === validatedPersonId) listener();
  };
  const handleStorage = (event: Event): void => {
    const key = (event as StorageEvent).key;
    if (key === keys.slotA || key === keys.slotB) listener();
  };
  target.addEventListener?.(PROFILE_CHANGE_EVENT, handleChange);
  target.addEventListener?.("storage", handleStorage);
  return () => {
    target.removeEventListener?.(PROFILE_CHANGE_EVENT, handleChange);
    target.removeEventListener?.("storage", handleStorage);
  };
}

export function validateProfilePersonId(personId: string): string {
  if (!/^[0-9a-f]{64}$/.test(personId)) {
    throw new Error("profile.person_id_invalid");
  }
  return personId;
}

function parseProfileEnvelope(
  raw: string,
  expectedPersonId: string,
): ProfileEnvelope {
  const value = JSON.parse(raw) as Partial<ProfileEnvelope>;
  if (
    (value.schema_version !== PROFILE_SCHEMA_VERSION &&
      value.schema_version !== LEGACY_PROFILE_SCHEMA_VERSION) ||
    value.person_id !== expectedPersonId ||
    !Number.isSafeInteger(value.generation) ||
    (value.generation ?? 0) < 1 ||
    typeof value.saved_at_utc !== "string" ||
    !Number.isFinite(Date.parse(value.saved_at_utc)) ||
    typeof value.checksum !== "string"
  ) {
    throw new Error("profile.storage_envelope_invalid");
  }
  const storedUnsigned = {
    schema_version: value.schema_version,
    person_id: expectedPersonId,
    generation: value.generation as number,
    saved_at_utc: value.saved_at_utc,
    profile: value.profile,
  } as const;
  if (profileChecksum(storedUnsigned) !== value.checksum) {
    throw new Error("profile.storage_checksum_mismatch");
  }
  const profile = normalizeProfile(value.profile);
  const unsigned = {
    ...storedUnsigned,
    saved_at_utc: new Date(value.saved_at_utc).toISOString(),
    profile,
  } as const;
  return { ...unsigned, checksum: value.checksum };
}

function quarantineCorruptProfile(
  storage: ProfileStorage,
  key: string,
  slot: "a" | "b",
  raw: string,
  reason: string,
): void {
  try {
    const existingRaw = storage.getItem(key);
    const parsed = existingRaw === null ? [] : JSON.parse(existingRaw);
    const existing: ProfileQuarantineRecord[] = Array.isArray(parsed)
      ? parsed
      : [];
    existing.unshift({
      quarantined_at_utc: new Date().toISOString(),
      slot,
      reason: reason.slice(0, 160),
      raw: raw.slice(0, MAX_QUARANTINE_RAW_LENGTH),
    });
    storage.setItem(
      key,
      JSON.stringify(existing.slice(0, MAX_QUARANTINE_RECORDS)),
    );
  } catch {
    try {
      storage.removeItem(key);
    } catch {
      // Quarantine is best-effort; it must not block recovery.
    }
  }
}

function resolveProfileStorage(): ProfileStorage {
  try {
    if (globalThis.localStorage !== undefined) return globalThis.localStorage;
  } catch {
    // Embedded webviews can reject localStorage before their origin is ready.
  }
  return {
    getItem: (key) => fallbackStorageValues.get(key) ?? null,
    setItem: (key, value) => {
      fallbackStorageValues.set(key, value);
    },
    removeItem: (key) => {
      fallbackStorageValues.delete(key);
    },
  };
}

function validNow(now: Date): Date {
  if (!Number.isFinite(now.getTime())) {
    throw new Error("profile.storage_time_invalid");
  }
  return now;
}

function dispatchProfileChange(personId: string): void {
  const target = globalThis as typeof globalThis & {
    dispatchEvent?: (event: Event) => boolean;
  };
  if (typeof CustomEvent !== "undefined") {
    target.dispatchEvent?.(
      new CustomEvent(PROFILE_CHANGE_EVENT, { detail: personId }),
    );
  }
}

async function withProfileMutationLock<T>(
  personId: string,
  action: () => T,
): Promise<T> {
  const lockManager = globalThis.navigator?.locks;
  if (lockManager !== undefined) {
    return lockManager.request(`yichen.profile.mutation:${personId}`, () =>
      action(),
    );
  }

  const previous = profileMutationQueues.get(personId) ?? Promise.resolve();
  let release: () => void = () => undefined;
  const gate = new Promise<void>((resolve) => {
    release = resolve;
  });
  const queued = previous.catch(() => undefined).then(() => gate);
  profileMutationQueues.set(personId, queued);
  await previous.catch(() => undefined);
  try {
    return action();
  } finally {
    release();
    if (profileMutationQueues.get(personId) === queued) {
      profileMutationQueues.delete(personId);
    }
  }
}
