import assert from "node:assert/strict";
import test, { after } from "node:test";

import { renderToStaticMarkup } from "react-dom/server";

import {
  type ProfileAvatarAssetPorts,
  profileAvatarOwner,
  profileAvatarPickerRequest,
  selectProfileAvatar,
} from "../src/components/profile/profile-avatar-assets.js";
import {
  dequeueProfileAvatarCleanup,
  enqueueProfileAvatarCleanup,
  loadProfileAvatarCleanupJournal,
  profileAvatarCleanupStorageKeys,
  retryProfileAvatarCleanupJournal,
} from "../src/components/profile/profile-avatar-cleanup.js";
import {
  createDefaultProfile,
  createProfileContactMethod,
  createProfileLink,
  isIanaTimezone,
  normalizeProfile,
  type PersonProfile,
  ProfileValidationError,
} from "../src/components/profile/profile-model.js";
import { ProfilePage } from "../src/components/profile/profile-page.js";
import {
  type ProfileStorage,
  ProfileStore,
  ProfileStoreConflictError,
  profileChecksum,
  profileStorageKeys,
} from "../src/components/profile/profile-store.js";
import { ProfileSummary } from "../src/components/profile/profile-summary.js";
import { ServerMemberPublicCard } from "../src/components/profile/server-member-public-card.js";

const PERSON_A = "a".repeat(64);
const PERSON_B = "b".repeat(64);

// The bundled Node LockManager retains a lock after a synchronous callback error.
// These memory-storage tests exercise the existing non-browser mutation queue.
const nodeNavigator = globalThis.navigator;
if (nodeNavigator !== undefined) {
  const locks = Object.getOwnPropertyDescriptor(nodeNavigator, "locks");
  Object.defineProperty(nodeNavigator, "locks", { configurable: true, value: undefined });
  after(() => {
    if (locks) Object.defineProperty(nodeNavigator, "locks", locks);
    else Reflect.deleteProperty(nodeNavigator, "locks");
  });
}

class MemoryStorage implements ProfileStorage {
  readonly values = new Map<string, string>();

  getItem(key: string): string | null {
    return this.values.get(key) ?? null;
  }

  setItem(key: string, value: string): void {
    this.values.set(key, value);
  }

  removeItem(key: string): void {
    this.values.delete(key);
  }
}

function completeProfile(name = "林一辰"): PersonProfile {
  return normalizeProfile({
    ...createDefaultProfile(),
    displayName: name,
    bio: "设计可靠、安静的软件体验。",
    region: "中国香港",
    timezone: "Asia/Hong_Kong",
    status: { availability: "focused", message: "正在构建个人空间" },
    skills: ["TypeScript", "产品设计"],
    links: [
      createProfileLink(
        "个人主页",
        "https://example.com/profile",
        "profile-link-abcdefgh",
      ),
    ],
    contactMethods: [
      createProfileContactMethod(
        "工作邮箱",
        "lin@example.com",
        "profile-contact-abcdefgh",
      ),
    ],
    interests: ["桌游", "交互设计"],
    preferences: ["异步优先", "结论先行"],
    privacy: {
      visibility: "public",
      showRegion: true,
      showTimezone: true,
      showStatus: true,
      showSkills: true,
      showLinks: true,
      showContacts: true,
      showInterests: true,
      showPreferences: true,
    },
  });
}

test("profile model validates rich local fields and IANA timezones", () => {
  const profile = completeProfile();
  assert.equal(profile.displayName, "林一辰");
  assert.equal(profile.timezone, "Asia/Hong_Kong");
  assert.equal(profile.status.availability, "focused");
  assert.deepEqual(profile.interests, [
    "桌游",
    "交互设计",
    "TypeScript",
    "产品设计",
    "异步优先",
    "结论先行",
  ]);
  assert.equal("skills" in profile, false);
  assert.equal("preferences" in profile, false);
  assert.equal(profile.contactMethods[0]?.value, "lin@example.com");
  assert.equal(profile.links[0]?.url, "https://example.com/profile");
  assert.equal(isIanaTimezone("Asia/Shanghai"), true);
  assert.equal(isIanaTimezone("Mars/Olympus_Mons"), false);

  assert.throws(
    () =>
      normalizeProfile({
        ...profile,
        links: [
          createProfileLink(
            "危险链接",
            "javascript:alert(1)",
            "profile-link-ijklmnop",
          ),
        ],
      }),
    ProfileValidationError,
  );
});

test("profile store is person-keyed, versioned, verified, and conflict-aware", async () => {
  const storage = new MemoryStorage();
  const storeA = new ProfileStore(PERSON_A, storage);
  const storeB = new ProfileStore(PERSON_B, storage);
  const first = await storeA.save(
    completeProfile("甲"),
    0,
    new Date("2026-07-18T01:00:00.000Z"),
  );
  const second = await storeA.save(
    completeProfile("甲的新名称"),
    first.generation,
    new Date("2026-07-18T02:00:00.000Z"),
  );

  assert.equal(second.generation, 2);
  assert.equal(storeA.load().profile.displayName, "甲的新名称");
  assert.equal(storeB.load().profile.displayName, "");
  assert.match(profileStorageKeys(PERSON_A).slotA, /yichen\.profile\.v1/);
  assert.notEqual(
    profileStorageKeys(PERSON_A).slotA,
    profileStorageKeys(PERSON_B).slotA,
  );
  await assert.rejects(
    storeA.save(completeProfile("冲突"), first.generation),
    ProfileStoreConflictError,
  );
});

test("profile store quarantines a damaged newest slot and recovers the prior copy", async () => {
  const storage = new MemoryStorage();
  const store = new ProfileStore(PERSON_A, storage);
  const first = await store.save(
    completeProfile("可靠副本"),
    0,
    new Date("2026-07-18T01:00:00.000Z"),
  );
  await store.save(
    completeProfile("损坏副本"),
    first.generation,
    new Date("2026-07-18T02:00:00.000Z"),
  );
  const keys = profileStorageKeys(PERSON_A);
  const currentRaw = storage.getItem(keys.slotA);
  assert.ok(currentRaw);
  const tampered = JSON.parse(currentRaw) as {
    profile: { displayName: string };
  };
  tampered.profile.displayName = "被篡改的资料";
  storage.setItem(keys.slotA, JSON.stringify(tampered));

  const recovered = store.load();
  assert.equal(recovered.recoveredFromCorruption, true);
  assert.equal(recovered.generation, 1);
  assert.equal(recovered.profile.displayName, "可靠副本");
  assert.equal(storage.getItem(keys.slotA), null);
  const quarantine = JSON.parse(
    storage.getItem(keys.quarantine) ?? "[]",
  ) as Array<{
    slot?: string;
    raw?: string;
  }>;
  assert.equal(quarantine[0]?.slot, "a");
  assert.match(quarantine[0]?.raw ?? "", /被篡改的资料/);
});

test("profile store merges every verified v1 tag field without data loss", () => {
  const storage = new MemoryStorage();
  const legacyProfile = JSON.parse(
    JSON.stringify(completeProfile("旧版资料")),
  ) as Record<string, unknown>;
  legacyProfile.skills = Array.from(
    { length: 24 },
    (_, index) => `旧技能-${index + 1}`,
  );
  legacyProfile.interests = Array.from(
    { length: 24 },
    (_, index) => `旧兴趣-${index + 1}`,
  );
  legacyProfile.preferences = Array.from(
    { length: 24 },
    (_, index) => `旧偏好-${index + 1}`,
  );
  delete legacyProfile.contactMethods;
  const legacyPrivacy = legacyProfile.privacy as Record<string, unknown>;
  delete legacyPrivacy.showContacts;
  legacyPrivacy.showSkills = true;
  legacyPrivacy.showInterests = true;
  legacyPrivacy.showPreferences = false;
  const unsigned = {
    schema_version: 1,
    person_id: PERSON_A,
    generation: 1,
    saved_at_utc: "2026-07-18T01:00:00.000Z",
    profile: legacyProfile,
  } as const;
  storage.setItem(
    profileStorageKeys(PERSON_A).slotB,
    JSON.stringify({ ...unsigned, checksum: profileChecksum(unsigned) }),
  );

  const loaded = new ProfileStore(PERSON_A, storage).load();
  assert.equal(loaded.recoveredFromCorruption, false);
  assert.equal(loaded.profile.displayName, "旧版资料");
  assert.deepEqual(loaded.profile.contactMethods, []);
  assert.equal(loaded.profile.interests.length, 72);
  assert.equal(new Set(loaded.profile.interests).size, 72);
  assert.equal(loaded.profile.interests[0], "旧兴趣-1");
  assert.equal(loaded.profile.interests[71], "旧偏好-24");
  assert.equal(loaded.profile.privacy.showContacts, false);
  assert.equal(loaded.profile.privacy.showInterests, false);
});

test("profile concurrent generation checks allow exactly one writer", async () => {
  const storage = new MemoryStorage();
  const store = new ProfileStore(PERSON_A, storage);
  const results = await Promise.allSettled([
    store.save(completeProfile("并发资料甲"), 0),
    store.save(completeProfile("并发资料乙"), 0),
  ]);
  assert.equal(
    results.filter((result) => result.status === "fulfilled").length,
    1,
  );
  const rejected = results.find((result) => result.status === "rejected");
  assert.ok(rejected?.status === "rejected");
  assert.ok(rejected.reason instanceof ProfileStoreConflictError);
  assert.equal(store.load().generation, 1);
});

test("profile corruption recovery survives read-only quarantine storage", async () => {
  const storage = new MemoryStorage();
  const writable = new ProfileStore(PERSON_A, storage);
  const first = await writable.save(completeProfile("有效资料"), 0);
  await writable.save(completeProfile("待破坏资料"), first.generation);
  const keys = profileStorageKeys(PERSON_A);
  const raw = storage.getItem(keys.slotA);
  assert.ok(raw);
  const tampered = JSON.parse(raw) as { generation: number };
  tampered.generation += 1;
  storage.setItem(keys.slotA, JSON.stringify(tampered));
  const readOnly: ProfileStorage = {
    getItem: (key) => storage.getItem(key),
    setItem: () => {
      throw new Error("read-only");
    },
    removeItem: () => {
      throw new Error("read-only");
    },
  };

  const recovered = new ProfileStore(PERSON_A, readOnly).load();
  assert.equal(recovered.recoveredFromCorruption, true);
  assert.equal(recovered.generation, 1);
  assert.equal(recovered.profile.displayName, "有效资料");
});

test("avatar selection uses a stable legal global owner and visual asset import", async () => {
  const owner = profileAvatarOwner(PERSON_A);
  assert.deepEqual(owner, {
    kind: "global",
    id: `profile.avatar:${PERSON_A}`,
  });
  assert.match(owner.id, /^[A-Za-z0-9._:-]{1,320}$/);

  const request = profileAvatarPickerRequest(1_721_264_400_000);
  assert.equal(request.multiple, false);
  assert.equal(request.purpose, "profile.avatar.select");
  assert.match(request.title ?? "", /第一帧静态图/);
  assert.deepEqual(request.filters[0]?.extensions, [
    "gif",
    "jpeg",
    "jpg",
    "png",
    "webp",
  ]);

  let importedOwner = "";
  let importedItem = "";
  const ports: ProfileAvatarAssetPorts = {
    select: async (pickerRequest) => ({
      request_id: pickerRequest.request_id,
      status: "selected",
      selection_id: "selection-1",
      items: [
        { item_ref: "item-ref-1", display_name: "avatar.png", kind: "file", size_bytes: 3 },
      ],
      expires_at_unix_ms: 1_721_264_460_000,
    }),
    source: (itemRef, sizeBytes, options) => {
      assert.equal(itemRef, "item-ref-1");
      assert.equal(sizeBytes, 3);
      assert.equal(options?.maxBytes, 64 * 1024 * 1024);
      return { sizeBytes, maxRangeBytes: 1_048_576, readRange: async () => new Uint8Array([1, 2, 3]) };
    },
    crop: async (blob) => {
      assert.deepEqual([...new Uint8Array(await blob.arrayBuffer())], [1, 2, 3]);
      return { crop: { source_width: 800, source_height: 400, x: 200, y: 0, size: 400 }, staticFrame: false };
    },
    release: async (itemRefs) => ({ released_item_refs: [...itemRefs] }),
    import: async (assetOwner, itemRef, avatarCrop) => {
      importedOwner = assetOwner.id;
      importedItem = itemRef;
      assert.deepEqual(avatarCrop, { source_width: 800, source_height: 400, x: 200, y: 0, size: 400 });
      return {
        asset_id: `visual-${"c".repeat(32)}`,
        mime_type: "image/png",
        size_bytes: 512,
        display_name: "avatar.png",
      };
    },
    remove: async () => {},
  };
  const selected = await selectProfileAvatar(PERSON_A, ports);
  assert.equal(selected?.descriptor.asset_id, `visual-${"c".repeat(32)}`);
  assert.equal(importedOwner, owner.id);
  assert.equal(importedItem, "item-ref-1");
});

test("avatar cleanup journal survives remounts and verifies its slots", async () => {
  const storage = new MemoryStorage();
  const first = {
    personId: PERSON_A,
    assetId: `visual-${"1".repeat(32)}`,
  } as const;
  const second = {
    personId: PERSON_B,
    assetId: `visual-${"2".repeat(32)}`,
  } as const;
  assert.equal(await enqueueProfileAvatarCleanup(first, storage), true);
  assert.equal(await enqueueProfileAvatarCleanup(second, storage), true);
  assert.deepEqual(loadProfileAvatarCleanupJournal(storage), [first, second]);
  assert.equal(await dequeueProfileAvatarCleanup(first, storage), true);
  assert.deepEqual(loadProfileAvatarCleanupJournal(storage), [second]);

  const keys = profileAvatarCleanupStorageKeys();
  const latestRaw = storage.getItem(keys.slotB);
  assert.ok(latestRaw);
  const tampered = JSON.parse(latestRaw) as { entries: unknown[] };
  tampered.entries = [];
  storage.setItem(keys.slotB, JSON.stringify(tampered));
  assert.deepEqual(loadProfileAvatarCleanupJournal(storage), [first, second]);

  const removed: string[] = [];
  await retryProfileAvatarCleanupJournal(storage, {
    currentAvatarAssetId: (personId) =>
      personId === PERSON_A ? first.assetId : null,
    remove: async (entry) => {
      removed.push(entry.assetId);
    },
  });
  assert.deepEqual(removed, [second.assetId]);
  assert.deepEqual(loadProfileAvatarCleanupJournal(storage), []);

  await enqueueProfileAvatarCleanup(second, storage);
  await retryProfileAvatarCleanupJournal(storage, {
    currentAvatarAssetId: () => null,
    remove: async () => {
      throw new Error("temporarily unavailable");
    },
  });
  assert.deepEqual(loadProfileAvatarCleanupJournal(storage), [second]);
});

test("summary and full page expose the saved profile without touching identity", async () => {
  const storage = new MemoryStorage();
  const store = new ProfileStore(PERSON_A, storage);
  await store.save(completeProfile(), 0, new Date("2026-07-18T01:00:00.000Z"));

  const summary = renderToStaticMarkup(
    <ProfileSummary
      personId={PERSON_A}
      store={store}
      onOpenProfile={() => {}}
    />,
  );
  assert.match(summary, /林一辰/);
  assert.match(summary, /中国香港/);
  assert.match(summary, /TypeScript/);
  assert.match(summary, /交互设计/);
  assert.match(summary, /lin@example\.com/);
  assert.match(summary, /编辑个人资料/);

  const page = renderToStaticMarkup(
    <ProfilePage personId={PERSON_A} store={store} />,
  );
  assert.match(page, /个人资料/);
  assert.match(page, /IANA 时区/);
  assert.match(page, /当前状态/);
  assert.match(page, /资料可见范围/);
  assert.match(page, /个人资料目前仅保存在本机/);
  assert.match(page, /未来共享预设，不会向服务器成员发布/);
  assert.match(page, /联系方式/);
  assert.match(page, /兴趣标签/);
  assert.doesNotMatch(page, /工作区角色|协作偏好/);
  assert.doesNotMatch(
    [...storage.values.keys()].join("\n"),
    /auth|profile\.json/,
  );
});

test("an unsaved profile starts from the authenticated display name", () => {
  const storage = new MemoryStorage();
  const store = new ProfileStore(PERSON_A, storage);

  const summary = renderToStaticMarkup(
    <ProfileSummary
      personId={PERSON_A}
      defaultDisplayName="Identity Name"
      store={store}
    />,
  );
  const page = renderToStaticMarkup(
    <ProfilePage
      personId={PERSON_A}
      defaultDisplayName="Identity Name"
      store={store}
    />,
  );

  assert.match(summary, /Identity Name/);
  assert.match(page, /value="Identity Name"/);
  assert.equal(store.load().generation, 0);
  assert.equal(store.load().profile.displayName, "");
});

test("summary does not leak a private profile to another audience", async () => {
  const storage = new MemoryStorage();
  const store = new ProfileStore(PERSON_A, storage);
  const source = completeProfile("不应泄露的姓名");
  const privateProfile = normalizeProfile({
    ...source,
    privacy: { ...source.privacy, visibility: "private" },
  });
  await store.save(privateProfile, 0, new Date("2026-07-18T01:00:00.000Z"));

  const summary = renderToStaticMarkup(
    <ProfileSummary personId={PERSON_A} store={store} audience="public" />,
  );
  assert.match(summary, /本机共享预览已隐藏/);
  assert.match(summary, /不代表服务器公开状态/);
  assert.doesNotMatch(
    summary,
    /不应泄露的姓名|中国香港|TypeScript|lin@example\.com|交互设计/,
  );
});

test("profile field visibility hides contacts and the unified interest tags", async () => {
  const storage = new MemoryStorage();
  const store = new ProfileStore(PERSON_A, storage);
  const source = completeProfile("公开姓名");
  await store.save(
    normalizeProfile({
      ...source,
      privacy: {
        ...source.privacy,
        showContacts: false,
        showInterests: false,
      },
    }),
    0,
  );

  const summary = renderToStaticMarkup(
    <ProfileSummary personId={PERSON_A} store={store} audience="public" />,
  );
  assert.match(summary, /本机共享预览，尚未向服务器成员发布/);
  assert.match(summary, /公开姓名/);
  assert.doesNotMatch(summary, /lin@example\.com|交互设计|异步优先/);
});

test("server member public card uses only authenticated server projection props", () => {
  const card = renderToStaticMarkup(
    <ServerMemberPublicCard
      displayName="服务器昵称"
      roleLabel="内容编辑"
      presence="focusing"
      statusText="正在整理资料"
    />,
  );
  assert.match(card, /服务器昵称/);
  assert.match(card, /内容编辑/);
  assert.match(card, /专注/);
  assert.match(card, /正在整理资料/);
  assert.doesNotMatch(card, /林一辰|Identity Name|personId/);
  assert.doesNotMatch(card, /身份 ID|复制身份 ID/);
});

test("server member card displays the supplied public account without deriving a local owner", () => {
  for (const businessAccountId of ["a".repeat(64), "b".repeat(32)]) {
    const card = renderToStaticMarkup(
      <ServerMemberPublicCard
        displayName="服务器昵称"
        roleLabel="服务器主人"
        presence={null}
        statusText=""
        businessAccountId={businessAccountId}
      />,
    );
    assert.match(card, new RegExp(`<code>${businessAccountId}</code>`));
    assert.match(card, /aria-label="复制身份 ID"/);
    assert.doesNotMatch(card, /personId|member_id|verified_native_owner/);
  }
});
