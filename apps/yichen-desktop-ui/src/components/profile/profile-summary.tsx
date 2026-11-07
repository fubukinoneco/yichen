import {
  Clock3,
  Contact,
  ExternalLink,
  Heart,
  Link2,
  LockKeyhole,
  MapPin,
  Pencil,
} from "lucide-react";
import { useEffect, useMemo, useState } from "react";
import { effectAttributes } from "../../design/effects.js";
import { profileAvatarUrl } from "./profile-avatar-assets.js";
import { retryProfileAvatarCleanupJournal } from "./profile-avatar-cleanup.js";
import {
  canShareProfileField,
  canViewProfile,
  createDefaultProfile,
  type PersonProfile,
  type ProfileAudience,
  profileAvailabilityLabels,
  profileInitials,
  profileVisibilityLabels,
} from "./profile-model.js";
import {
  type ProfileSnapshot,
  ProfileStore,
  subscribeProfileChanges,
} from "./profile-store.js";
import { useProfileStyleSheet } from "./profile-style.js";

export type ProfileSummaryProps = Readonly<{
  personId: string;
  defaultDisplayName?: string;
  audience?: ProfileAudience;
  onOpenProfile?: () => void;
  className?: string;
  store?: ProfileStore;
}>;

type SummaryState = Readonly<{
  personId: string;
  store: ProfileStore;
  snapshot: ProfileSnapshot;
  failed: boolean;
}>;

export function ProfileSummary({
  personId,
  defaultDisplayName = "",
  audience = "owner",
  onOpenProfile,
  className = "",
  store,
}: ProfileSummaryProps) {
  useProfileStyleSheet();
  const resolvedStore = useMemo(
    () => resolveStore(personId, store),
    [personId, store],
  );
  const [state, setState] = useState<SummaryState>(() =>
    loadSummaryState(personId, resolvedStore, defaultDisplayName),
  );
  const current =
    state.personId === personId && state.store === resolvedStore
      ? state
      : loadSummaryState(personId, resolvedStore, defaultDisplayName);

  useEffect(() => {
    void retryProfileAvatarCleanupJournal();
    const refresh = () =>
      setState(loadSummaryState(personId, resolvedStore, defaultDisplayName));
    refresh();
    return subscribeProfileChanges(personId, refresh);
  }, [defaultDisplayName, personId, resolvedStore]);

  const profile = current.snapshot.profile;
  if (!canViewProfile(profile, audience)) {
    return (
      <article
        className={`profile-summary profile-summary--private ${className}`.trim()}
        aria-label="个人资料摘要"
        data-profile-audience={audience}
      >
        <LockKeyhole size={20} aria-hidden="true" />
        <div>
          <h2>本机共享预览已隐藏</h2>
          <p>此预览不代表服务器公开状态；资料尚未向服务器成员发布。</p>
        </div>
      </article>
    );
  }
  const canShowStatus = canShareProfileField(profile, audience, "status");
  const canShowRegion =
    profile.region.length > 0 &&
    canShareProfileField(profile, audience, "region");
  const canShowTimezone = canShareProfileField(profile, audience, "timezone");
  const canShowLinks =
    profile.links.length > 0 &&
    canShareProfileField(profile, audience, "links");
  const canShowContacts =
    profile.contactMethods.length > 0 &&
    canShareProfileField(profile, audience, "contacts");
  const canShowInterests =
    profile.interests.length > 0 &&
    canShareProfileField(profile, audience, "interests");

  return (
    <article
      className={`profile-summary ${className}`.trim()}
      aria-label="个人资料摘要"
      data-profile-audience={audience}
    >
      {audience === "owner" ? null : (
        <p className="profile-summary__preview-notice" role="note">
          本机共享预览，尚未向服务器成员发布。
        </p>
      )}
      <div className="profile-summary__identity">
        <ProfileAvatar profile={profile} size="compact" />
        <div className="profile-summary__heading">
          <div className="profile-summary__name-row">
            <h2>{profile.displayName || "未设置显示名称"}</h2>
            {canShowStatus ? (
              <span
                className={`profile-presence profile-presence--${profile.status.availability}`}
                title={profileAvailabilityLabels[profile.status.availability]}
                aria-hidden="true"
              />
            ) : null}
          </div>
          {canShowStatus ? (
            <p className="profile-summary__status">
              {profile.status.message ||
                profileAvailabilityLabels[profile.status.availability]}
            </p>
          ) : (
            <p className="profile-summary__status">状态未公开</p>
          )}
        </div>
        {onOpenProfile !== undefined ? (
          <button
            {...effectAttributes("press_feedback")}
            className="profile-icon-button"
            type="button"
            title="编辑个人资料"
            aria-label="编辑个人资料"
            onClick={onOpenProfile}
          >
            <Pencil size={16} aria-hidden="true" />
          </button>
        ) : null}
      </div>

      {profile.bio.length > 0 ? (
        <p className="profile-summary__bio">{profile.bio}</p>
      ) : (
        <p className="profile-summary__bio profile-summary__bio--empty">
          添加一段简介，让个人资料更完整。
        </p>
      )}

      {canShowRegion || canShowTimezone ? (
        <div className="profile-summary__meta">
          {canShowRegion ? (
            <span>
              <MapPin size={14} aria-hidden="true" />
              {profile.region}
            </span>
          ) : null}
          {canShowTimezone ? (
            <span>
              <Clock3 size={14} aria-hidden="true" />
              {profile.timezone}
            </span>
          ) : null}
        </div>
      ) : null}

      {canShowInterests ? (
        <div className="profile-summary__personal">
          <section aria-label="兴趣标签">
            <span>
              <Heart size={13} aria-hidden="true" />
              兴趣标签
            </span>
            <ul className="profile-summary__skills">
              {profile.interests.slice(0, 6).map((interest) => (
                <li key={interest}>{interest}</li>
              ))}
              {profile.interests.length > 6 ? (
                <li aria-label={`另有 ${profile.interests.length - 6} 个标签`}>
                  +{profile.interests.length - 6}
                </li>
              ) : null}
            </ul>
          </section>
        </div>
      ) : null}

      {canShowContacts ? (
        <ul className="profile-summary__contacts" aria-label="联系方式">
          {profile.contactMethods.slice(0, 2).map((method) => (
            <li key={method.id}>
              <span>
                <Contact size={13} aria-hidden="true" />
                {method.label}
              </span>
              <strong>{method.value}</strong>
            </li>
          ))}
        </ul>
      ) : null}

      <footer className="profile-summary__footer">
        {audience === "owner" ? (
          <span title="本机资料的未来共享预设">
            <LockKeyhole size={13} aria-hidden="true" />
            {profileVisibilityLabels[profile.privacy.visibility]}
          </span>
        ) : null}
        {canShowLinks ? (
          <span>
            <Link2 size={13} aria-hidden="true" />
            {profile.links.length} 个链接
          </span>
        ) : null}
        {current.failed ? <span role="status">本地资料暂不可用</span> : null}
      </footer>

      {canShowLinks ? (
        <div className="profile-summary__links">
          {profile.links.slice(0, 2).map((link) => (
            <a key={link.id} href={link.url} target="_blank" rel="noreferrer">
              <span>{link.label}</span>
              <ExternalLink size={13} aria-hidden="true" />
            </a>
          ))}
        </div>
      ) : null}
    </article>
  );
}

export function ProfileAvatar({
  profile,
  size = "large",
}: Readonly<{
  profile: PersonProfile;
  size?: "compact" | "large";
}>) {
  useProfileStyleSheet();
  const label = profile.displayName
    ? `${profile.displayName}的头像`
    : "个人头像";
  if (profile.avatarAssetId !== null) {
    return (
      <div className={`profile-avatar profile-avatar--${size}`}>
        <img src={profileAvatarUrl(profile.avatarAssetId)} alt={label} />
      </div>
    );
  }
  return (
    <div
      className={`profile-avatar profile-avatar--${size}`}
      role="img"
      aria-label={label}
    >
      <span aria-hidden="true">{profileInitials(profile.displayName)}</span>
    </div>
  );
}

function resolveStore(personId: string, store: ProfileStore | undefined) {
  if (store !== undefined) {
    if (store.personId !== personId)
      throw new Error("profile.store_scope_mismatch");
    return store;
  }
  return new ProfileStore(personId);
}

function loadSummaryState(
  personId: string,
  store: ProfileStore,
  defaultDisplayName: string,
): SummaryState {
  try {
    const snapshot = store.load();
    return {
      personId,
      store,
      snapshot:
        snapshot.generation === 0 && snapshot.profile.displayName.length === 0
          ? {
              ...snapshot,
              profile: createDefaultProfile(defaultDisplayName),
            }
          : snapshot,
      failed: false,
    };
  } catch {
    return {
      personId,
      store,
      failed: true,
      snapshot: {
        personId,
        generation: 0,
        savedAtUtc: null,
        profile: createDefaultProfile(defaultDisplayName),
        recoveredFromCorruption: false,
      },
    };
  }
}
