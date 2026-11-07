export const PROFILE_SCHEMA_VERSION = 2 as const;
export const LEGACY_PROFILE_SCHEMA_VERSION = 1 as const;

export const profileAvailabilities = [
  "available",
  "focused",
  "busy",
  "away",
  "offline",
] as const;

export const profileVisibilities = ["private", "trusted", "public"] as const;

export type ProfileAvailability = (typeof profileAvailabilities)[number];
export type ProfileVisibility = (typeof profileVisibilities)[number];
export type ProfileAudience = "owner" | "trusted" | "public";

export type ProfileStatus = Readonly<{
  availability: ProfileAvailability;
  message: string;
}>;

export type ProfileLink = Readonly<{
  id: string;
  label: string;
  url: string;
}>;

export type ProfileContactMethod = Readonly<{
  id: string;
  label: string;
  value: string;
}>;

export type ProfilePrivacy = Readonly<{
  visibility: ProfileVisibility;
  showRegion: boolean;
  showTimezone: boolean;
  showStatus: boolean;
  showLinks: boolean;
  showContacts: boolean;
  showInterests: boolean;
}>;

export type PersonProfile = Readonly<{
  displayName: string;
  bio: string;
  region: string;
  timezone: string;
  status: ProfileStatus;
  links: readonly ProfileLink[];
  contactMethods: readonly ProfileContactMethod[];
  interests: readonly string[];
  privacy: ProfilePrivacy;
  avatarAssetId: string | null;
}>;

export type LocalProfile = PersonProfile;

export const profileAvailabilityLabels: Readonly<
  Record<ProfileAvailability, string>
> = {
  available: "在线",
  focused: "专注",
  busy: "忙碌",
  away: "暂离",
  offline: "离线",
};

export const profileVisibilityLabels: Readonly<
  Record<ProfileVisibility, string>
> = {
  private: "未来共享：仅自己",
  trusted: "未来共享：受信任的人",
  public: "未来共享：所有人",
};

const MAX_DISPLAY_NAME_LENGTH = 80;
const MAX_BIO_LENGTH = 1_200;
const MAX_REGION_LENGTH = 120;
const MAX_TIMEZONE_LENGTH = 80;
const MAX_STATUS_LENGTH = 160;
const MAX_LINKS = 12;
const MAX_LINK_LABEL_LENGTH = 48;
const MAX_LINK_URL_LENGTH = 2_048;
const MAX_CONTACT_METHODS = 12;
const MAX_CONTACT_LABEL_LENGTH = 48;
const MAX_CONTACT_VALUE_LENGTH = 160;
// A v1 profile could contain 24 skills, 24 interests, and 24 preferences.
// The merged field keeps the complete legacy payload instead of truncating it.
export const MAX_PROFILE_INTERESTS = 72;
const MAX_INTEREST_LENGTH = 80;
const ASSET_ID_PATTERN = /^visual-[0-9a-f]{32}$/;
const LINK_ID_PATTERN = /^profile-link-[A-Za-z0-9_-]{8,80}$/;
const CONTACT_ID_PATTERN = /^profile-contact-[A-Za-z0-9_-]{8,80}$/;

export class ProfileValidationError extends Error {
  readonly code: string;

  constructor(code: string, message: string) {
    super(message);
    this.name = "ProfileValidationError";
    this.code = code;
  }
}

export function createDefaultProfile(displayName = ""): PersonProfile {
  return {
    displayName: boundedText(
      displayName,
      0,
      MAX_DISPLAY_NAME_LENGTH,
      "profile.display_name_invalid",
    ),
    bio: "",
    region: "",
    timezone: systemIanaTimezone(),
    status: { availability: "available", message: "" },
    links: [],
    contactMethods: [],
    interests: [],
    privacy: {
      visibility: "private",
      showRegion: false,
      showTimezone: false,
      showStatus: true,
      showLinks: false,
      showContacts: false,
      showInterests: false,
    },
    avatarAssetId: null,
  };
}

export function normalizeProfile(value: unknown): PersonProfile {
  if (typeof value !== "object" || value === null) {
    throw new ProfileValidationError(
      "profile.value_invalid",
      "个人资料内容无效。",
    );
  }
  const source = value as Record<string, unknown>;
  const status = normalizeStatus(source.status);
  const privacy = normalizePrivacy(source.privacy);
  return {
    displayName: boundedText(
      source.displayName,
      0,
      MAX_DISPLAY_NAME_LENGTH,
      "profile.display_name_invalid",
    ),
    bio: boundedText(source.bio, 0, MAX_BIO_LENGTH, "profile.bio_invalid"),
    region: boundedText(
      source.region,
      0,
      MAX_REGION_LENGTH,
      "profile.region_invalid",
    ),
    timezone: normalizeIanaTimezone(source.timezone),
    status,
    links: normalizeLinks(source.links),
    contactMethods: normalizeContactMethods(source.contactMethods ?? []),
    interests: normalizeMergedInterests(source),
    privacy,
    avatarAssetId: normalizeAvatarAssetId(source.avatarAssetId),
  };
}

export function createProfileLink(
  label = "",
  url = "",
  id = profileOpaqueId("profile-link"),
): ProfileLink {
  return { id, label, url };
}

export function createProfileContactMethod(
  label = "",
  value = "",
  id = profileOpaqueId("profile-contact"),
): ProfileContactMethod {
  return { id, label, value };
}

export function isIanaTimezone(value: string): boolean {
  if (
    value.length === 0 ||
    value.length > MAX_TIMEZONE_LENGTH ||
    hasDisallowedControlCharacter(value, false)
  ) {
    return false;
  }
  try {
    new Intl.DateTimeFormat("en-US", { timeZone: value }).format(0);
    return true;
  } catch {
    return false;
  }
}

export function systemIanaTimezone(): string {
  try {
    const timezone = Intl.DateTimeFormat().resolvedOptions().timeZone;
    return typeof timezone === "string" && isIanaTimezone(timezone)
      ? timezone
      : "UTC";
  } catch {
    return "UTC";
  }
}

export function profileInitials(displayName: string): string {
  const parts = displayName.trim().split(/\s+/u).filter(Boolean);
  if (parts.length === 0) return "易";
  const first = parts[0] ?? "易";
  const last = parts.length > 1 ? (parts.at(-1) ?? "") : "";
  return `${Array.from(first)[0] ?? "易"}${Array.from(last)[0] ?? ""}`.toUpperCase();
}

export function canShareProfileField(
  profile: PersonProfile,
  audience: ProfileAudience,
  field: "region" | "timezone" | "status" | "links" | "contacts" | "interests",
): boolean {
  if (!canViewProfile(profile, audience)) return false;
  if (audience === "owner") return true;
  const setting: Record<typeof field, boolean> = {
    region: profile.privacy.showRegion,
    timezone: profile.privacy.showTimezone,
    status: profile.privacy.showStatus,
    links: profile.privacy.showLinks,
    contacts: profile.privacy.showContacts,
    interests: profile.privacy.showInterests,
  };
  return setting[field];
}

export function canViewProfile(
  profile: PersonProfile,
  audience: ProfileAudience,
): boolean {
  if (audience === "owner") return true;
  if (profile.privacy.visibility === "public") return true;
  return profile.privacy.visibility === "trusted" && audience === "trusted";
}

function normalizeStatus(value: unknown): ProfileStatus {
  if (typeof value !== "object" || value === null) {
    throw new ProfileValidationError(
      "profile.status_invalid",
      "状态内容无效。",
    );
  }
  const source = value as Record<string, unknown>;
  if (
    !profileAvailabilities.includes(source.availability as ProfileAvailability)
  ) {
    throw new ProfileValidationError(
      "profile.availability_invalid",
      "在线状态无效。",
    );
  }
  return {
    availability: source.availability as ProfileAvailability,
    message: boundedText(
      source.message,
      0,
      MAX_STATUS_LENGTH,
      "profile.status_message_invalid",
    ),
  };
}

function normalizePrivacy(value: unknown): ProfilePrivacy {
  if (typeof value !== "object" || value === null) {
    throw new ProfileValidationError(
      "profile.privacy_invalid",
      "隐私设置无效。",
    );
  }
  const source = value as Record<string, unknown>;
  if (!profileVisibilities.includes(source.visibility as ProfileVisibility)) {
    throw new ProfileValidationError(
      "profile.visibility_invalid",
      "资料可见范围无效。",
    );
  }
  return {
    visibility: source.visibility as ProfileVisibility,
    showRegion: requiredBoolean(
      source.showRegion,
      "profile.privacy_region_invalid",
    ),
    showTimezone: requiredBoolean(
      source.showTimezone,
      "profile.privacy_timezone_invalid",
    ),
    showStatus: requiredBoolean(
      source.showStatus,
      "profile.privacy_status_invalid",
    ),
    showLinks: requiredBoolean(
      source.showLinks,
      "profile.privacy_links_invalid",
    ),
    showContacts: optionalBoolean(
      source.showContacts,
      false,
      "profile.privacy_contacts_invalid",
    ),
    showInterests: normalizeMergedInterestVisibility(source),
  };
}

function normalizeMergedInterests(source: Record<string, unknown>): string[] {
  const groups = [
    normalizeStringList(
      source.interests ?? [],
      MAX_PROFILE_INTERESTS,
      MAX_INTEREST_LENGTH,
      "profile.interests_invalid",
      "profile.interest_invalid",
      "profile.interest_duplicate",
      "兴趣标签",
    ),
    normalizeStringList(
      source.tags ?? [],
      MAX_PROFILE_INTERESTS,
      MAX_INTEREST_LENGTH,
      "profile.tags_invalid",
      "profile.tag_invalid",
      "profile.tag_duplicate",
      "兴趣标签",
    ),
    normalizeStringList(
      source.skills ?? [],
      24,
      48,
      "profile.skills_invalid",
      "profile.skill_invalid",
      "profile.skill_duplicate",
      "技能",
    ),
    normalizeStringList(
      source.preferences ?? [],
      24,
      80,
      "profile.preferences_invalid",
      "profile.preference_invalid",
      "profile.preference_duplicate",
      "偏好",
    ),
  ];
  const merged: string[] = [];
  const seen = new Set<string>();
  for (const item of groups.flat()) {
    const folded = item.toLocaleLowerCase();
    if (seen.has(folded)) continue;
    seen.add(folded);
    merged.push(item);
  }
  if (merged.length > MAX_PROFILE_INTERESTS) {
    throw new ProfileValidationError(
      "profile.interests_invalid",
      `兴趣标签最多可添加 ${MAX_PROFILE_INTERESTS} 项。`,
    );
  }
  return merged;
}

function normalizeMergedInterestVisibility(
  source: Record<string, unknown>,
): boolean {
  const canonical = optionalBoolean(
    source.showInterests,
    false,
    "profile.privacy_interests_invalid",
  );
  const legacyValues = [source.showSkills, source.showPreferences].filter(
    (value) => value !== undefined,
  );
  if (legacyValues.length === 0) return canonical;
  // Combining previously separate fields must never make a hidden field public.
  return (
    canonical &&
    legacyValues.every((value) =>
      requiredBoolean(value, "profile.privacy_interests_invalid"),
    )
  );
}

function normalizeLinks(value: unknown): ProfileLink[] {
  if (!Array.isArray(value) || value.length > MAX_LINKS) {
    throw new ProfileValidationError(
      "profile.links_invalid",
      `链接最多可添加 ${MAX_LINKS} 项。`,
    );
  }
  const links = value.map((entry) => {
    if (typeof entry !== "object" || entry === null) {
      throw new ProfileValidationError(
        "profile.link_invalid",
        "链接内容无效。",
      );
    }
    const source = entry as Record<string, unknown>;
    const id = boundedText(source.id, 1, 96, "profile.link_id_invalid");
    if (!LINK_ID_PATTERN.test(id)) {
      throw new ProfileValidationError(
        "profile.link_id_invalid",
        "链接标识无效。",
      );
    }
    return {
      id,
      label: boundedText(
        source.label,
        1,
        MAX_LINK_LABEL_LENGTH,
        "profile.link_label_invalid",
      ),
      url: normalizeWebUrl(source.url),
    };
  });
  if (new Set(links.map((link) => link.id)).size !== links.length) {
    throw new ProfileValidationError(
      "profile.link_id_duplicate",
      "链接标识不能重复。",
    );
  }
  return links;
}

function normalizeContactMethods(value: unknown): ProfileContactMethod[] {
  if (!Array.isArray(value) || value.length > MAX_CONTACT_METHODS) {
    throw new ProfileValidationError(
      "profile.contacts_invalid",
      `联系方式最多可添加 ${MAX_CONTACT_METHODS} 项。`,
    );
  }
  const methods = value.map((entry) => {
    if (typeof entry !== "object" || entry === null) {
      throw new ProfileValidationError(
        "profile.contact_invalid",
        "联系方式内容无效。",
      );
    }
    const source = entry as Record<string, unknown>;
    const id = boundedText(source.id, 1, 104, "profile.contact_id_invalid");
    if (!CONTACT_ID_PATTERN.test(id)) {
      throw new ProfileValidationError(
        "profile.contact_id_invalid",
        "联系方式标识无效。",
      );
    }
    return {
      id,
      label: boundedText(
        source.label,
        1,
        MAX_CONTACT_LABEL_LENGTH,
        "profile.contact_label_invalid",
      ),
      value: boundedText(
        source.value,
        1,
        MAX_CONTACT_VALUE_LENGTH,
        "profile.contact_value_invalid",
      ),
    };
  });
  if (new Set(methods.map((method) => method.id)).size !== methods.length) {
    throw new ProfileValidationError(
      "profile.contact_id_duplicate",
      "联系方式标识不能重复。",
    );
  }
  return methods;
}

function normalizeStringList(
  value: unknown,
  maximumItems: number,
  maximumLength: number,
  listCode: string,
  itemCode: string,
  duplicateCode: string,
  fieldLabel: string,
): string[] {
  if (!Array.isArray(value) || value.length > maximumItems) {
    throw new ProfileValidationError(
      listCode,
      `${fieldLabel}最多可添加 ${maximumItems} 项。`,
    );
  }
  const items = value.map((item) =>
    boundedText(item, 1, maximumLength, itemCode),
  );
  const folded = items.map((item) => item.toLocaleLowerCase());
  if (new Set(folded).size !== folded.length) {
    throw new ProfileValidationError(duplicateCode, `${fieldLabel}不能重复。`);
  }
  return items;
}

function normalizeWebUrl(value: unknown): string {
  const text = boundedText(
    value,
    1,
    MAX_LINK_URL_LENGTH,
    "profile.link_url_invalid",
  );
  try {
    const url = new URL(text);
    if (url.protocol !== "https:" && url.protocol !== "http:") {
      throw new Error("unsupported protocol");
    }
    return url.toString();
  } catch {
    throw new ProfileValidationError(
      "profile.link_url_invalid",
      "链接必须是有效的 HTTP 或 HTTPS 地址。",
    );
  }
}

function normalizeIanaTimezone(value: unknown): string {
  const timezone = boundedText(
    value,
    1,
    MAX_TIMEZONE_LENGTH,
    "profile.timezone_invalid",
  );
  if (!isIanaTimezone(timezone)) {
    throw new ProfileValidationError(
      "profile.timezone_invalid",
      "请输入有效的 IANA 时区，例如 Asia/Shanghai。",
    );
  }
  return timezone;
}

function normalizeAvatarAssetId(value: unknown): string | null {
  if (value === null) return null;
  if (typeof value !== "string" || !ASSET_ID_PATTERN.test(value)) {
    throw new ProfileValidationError(
      "profile.avatar_asset_invalid",
      "头像资源标识无效。",
    );
  }
  return value;
}

function requiredBoolean(value: unknown, code: string): boolean {
  if (typeof value !== "boolean") {
    throw new ProfileValidationError(code, "隐私设置无效。");
  }
  return value;
}

function optionalBoolean(
  value: unknown,
  fallback: boolean,
  code: string,
): boolean {
  return value === undefined ? fallback : requiredBoolean(value, code);
}

function boundedText(
  value: unknown,
  minimum: number,
  maximum: number,
  code: string,
): string {
  if (typeof value !== "string") {
    throw new ProfileValidationError(code, "资料字段格式无效。");
  }
  const text = value.trim();
  if (
    text.length < minimum ||
    text.length > maximum ||
    hasDisallowedControlCharacter(text, true)
  ) {
    throw new ProfileValidationError(code, "资料字段长度或内容无效。");
  }
  return text;
}

function hasDisallowedControlCharacter(
  value: string,
  allowTextWhitespace: boolean,
): boolean {
  for (const character of value) {
    const codePoint = character.codePointAt(0) ?? 0;
    if (codePoint === 127) return true;
    if (
      codePoint < 32 &&
      (!allowTextWhitespace || ![9, 10, 13].includes(codePoint))
    ) {
      return true;
    }
  }
  return false;
}

function profileOpaqueId(prefix: "profile-link" | "profile-contact"): string {
  const randomUuid = globalThis.crypto?.randomUUID?.();
  if (randomUuid !== undefined) {
    return `${prefix}-${randomUuid.replaceAll("-", "")}`;
  }
  const random = Math.random().toString(36).slice(2, 14);
  return `${prefix}-${Date.now().toString(36)}${random}`;
}
