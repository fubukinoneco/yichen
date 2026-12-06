import {
  Camera,
  Check,
  ChevronLeft,
  Contact,
  Heart,
  Link2,
  LoaderCircle,
  MapPin,
  Plus,
  RotateCcw,
  Save,
  ShieldCheck,
  Trash2,
  UserRound,
} from "lucide-react";
import {
  type FormEvent,
  type KeyboardEvent,
  useCallback,
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
} from "react";

import { effectAttributes } from "../../design/effects.js";
import {
  deleteProfileAvatarAsset,
  selectProfileAvatar,
} from "./profile-avatar-assets.js";
import {
  dequeueProfileAvatarCleanup,
  enqueueProfileAvatarCleanup,
  loadProfileAvatarCleanupJournal,
  type ProfileAvatarCleanupEntry,
} from "./profile-avatar-cleanup.js";
import {
  createDefaultProfile,
  createProfileContactMethod,
  createProfileLink,
  MAX_PROFILE_INTERESTS,
  normalizeProfile,
  type PersonProfile,
  type ProfileContactMethod,
  type ProfileLink,
  type ProfilePrivacy,
  ProfileValidationError,
  type ProfileVisibility,
  profileAvailabilities,
  profileAvailabilityLabels,
  profileVisibilities,
  profileVisibilityLabels,
} from "./profile-model.js";
import {
  type ProfileSnapshot,
  ProfileStore,
  ProfileStoreConflictError,
} from "./profile-store.js";
import { useProfileStyleSheet } from "./profile-style.js";
import { ProfileAvatar } from "./profile-summary.js";

export type ProfilePageProps = Readonly<{
  personId: string;
  defaultDisplayName?: string;
  onClose?: () => void;
  onSaved?: (profile: PersonProfile) => void;
  className?: string;
  store?: ProfileStore;
}>;

type PageState = Readonly<{
  personId: string;
  store: ProfileStore;
  snapshot: ProfileSnapshot;
  draft: PersonProfile;
  loadFailed: boolean;
}>;

type PendingAvatar = ProfileAvatarCleanupEntry;

const commonTimezones = [
  "Asia/Shanghai",
  "Asia/Hong_Kong",
  "Asia/Taipei",
  "Asia/Tokyo",
  "Asia/Singapore",
  "Europe/London",
  "Europe/Paris",
  "America/New_York",
  "America/Los_Angeles",
  "Australia/Sydney",
  "UTC",
] as const;

const profilePageStoreIds = new WeakMap<ProfileStore, number>();
const deferredAvatarCleanup = new Map<string, PendingAvatar>();
const avatarCleanupInFlight = new Map<string, Promise<boolean>>();
let profilePageStoreSequence = 0;

export function ProfilePage(props: ProfilePageProps) {
  return <ProfilePageSession key={profilePageSessionKey(props)} {...props} />;
}

function ProfilePageSession({
  personId,
  defaultDisplayName = "",
  onClose,
  onSaved,
  className = "",
  store,
}: ProfilePageProps) {
  useProfileStyleSheet();
  const resolvedStore = useMemo(
    () => resolveStore(personId, store),
    [personId, store],
  );
  const [state, setState] = useState<PageState>(() =>
    loadPageState(personId, resolvedStore, defaultDisplayName),
  );
  const [interestInput, setInterestInput] = useState("");
  const [saving, setSaving] = useState(false);
  const [importingAvatar, setImportingAvatar] = useState(false);
  const [operationBusy, setOperationBusy] = useState(false);
  const [error, setError] = useState<string | null>(
    state.loadFailed ? "本地个人资料暂时无法读取。" : null,
  );
  const [notice, setNotice] = useState<string | null>(
    state.snapshot.recoveredFromCorruption
      ? "已从可靠副本恢复个人资料。"
      : null,
  );
  const pendingAvatarRef = useRef<PendingAvatar | null>(null);
  const avatarOperationRef = useRef(false);
  const avatarSelectionAbortRef = useRef<AbortController | null>(null);
  const mountedRef = useRef(true);
  const idPrefix = useId();
  const activePersonIdRef = useRef(personId);
  activePersonIdRef.current = personId;

  const deleteAvatarOrQueue = useCallback(
    (pending: PendingAvatar): Promise<boolean> => {
      const cleanupKey = `${pending.personId}:${pending.assetId}`;
      const active = avatarCleanupInFlight.get(cleanupKey);
      if (active !== undefined) return active;
      const operation = (async () => {
        deferredAvatarCleanup.set(cleanupKey, pending);
        await enqueueProfileAvatarCleanup(pending);
        try {
          const ownerStore =
            pending.personId === personId
              ? resolvedStore
              : new ProfileStore(pending.personId);
          if (ownerStore.load().profile.avatarAssetId === pending.assetId) {
            deferredAvatarCleanup.delete(cleanupKey);
            await dequeueProfileAvatarCleanup(pending);
            return true;
          }
          await deleteProfileAvatarAsset(pending.personId, pending.assetId);
          deferredAvatarCleanup.delete(cleanupKey);
          await dequeueProfileAvatarCleanup(pending);
          return true;
        } catch {
          return false;
        }
      })();
      avatarCleanupInFlight.set(cleanupKey, operation);
      const release = () => {
        if (avatarCleanupInFlight.get(cleanupKey) === operation) {
          avatarCleanupInFlight.delete(cleanupKey);
        }
      };
      void operation.then(release, release);
      return operation;
    },
    [personId, resolvedStore],
  );

  const flushAvatarCleanup = useCallback(async () => {
    for (const item of loadProfileAvatarCleanupJournal()) {
      deferredAvatarCleanup.set(`${item.personId}:${item.assetId}`, item);
    }
    const pending = [...deferredAvatarCleanup.values()];
    deferredAvatarCleanup.clear();
    for (const item of pending) await deleteAvatarOrQueue(item);
  }, [deleteAvatarOrQueue]);

  const cleanupPendingAvatar = useCallback(async () => {
    const pending = pendingAvatarRef.current;
    pendingAvatarRef.current = null;
    if (pending !== null) {
      deferredAvatarCleanup.set(
        `${pending.personId}:${pending.assetId}`,
        pending,
      );
      await enqueueProfileAvatarCleanup(pending);
    }
    await flushAvatarCleanup();
  }, [flushAvatarCleanup]);

  useEffect(() => {
    mountedRef.current = true;
    void flushAvatarCleanup();
    return () => {
      mountedRef.current = false;
      avatarSelectionAbortRef.current?.abort();
      void cleanupPendingAvatar();
    };
  }, [cleanupPendingAvatar, flushAvatarCleanup]);

  useEffect(() => {
    if (state.personId === personId && state.store === resolvedStore) return;
    void cleanupPendingAvatar();
    const next = loadPageState(personId, resolvedStore, defaultDisplayName);
    setState(next);
    setInterestInput("");
    setError(next.loadFailed ? "本地个人资料暂时无法读取。" : null);
    setNotice(
      next.snapshot.recoveredFromCorruption
        ? "已从可靠副本恢复个人资料。"
        : null,
    );
  }, [
    cleanupPendingAvatar,
    defaultDisplayName,
    personId,
    resolvedStore,
    state.personId,
    state.store,
  ]);

  if (state.personId !== personId) {
    return (
      <section className="profile-page profile-page--loading" aria-busy="true">
        <LoaderCircle size={20} aria-hidden="true" />
        <span>正在载入个人资料</span>
      </section>
    );
  }

  const { draft, snapshot } = state;
  const dirty = !profilesEqual(draft, snapshot.profile);
  const busy = saving || importingAvatar || operationBusy;
  const timezoneListId = `${idPrefix}-timezones`;
  const pageTitleId = `${idPrefix}-title`;
  const formId = `${idPrefix}-form`;
  const basicTitleId = `${idPrefix}-basic`;
  const statusTitleId = `${idPrefix}-status`;
  const interestsTitleId = `${idPrefix}-interests`;
  const contactsTitleId = `${idPrefix}-contacts`;
  const linksTitleId = `${idPrefix}-links`;
  const privacyTitleId = `${idPrefix}-privacy`;

  function updateDraft(patch: Partial<PersonProfile>) {
    setState((current) => ({
      ...current,
      draft: { ...current.draft, ...patch },
    }));
    setError(null);
    setNotice(null);
  }

  function updatePrivacy(patch: Partial<ProfilePrivacy>) {
    updateDraft({ privacy: { ...draft.privacy, ...patch } });
  }

  function addInterest() {
    const interest = interestInput.trim();
    if (interest.length === 0) return;
    if (
      draft.interests.some(
        (existing) =>
          existing.toLocaleLowerCase() === interest.toLocaleLowerCase(),
      )
    ) {
      setError("这项兴趣已经存在。");
      return;
    }
    updateDraft({ interests: [...draft.interests, interest] });
    setInterestInput("");
  }

  function handleTagKeyDown(
    event: KeyboardEvent<HTMLInputElement>,
    add: () => void,
  ) {
    if (event.key !== "Enter") return;
    event.preventDefault();
    add();
  }

  function addContactMethod() {
    updateDraft({
      contactMethods: [...draft.contactMethods, createProfileContactMethod()],
    });
  }

  function updateContactMethod(
    contactId: string,
    patch: Partial<ProfileContactMethod>,
  ) {
    updateDraft({
      contactMethods: draft.contactMethods.map((method) =>
        method.id === contactId
          ? { ...method, ...patch, id: method.id }
          : method,
      ),
    });
  }

  function removeContactMethod(contactId: string) {
    updateDraft({
      contactMethods: draft.contactMethods.filter(
        (method) => method.id !== contactId,
      ),
    });
  }

  function addLink() {
    updateDraft({ links: [...draft.links, createProfileLink()] });
  }

  function updateLink(linkId: string, patch: Partial<ProfileLink>) {
    updateDraft({
      links: draft.links.map((link) =>
        link.id === linkId ? { ...link, ...patch, id: link.id } : link,
      ),
    });
  }

  function removeLink(linkId: string) {
    updateDraft({ links: draft.links.filter((link) => link.id !== linkId) });
  }

  async function chooseAvatar() {
    if (avatarOperationRef.current) return;
    avatarOperationRef.current = true;
    setImportingAvatar(true);
    setError(null);
    setNotice(null);
    const controller = new AbortController();
    avatarSelectionAbortRef.current = controller;
    try {
      await flushAvatarCleanup();
      const selected = await selectProfileAvatar(personId, undefined, {
        signal: controller.signal,
        isCurrent: () => mountedRef.current && activePersonIdRef.current === personId,
      });
      if (selected === null) return;
      if (!mountedRef.current || activePersonIdRef.current !== personId) {
        await deleteAvatarOrQueue({
          personId,
          assetId: selected.descriptor.asset_id,
        });
        return;
      }
      const previousPending = pendingAvatarRef.current;
      pendingAvatarRef.current = {
        personId,
        assetId: selected.descriptor.asset_id,
      };
      updateDraft({ avatarAssetId: selected.descriptor.asset_id });
      if (previousPending !== null) {
        if (!(await deleteAvatarOrQueue(previousPending))) {
          setNotice("新头像已就绪，旧的临时资源稍后清理。");
        }
      }
    } catch {
      if (mountedRef.current && activePersonIdRef.current === personId) {
        setError(
          "头像未导入，原头像已保留。请选择有效图片：原图最多 64 MB、边长 8192、3200 万像素。",
        );
      }
    } finally {
      if (avatarSelectionAbortRef.current === controller) avatarSelectionAbortRef.current = null;
      avatarOperationRef.current = false;
      if (mountedRef.current) setImportingAvatar(false);
    }
  }

  async function removeAvatar() {
    if (avatarOperationRef.current || draft.avatarAssetId === null) return;
    avatarOperationRef.current = true;
    setOperationBusy(true);
    const pending = pendingAvatarRef.current;
    updateDraft({ avatarAssetId: null });
    try {
      if (pending?.assetId === draft.avatarAssetId) {
        pendingAvatarRef.current = null;
        if (!(await deleteAvatarOrQueue(pending)) && mountedRef.current) {
          setNotice("临时头像稍后清理。");
        }
      }
    } finally {
      avatarOperationRef.current = false;
      if (mountedRef.current) setOperationBusy(false);
    }
  }

  async function resetDraft() {
    if (avatarOperationRef.current) return;
    avatarOperationRef.current = true;
    setOperationBusy(true);
    try {
      await cleanupPendingAvatar();
      if (!mountedRef.current || activePersonIdRef.current !== personId) return;
      const latest = loadPageState(personId, resolvedStore, defaultDisplayName);
      setState(latest);
      setInterestInput("");
      setError(latest.loadFailed ? "本地个人资料暂时无法读取。" : null);
      setNotice(latest.loadFailed ? null : "未保存的更改已还原。");
    } catch {
      if (mountedRef.current) setError("本地个人资料暂时无法读取。");
    } finally {
      avatarOperationRef.current = false;
      if (mountedRef.current) setOperationBusy(false);
    }
  }

  async function closePage() {
    if (avatarOperationRef.current || onClose === undefined) return;
    avatarOperationRef.current = true;
    setOperationBusy(true);
    try {
      await cleanupPendingAvatar();
      if (mountedRef.current && activePersonIdRef.current === personId)
        onClose();
    } finally {
      avatarOperationRef.current = false;
      if (mountedRef.current) setOperationBusy(false);
    }
  }

  async function saveProfile(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (avatarOperationRef.current || !dirty) return;
    avatarOperationRef.current = true;
    const committingPending =
      pendingAvatarRef.current?.assetId === draft.avatarAssetId
        ? pendingAvatarRef.current
        : null;
    if (committingPending !== null) pendingAvatarRef.current = null;
    const previousAvatarId = snapshot.profile.avatarAssetId;
    let saveSucceeded = false;
    setSaving(true);
    setError(null);
    setNotice(null);
    try {
      const normalized = normalizeProfile(draft);
      const saved = await resolvedStore.saveExclusive(
        normalized,
        snapshot.generation,
      );
      saveSucceeded = true;
      if (!mountedRef.current || activePersonIdRef.current !== personId) {
        if (
          previousAvatarId !== null &&
          previousAvatarId !== saved.profile.avatarAssetId
        ) {
          await deleteAvatarOrQueue({ personId, assetId: previousAvatarId });
        }
        return;
      }
      setState({
        personId,
        store: resolvedStore,
        snapshot: saved,
        draft: saved.profile,
        loadFailed: false,
      });
      try {
        onSaved?.(saved.profile);
      } catch {
        // A consumer callback cannot roll back an already verified local save.
      }
      if (
        previousAvatarId !== null &&
        previousAvatarId !== saved.profile.avatarAssetId
      ) {
        if (
          !(await deleteAvatarOrQueue({
            personId,
            assetId: previousAvatarId,
          }))
        ) {
          if (mountedRef.current) {
            setNotice("资料已保存，旧头像资源将在稍后清理。");
          }
          return;
        }
      }
      if (mountedRef.current) setNotice("个人资料已保存到此设备。");
    } catch (caught) {
      if (!saveSucceeded && committingPending !== null) {
        if (mountedRef.current && activePersonIdRef.current === personId) {
          pendingAvatarRef.current = committingPending;
        } else {
          await deleteAvatarOrQueue(committingPending);
        }
      }
      if (mountedRef.current) {
        if (caught instanceof ProfileValidationError) {
          setError(caught.message);
        } else if (caught instanceof ProfileStoreConflictError) {
          setError("资料已在其他窗口更新，请还原后重新编辑。");
        } else {
          setError("个人资料未保存，请稍后重试。");
        }
      }
    } finally {
      avatarOperationRef.current = false;
      if (mountedRef.current) setSaving(false);
    }
  }

  return (
    <section
      className={`profile-page ${className}`.trim()}
      aria-labelledby={pageTitleId}
      data-dirty={dirty ? "true" : "false"}
    >
      <header className="profile-page__header">
        <div className="profile-page__title">
          {onClose !== undefined ? (
            <button
              {...effectAttributes("press_feedback")}
              className="profile-icon-button"
              type="button"
              title="返回"
              aria-label="返回"
              disabled={busy}
              onClick={() => void closePage()}
            >
              <ChevronLeft size={18} aria-hidden="true" />
            </button>
          ) : null}
          <div>
            <h1 id={pageTitleId}>个人资料</h1>
            <span>
              {snapshot.savedAtUtc === null ? "尚未保存" : "本地资料"}
            </span>
          </div>
        </div>
        <div className="profile-page__header-actions">
          <button
            {...effectAttributes("press_feedback")}
            type="button"
            disabled={!dirty || busy}
            onClick={() => void resetDraft()}
          >
            <RotateCcw size={15} aria-hidden="true" />
            还原
          </button>
          <button
            {...effectAttributes("press_feedback")}
            className="profile-primary-action"
            type="submit"
            form={formId}
            disabled={!dirty || busy}
          >
            {saving ? (
              <LoaderCircle
                className="profile-spin"
                size={15}
                aria-hidden="true"
              />
            ) : (
              <Save size={15} aria-hidden="true" />
            )}
            保存
          </button>
        </div>
      </header>

      <p className="profile-page__local-notice" role="note">
        <ShieldCheck size={16} aria-hidden="true" />
        个人资料目前仅保存在本机。可见范围与字段开关是未来共享预设，不会向服务器成员发布。
      </p>

      <form id={formId} onSubmit={(event) => void saveProfile(event)}>
        <fieldset className="profile-page__form-fields" disabled={busy}>
          <aside className="profile-page__portrait">
            <ProfileAvatar profile={draft} />
            <div className="profile-page__portrait-copy">
              <strong>{draft.displayName || "未设置显示名称"}</strong>
              <span>
                <i
                  className={`profile-presence profile-presence--${draft.status.availability}`}
                />
                {profileAvailabilityLabels[draft.status.availability]}
              </span>
            </div>
            <div className="profile-page__avatar-actions">
              <button
                {...effectAttributes("press_feedback")}
                type="button"
                disabled={busy}
                onClick={() => void chooseAvatar()}
              >
                {importingAvatar ? (
                  <LoaderCircle
                    className="profile-spin"
                    size={15}
                    aria-hidden="true"
                  />
                ) : (
                  <Camera size={15} aria-hidden="true" />
                )}
                更换头像
              </button>
              <button
                {...effectAttributes("press_feedback")}
                className="profile-icon-button profile-icon-button--danger"
                type="button"
                title="移除头像"
                aria-label="移除头像"
                disabled={busy || draft.avatarAssetId === null}
                onClick={() => void removeAvatar()}
              >
                <Trash2 size={15} aria-hidden="true" />
              </button>
            </div>
            <div className="profile-page__scope">
              <ShieldCheck size={15} aria-hidden="true" />
              <span>{profileVisibilityLabels[draft.privacy.visibility]}</span>
            </div>
          </aside>

          <main className="profile-page__editor">
            <section className="profile-section" aria-labelledby={basicTitleId}>
              <header>
                <UserRound size={17} aria-hidden="true" />
                <h2 id={basicTitleId}>基本信息</h2>
              </header>
              <div className="profile-form-grid">
                <label className="profile-field profile-field--wide">
                  <span>显示名称</span>
                  <input
                    type="text"
                    value={draft.displayName}
                    maxLength={80}
                    autoComplete="name"
                    onChange={(event) =>
                      updateDraft({ displayName: event.currentTarget.value })
                    }
                  />
                </label>
                <label className="profile-field profile-field--wide">
                  <span>个人简介</span>
                  <textarea
                    value={draft.bio}
                    maxLength={1200}
                    rows={5}
                    onChange={(event) =>
                      updateDraft({ bio: event.currentTarget.value })
                    }
                  />
                  <output>{draft.bio.length}/1200</output>
                </label>
                <label className="profile-field">
                  <span>地区</span>
                  <div className="profile-input-with-icon">
                    <MapPin size={15} aria-hidden="true" />
                    <input
                      type="text"
                      value={draft.region}
                      maxLength={120}
                      autoComplete="country-name"
                      onChange={(event) =>
                        updateDraft({ region: event.currentTarget.value })
                      }
                    />
                  </div>
                </label>
                <label className="profile-field">
                  <span>IANA 时区</span>
                  <input
                    type="text"
                    list={timezoneListId}
                    value={draft.timezone}
                    maxLength={80}
                    spellCheck={false}
                    onChange={(event) =>
                      updateDraft({ timezone: event.currentTarget.value })
                    }
                  />
                  <datalist id={timezoneListId}>
                    {commonTimezones.map((timezone) => (
                      <option key={timezone} value={timezone} />
                    ))}
                  </datalist>
                </label>
              </div>
            </section>

            <section
              className="profile-section"
              aria-labelledby={statusTitleId}
            >
              <header>
                <Check size={17} aria-hidden="true" />
                <h2 id={statusTitleId}>当前状态</h2>
              </header>
              <div className="profile-form-grid">
                <label className="profile-field">
                  <span>在线状态</span>
                  <select
                    value={draft.status.availability}
                    onChange={(event) =>
                      updateDraft({
                        status: {
                          ...draft.status,
                          availability: event.currentTarget
                            .value as PersonProfile["status"]["availability"],
                        },
                      })
                    }
                  >
                    {profileAvailabilities.map((availability) => (
                      <option key={availability} value={availability}>
                        {profileAvailabilityLabels[availability]}
                      </option>
                    ))}
                  </select>
                </label>
                <label className="profile-field">
                  <span>状态文字</span>
                  <input
                    type="text"
                    value={draft.status.message}
                    maxLength={160}
                    onChange={(event) =>
                      updateDraft({
                        status: {
                          ...draft.status,
                          message: event.currentTarget.value,
                        },
                      })
                    }
                  />
                </label>
              </div>
            </section>

            <section
              className="profile-section"
              aria-labelledby={interestsTitleId}
            >
              <header>
                <Heart size={17} aria-hidden="true" />
                <h2 id={interestsTitleId}>兴趣标签</h2>
                <span>
                  {draft.interests.length}/{MAX_PROFILE_INTERESTS}
                </span>
              </header>
              <p className="profile-section__hint">
                用简短标签概括兴趣、擅长方向或希望展示的协作特点。
              </p>
              <div className="profile-inline-entry">
                <input
                  type="text"
                  value={interestInput}
                  maxLength={80}
                  aria-label="添加兴趣标签"
                  onKeyDown={(event) => handleTagKeyDown(event, addInterest)}
                  onChange={(event) =>
                    setInterestInput(event.currentTarget.value)
                  }
                />
                <button
                  {...effectAttributes("press_feedback")}
                  type="button"
                  disabled={
                    interestInput.trim().length === 0 ||
                    draft.interests.length >= MAX_PROFILE_INTERESTS
                  }
                  onClick={addInterest}
                >
                  <Plus size={15} aria-hidden="true" />
                  添加
                </button>
              </div>
              {draft.interests.length > 0 ? (
                <ul
                  className="profile-skill-editor"
                  aria-label="已添加的兴趣标签"
                >
                  {draft.interests.map((interest) => (
                    <li key={interest}>
                      <span>{interest}</span>
                      <button
                        {...effectAttributes("press_feedback")}
                        type="button"
                        title={`移除兴趣标签 ${interest}`}
                        aria-label={`移除兴趣标签 ${interest}`}
                        onClick={() =>
                          updateDraft({
                            interests: draft.interests.filter(
                              (existing) => existing !== interest,
                            ),
                          })
                        }
                      >
                        <Trash2 size={13} aria-hidden="true" />
                      </button>
                    </li>
                  ))}
                </ul>
              ) : (
                <div className="profile-empty-row">尚未添加兴趣标签</div>
              )}
            </section>

            <section className="profile-section" aria-labelledby={linksTitleId}>
              <header>
                <Link2 size={17} aria-hidden="true" />
                <h2 id={linksTitleId}>链接</h2>
                <button
                  {...effectAttributes("press_feedback")}
                  className="profile-section__add"
                  type="button"
                  title="添加链接"
                  aria-label="添加链接"
                  disabled={draft.links.length >= 12}
                  onClick={addLink}
                >
                  <Plus size={15} aria-hidden="true" />
                </button>
              </header>
              {draft.links.length > 0 ? (
                <div className="profile-link-editor">
                  {draft.links.map((link, index) => (
                    <div className="profile-link-row" key={link.id}>
                      <label>
                        <span>名称 {index + 1}</span>
                        <input
                          type="text"
                          value={link.label}
                          maxLength={48}
                          onChange={(event) =>
                            updateLink(link.id, {
                              label: event.currentTarget.value,
                            })
                          }
                        />
                      </label>
                      <label>
                        <span>网址</span>
                        <input
                          type="url"
                          value={link.url}
                          maxLength={2048}
                          spellCheck={false}
                          onChange={(event) =>
                            updateLink(link.id, {
                              url: event.currentTarget.value,
                            })
                          }
                        />
                      </label>
                      <button
                        {...effectAttributes("press_feedback")}
                        className="profile-icon-button profile-icon-button--danger"
                        type="button"
                        title={`移除链接 ${index + 1}`}
                        aria-label={`移除链接 ${index + 1}`}
                        onClick={() => removeLink(link.id)}
                      >
                        <Trash2 size={15} aria-hidden="true" />
                      </button>
                    </div>
                  ))}
                </div>
              ) : (
                <div className="profile-empty-row">尚未添加链接</div>
              )}
            </section>

            <section
              className="profile-section"
              aria-labelledby={contactsTitleId}
            >
              <header>
                <Contact size={17} aria-hidden="true" />
                <h2 id={contactsTitleId}>联系方式</h2>
                <button
                  {...effectAttributes("press_feedback")}
                  className="profile-section__add"
                  type="button"
                  title="添加联系方式"
                  aria-label="添加联系方式"
                  disabled={draft.contactMethods.length >= 12}
                  onClick={addContactMethod}
                >
                  <Plus size={15} aria-hidden="true" />
                </button>
              </header>
              {draft.contactMethods.length > 0 ? (
                <div className="profile-contact-editor">
                  {draft.contactMethods.map((method, index) => (
                    <div className="profile-contact-row" key={method.id}>
                      <label>
                        <span>类型 {index + 1}</span>
                        <input
                          type="text"
                          value={method.label}
                          maxLength={48}
                          placeholder="邮箱、电话或社交账号"
                          onChange={(event) =>
                            updateContactMethod(method.id, {
                              label: event.currentTarget.value,
                            })
                          }
                        />
                      </label>
                      <label>
                        <span>联系方式</span>
                        <input
                          type="text"
                          value={method.value}
                          maxLength={160}
                          autoComplete="off"
                          onChange={(event) =>
                            updateContactMethod(method.id, {
                              value: event.currentTarget.value,
                            })
                          }
                        />
                      </label>
                      <button
                        {...effectAttributes("press_feedback")}
                        className="profile-icon-button profile-icon-button--danger"
                        type="button"
                        title={`移除联系方式 ${index + 1}`}
                        aria-label={`移除联系方式 ${index + 1}`}
                        onClick={() => removeContactMethod(method.id)}
                      >
                        <Trash2 size={15} aria-hidden="true" />
                      </button>
                    </div>
                  ))}
                </div>
              ) : (
                <div className="profile-empty-row">尚未添加联系方式</div>
              )}
            </section>

            <section
              className="profile-section"
              aria-labelledby={privacyTitleId}
            >
              <header>
                <ShieldCheck size={17} aria-hidden="true" />
                <h2 id={privacyTitleId}>隐私</h2>
              </header>
              <fieldset className="profile-visibility-segments">
                <legend>资料可见范围</legend>
                <div>
                  {profileVisibilities.map((visibility) => (
                    <button
                      {...effectAttributes("press_feedback")}
                      key={visibility}
                      type="button"
                      aria-pressed={draft.privacy.visibility === visibility}
                      onClick={() =>
                        updatePrivacy({
                          visibility: visibility as ProfileVisibility,
                        })
                      }
                    >
                      {profileVisibilityLabels[visibility]}
                    </button>
                  ))}
                </div>
              </fieldset>
              <div className="profile-privacy-grid">
                <PrivacyToggle
                  label="公开地区"
                  checked={draft.privacy.showRegion}
                  onChange={(showRegion) => updatePrivacy({ showRegion })}
                />
                <PrivacyToggle
                  label="公开时区"
                  checked={draft.privacy.showTimezone}
                  onChange={(showTimezone) => updatePrivacy({ showTimezone })}
                />
                <PrivacyToggle
                  label="公开状态"
                  checked={draft.privacy.showStatus}
                  onChange={(showStatus) => updatePrivacy({ showStatus })}
                />
                <PrivacyToggle
                  label="公开链接"
                  checked={draft.privacy.showLinks}
                  onChange={(showLinks) => updatePrivacy({ showLinks })}
                />
                <PrivacyToggle
                  label="公开联系方式"
                  checked={draft.privacy.showContacts}
                  onChange={(showContacts) => updatePrivacy({ showContacts })}
                />
                <PrivacyToggle
                  label="公开兴趣标签"
                  checked={draft.privacy.showInterests}
                  onChange={(showInterests) => updatePrivacy({ showInterests })}
                />
              </div>
            </section>
          </main>
        </fieldset>
      </form>

      <div className="profile-page__feedback" aria-live="polite">
        {error !== null ? (
          <p className="profile-feedback--error">{error}</p>
        ) : null}
        {error === null && notice !== null ? <p>{notice}</p> : null}
      </div>
    </section>
  );
}

function PrivacyToggle({
  label,
  checked,
  onChange,
}: Readonly<{
  label: string;
  checked: boolean;
  onChange: (checked: boolean) => void;
}>) {
  return (
    <label className="profile-toggle">
      <input
        type="checkbox"
        checked={checked}
        onChange={(event) => onChange(event.currentTarget.checked)}
      />
      <span aria-hidden="true" />
      <strong>{label}</strong>
    </label>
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

function loadPageState(
  personId: string,
  store: ProfileStore,
  defaultDisplayName: string,
): PageState {
  try {
    const loaded = store.load();
    const snapshot =
      loaded.generation === 0 && loaded.profile.displayName.length === 0
        ? {
            ...loaded,
            profile: createDefaultProfile(defaultDisplayName),
          }
        : loaded;
    return {
      personId,
      store,
      snapshot,
      draft: snapshot.profile,
      loadFailed: false,
    };
  } catch {
    const profile = createDefaultProfile(defaultDisplayName);
    return {
      personId,
      store,
      loadFailed: true,
      snapshot: {
        personId,
        generation: 0,
        savedAtUtc: null,
        profile,
        recoveredFromCorruption: false,
      },
      draft: profile,
    };
  }
}

function profilesEqual(left: PersonProfile, right: PersonProfile): boolean {
  return JSON.stringify(left) === JSON.stringify(right);
}

function profilePageSessionKey(props: ProfilePageProps): string {
  const identityKey = `${props.personId}:${props.defaultDisplayName ?? ""}`;
  if (props.store === undefined) return `${identityKey}:default`;
  let id = profilePageStoreIds.get(props.store);
  if (id === undefined) {
    profilePageStoreSequence += 1;
    id = profilePageStoreSequence;
    profilePageStoreIds.set(props.store, id);
  }
  return `${identityKey}:store-${id}`;
}
