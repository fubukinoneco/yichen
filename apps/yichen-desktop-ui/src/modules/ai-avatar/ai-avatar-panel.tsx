import {
  Activity,
  MessageCircle,
  Move,
  Power,
  RotateCcw,
  Save,
} from "lucide-react";
import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import "../live2d/live2d.css";
import { SettingsGroup, SettingsSaveStatus } from "../../components/settings/shared/settings-primitives.js";
import { effectAttributes } from "../../design/effects.js";
import {
  publishLive2dControl,
  resetLive2dWindowPosition,
  setLive2dBubblesEditing,
} from "../../platform/live2d-runtime.js";
import type {
  Live2dActivityBinding,
  Live2dActivityCue,
  Live2dMotionGroup,
  Live2dSettings,
} from "../live2d/contracts.js";
import { LIVE2D_STATUS_EVENT } from "../live2d/live2d-host.js";
import {
  DEFAULT_LIVE2D_MODEL_ID,
  HIYORI_MOTION_GROUP_COUNTS,
  HIYORI_MOTION_GROUPS,
  INSTALLED_HIYORI_MODEL_ID,
  isInstalledHiyoriEntry,
} from "../live2d/model-catalog.js";
import {
  defaultLive2dActivityBindings,
  LIVE2D_ACTIVITY_CUES,
  loadLive2dSettings,
  normalizeLive2dSettings,
} from "../live2d/settings.js";
import {
  AI_AVATAR_SETTINGS_EVENT,
  type AiAvatarDesktopPetSettings,
  type AiAvatarMode,
  type AiAvatarSettingsEventDetail,
  type AiAvatarVrm3dSettings,
  hasAiAvatarSettingsChanges,
  loadAiAvatarSettings,
  normalizeAiAvatarSettings,
  resolveAiAvatarRuntimeAvailability,
} from "./index.js";
import {
  commitAiAvatarAndLive2dSettings,
  deriveLive2dSettingsFromAiAvatar,
  LIVE2D_SETTINGS_DRAFT_EVENT,
  type Live2dSettingsDraftChange,
  mergeLive2dSettingsIntoAiAvatar,
} from "./live2d-compatibility.js";
import {
  type AiAvatarManagedModel,
  isManagedAvatarModelSelectable,
  managedAvatarModelId,
  managedAvatarPackageId,
} from "./model-library.js";
import { AiAvatarModelLibraryControls } from "./model-library-controls.js";
import { PixelAiAvatarControls } from "./pixel-ai-avatar-controls.js";

type RuntimeStatus = Readonly<{
  status: "ready" | "failed";
  message?: string;
}>;

const cueLabels: Readonly<Record<Live2dActivityCue, string>> = {
  processing: "处理中",
  thinking: "思考中",
  tool: "调用工具",
  reply: "输出回复",
};

const motionGroupLabels: Readonly<Record<Live2dMotionGroup, string>> = {
  Idle: "待机",
  TapBody: "身体动作",
};

const avatarModeLabels: Readonly<Record<AiAvatarMode, string>> = {
  live2d: "Live2D",
  vrm3d: "3D 模型",
  desktopPet: "桌宠",
};

function live2dModelLabel(model: AiAvatarManagedModel): string {
  return managedAvatarModelId(model.id) === INSTALLED_HIYORI_MODEL_ID &&
    isInstalledHiyoriEntry(model.entryFile)
    ? "桃濑日和"
    : model.displayName;
}

const motionOptions: ReadonlyArray<Readonly<{ value: string; label: string }>> =
  [
    { value: "none", label: "不播放动作" },
    ...HIYORI_MOTION_GROUPS.flatMap((group) =>
      Array.from({ length: HIYORI_MOTION_GROUP_COUNTS[group] }, (_, index) => ({
        value: `${group}:${index}`,
        label: `${motionGroupLabels[group]}${
          HIYORI_MOTION_GROUP_COUNTS[group] > 1 ? ` ${index + 1}` : ""
        }（${group}${
          HIYORI_MOTION_GROUP_COUNTS[group] > 1 ? ` ${index + 1}` : ""
        }）`,
      })),
    ),
  ];

function motionValue(binding: Live2dActivityBinding): string {
  return binding.motionGroup === "none"
    ? "none"
    : `${binding.motionGroup}:${binding.motionIndex}`;
}

function parseMotion(
  value: string,
): Pick<Live2dActivityBinding, "motionGroup" | "motionIndex"> {
  const matched = motionOptions.find((option) => option.value === value);
  if (matched === undefined || matched.value === "none") {
    return { motionGroup: "none", motionIndex: 0 };
  }
  const [motionGroup, index] = matched.value.split(":");
  return {
    motionGroup: motionGroup as Live2dMotionGroup,
    motionIndex: Number(index),
  };
}

export function Live2dPanel({
  personId,
  full = false,
}: Readonly<{ personId: string; full?: boolean }>) {
  const [avatarCommitted, setAvatarCommitted] = useState(() =>
    loadAiAvatarSettings(personId),
  );
  const [avatarValue, setAvatarValue] = useState(avatarCommitted);
  const [committed, setCommitted] = useState(() =>
    deriveLive2dSettingsFromAiAvatar(
      avatarCommitted,
      loadLive2dSettings(personId),
    ),
  );
  const [value, setValue] = useState(committed);
  const [sourceChanged, setSourceChanged] = useState(false);
  const mouthPreviewTimer = useRef<number | null>(null);
  const [runtimeStatus, setRuntimeStatus] = useState<RuntimeStatus>({
    status: "ready",
  });
  const [managedModels, setManagedModels] = useState<
    Readonly<Record<AiAvatarMode, ReadonlyArray<AiAvatarManagedModel>>>
  >({
    live2d: [],
    vrm3d: [],
    desktopPet: [],
  });
  const selectedManagedPackageId = managedAvatarPackageId(value.modelId);
  const selectedManagedModel = managedModels.live2d.find(
    (model) => model.id === selectedManagedPackageId,
  );
  const selectedModelIsHiyori = value.modelId === INSTALLED_HIYORI_MODEL_ID &&
    selectedManagedModel !== undefined && isInstalledHiyoriEntry(selectedManagedModel.entryFile);
  const selectedModelName = selectedManagedModel === undefined
    ? "未选择模型"
    : live2dModelLabel(selectedManagedModel);
  const normalizedAvatarValue = mergeLive2dSettingsIntoAiAvatar(
    normalizeAiAvatarSettings(avatarValue),
    value,
  );
  const normalizedValue = deriveLive2dSettingsFromAiAvatar(
    normalizedAvatarValue,
    value,
  );
  const settingsDirty =
    JSON.stringify(normalizedValue) !== JSON.stringify(committed) ||
    hasAiAvatarSettingsChanges(normalizedAvatarValue, avatarCommitted);
  const draftSnapshot = useRef({ dirty: settingsDirty, avatar: normalizedAvatarValue, live2d: normalizedValue });
  draftSnapshot.current = { dirty: settingsDirty, avatar: normalizedAvatarValue, live2d: normalizedValue };
  const selectedMode = avatarValue.selectedMode;
  const vrm3dValue = avatarValue.modeSettings.vrm3d;
  const desktopPetValue = avatarValue.modeSettings.desktopPet;
  const vrm3dCpuAvailability = resolveAiAvatarRuntimeAvailability(
    "vrm3d",
    false,
  );
  const vrm3dGpuAvailability = resolveAiAvatarRuntimeAvailability(
    "vrm3d",
    true,
  );
  const selectedRuntimeAvailability =
    resolveAiAvatarRuntimeAvailability(avatarValue);
  const selectedRuntimeReady = selectedRuntimeAvailability.ready;
  const live2dPreviewEnabled =
    committed.enabled && avatarCommitted.selectedMode === "live2d";
  const bubblePreviewEnabled = avatarCommitted.selectedMode === "live2d"
    ? live2dPreviewEnabled
    : avatarCommitted.enabled;
  const update = (next: Live2dSettings) => setValue(next);
  const updateVrm3d = (patch: Partial<AiAvatarVrm3dSettings>) =>
    setAvatarValue({
      ...avatarValue,
      modeSettings: {
        ...avatarValue.modeSettings,
        vrm3d: { ...vrm3dValue, ...patch },
      },
    });
  const updateDesktopPet = (patch: Partial<AiAvatarDesktopPetSettings>) =>
    setAvatarValue({
      ...avatarValue,
      modeSettings: {
        ...avatarValue.modeSettings,
        desktopPet: { ...desktopPetValue, ...patch },
      },
    });
  const onManagedModelsChanged = useCallback(
    (mode: AiAvatarMode, models: ReadonlyArray<AiAvatarManagedModel>) => {
      setManagedModels((current) => ({ ...current, [mode]: models }));
    },
    [],
  );

  const updateBinding = (
    cue: Live2dActivityCue,
    binding: Live2dActivityBinding,
  ) =>
    update({
      ...value,
      activityBindings: { ...value.activityBindings, [cue]: binding },
    });

  useEffect(() => {
    const loadedAvatar = loadAiAvatarSettings(personId);
    const loaded = deriveLive2dSettingsFromAiAvatar(
      loadedAvatar,
      loadLive2dSettings(personId),
    );
    setCommitted(loaded);
    setValue(loaded);
    setAvatarCommitted(loadedAvatar);
    setAvatarValue(loadedAvatar);
    setSourceChanged(false);
    const draftListener = (event: Event) => {
      const change = (event as CustomEvent<Live2dSettingsDraftChange>).detail;
      if (change.personId === personId) {
        setValue((current) =>
          normalizeLive2dSettings({
            ...current,
            ...Object.fromEntries(
              change.changedKeys.map((key) => [key, change.settings[key]]),
            ),
          }),
        );
      }
    };
    const avatarSettingsListener = (event: Event) => {
      const change = (event as CustomEvent<AiAvatarSettingsEventDetail>).detail;
      if (change.personId === personId) {
        setAvatarCommitted(change.settings);
        const live2d = deriveLive2dSettingsFromAiAvatar(
          change.settings,
          loadLive2dSettings(personId),
        );
        setCommitted(live2d);
        const draft = draftSnapshot.current;
        if (full && draft.dirty && (
          hasAiAvatarSettingsChanges(draft.avatar, change.settings) ||
          JSON.stringify(draft.live2d) !== JSON.stringify(live2d)
        )) {
          setSourceChanged(true);
          return;
        }
        setSourceChanged(false);
        setAvatarValue(change.settings);
        setValue(live2d);
      }
    };
    const statusListener = (event: Event) =>
      setRuntimeStatus((event as CustomEvent<RuntimeStatus>).detail);
    window.addEventListener(
      LIVE2D_SETTINGS_DRAFT_EVENT,
      draftListener as EventListener,
    );
    window.addEventListener(
      AI_AVATAR_SETTINGS_EVENT,
      avatarSettingsListener as EventListener,
    );
    window.addEventListener(LIVE2D_STATUS_EVENT, statusListener);
    return () => {
      window.removeEventListener(
        LIVE2D_SETTINGS_DRAFT_EVENT,
        draftListener as EventListener,
      );
      window.removeEventListener(
        AI_AVATAR_SETTINGS_EVENT,
        avatarSettingsListener as EventListener,
      );
      window.removeEventListener(LIVE2D_STATUS_EVENT, statusListener);
    };
  }, [full, personId]);

  useEffect(
    () => () => {
      if (mouthPreviewTimer.current !== null) {
        clearTimeout(mouthPreviewTimer.current);
      }
    },
    [],
  );

  const runCommand = (command: Promise<void>) => {
    void command.catch((error: unknown) => {
      setRuntimeStatus({
        status: "failed",
        message:
          error instanceof Error
            ? error.message
            : "live2d.window_operation_failed",
      });
    });
  };

  const commitDraft = (
    avatarDraft = normalizedAvatarValue,
    live2dDraft = normalizedValue,
  ) => {
    if (full && sourceChanged) return;
    try {
      if (!resolveAiAvatarRuntimeAvailability(avatarDraft).ready) {
        throw new Error("ai_avatar.runtime_not_ready");
      }
      const result = commitAiAvatarAndLive2dSettings(
        personId,
        avatarDraft.selectedMode === "live2d" &&
          managedAvatarPackageId(avatarDraft.modeSettings.live2d.modelId) === null
          ? { ...avatarDraft, enabled: false }
          : avatarDraft,
        live2dDraft,
      );
      setAvatarCommitted(result.payload.settings);
      setAvatarValue(result.payload.settings);
      setCommitted(result.live2dSettings);
      setValue(result.live2dSettings);
      setSourceChanged(false);
      setRuntimeStatus({ status: "ready" });
    } catch (error) {
      setRuntimeStatus({
        status: "failed",
        message:
          error instanceof Error
            ? error.message
            : "live2d.settings_save_failed",
      });
    }
  };

  const discardDraft = () => {
    setValue(committed);
    setAvatarValue(avatarCommitted);
    setSourceChanged(false);
  };

  const chooseMode = (mode: AiAvatarMode) => setAvatarValue({ ...avatarValue, selectedMode: mode });

  const previewMouth = () => {
    runCommand(
      publishLive2dControl({
        kind: "fixedMouth",
        open: true,
      }),
    );
    if (mouthPreviewTimer.current !== null) {
      clearTimeout(mouthPreviewTimer.current);
    }
    mouthPreviewTimer.current = window.setTimeout(() => {
      mouthPreviewTimer.current = null;
      runCommand(
        publishLive2dControl({
          kind: "fixedMouth",
          open: false,
        }),
      );
    }, 500);
  };

  return (
    <section
      data-settings-dirty={settingsDirty}
      className={
        full ? "live2d-settings live2d-settings-full" : "live2d-settings"
      }
    >
      {full ? null : <header>
        <div>
          <h2>AI 形象设置</h2>
          <p>
            {avatarModeLabels[selectedMode]}
            {selectedMode === "live2d" ? ` · ${selectedModelName}` : ""}
          </p>
        </div>
        <Power size={18} />
      </header>}
      <AvatarSettingsBand full={full} title="形象与呈现">
      <label className="live2d-setting-row">
        <span>启用 AI 形象</span>
        <input
          type="checkbox"
          checked={avatarValue.enabled &&
            (selectedMode !== "live2d" || selectedManagedPackageId !== null)}
          disabled={(full && sourceChanged) ||
            (selectedMode === "live2d" && selectedManagedModel === undefined)}
          onChange={(event) => {
            const nextAvatar = mergeLive2dSettingsIntoAiAvatar(
              normalizeAiAvatarSettings({
                ...avatarValue,
                enabled: event.target.checked,
              }),
              value,
            );
            commitDraft(
              nextAvatar,
              deriveLive2dSettingsFromAiAvatar(nextAvatar, value),
            );
          }}
        />
      </label>
      {full ? <div className="live2d-setting-row">
        <span>形象模式</span>
        <div className="settings-actions live2d-avatar-modes" role="group" aria-label="形象模式">
          {(Object.keys(avatarModeLabels) as AiAvatarMode[]).map((mode) => <button key={mode} type="button"
            className="settings-button" aria-pressed={selectedMode === mode} onClick={() => chooseMode(mode)}
            {...effectAttributes("press_feedback")}>{avatarModeLabels[mode]}</button>)}
        </div>
      </div> : <label className="live2d-setting-row">
        <span>形象模式</span>
        <select
          value={selectedMode}
          onChange={(event) => chooseMode(event.target.value as AiAvatarMode)}
        >
          <option value="live2d">Live2D</option>
          <option value="vrm3d">3D 模型</option>
          <option value="desktopPet">桌宠</option>
        </select>
      </label>}
      <label className="live2d-setting-row">
        <span>始终置顶</span>
        <input
          type="checkbox"
          checked={avatarValue.alwaysOnTop}
          onChange={(event) =>
            setAvatarValue({
              ...avatarValue,
              alwaysOnTop: event.target.checked,
            })
          }
        />
      </label>
      {!selectedRuntimeReady ? (
        <p className="live2d-model-compatibility" role="status">
          {selectedRuntimeAvailability.reason === "mode_cpu_unsupported"
            ? `${avatarModeLabels[selectedMode]} 没有可选择的 CPU 渲染方案。`
            : selectedRuntimeAvailability.reason === "mode_gpu_unsupported"
              ? `${avatarModeLabels[selectedMode]} 不支持 GPU 渲染；请关闭 GPU 后再启用。`
              : `${avatarModeLabels[selectedMode]} 的设置和素材已经建立，桌面渲染宿主仍在独立验证中。`}
          当前配置不会启动渲染器，也不能保存；请在当前模式设置中选择可用方案。
        </p>
      ) : null}
      {runtimeStatus.status === "failed" ? (
        <p className="live2d-setting-error" role="alert">
          AI 形象操作失败：{runtimeStatus.message}
        </p>
      ) : null}
      </AvatarSettingsBand>
      {selectedMode === "live2d" ? (
        <AvatarSettingsBand full={full} title="Live2D 模型">
          <div className="live2d-setting-row">
            <span>渲染方案</span>
            <output aria-label="Live2D 渲染方案">WebGL 2 / GPU（固定）</output>
          </div>
          <label className="live2d-setting-row">
            <span>桌面形象</span>
            <select
              value={selectedManagedModel === undefined ? "" : value.modelId}
              onChange={(event) => {
                const modelId = event.target.value;
                if (modelId === "") {
                  update({ ...value, modelId: DEFAULT_LIVE2D_MODEL_ID });
                  return;
                }
                const packageId = managedAvatarPackageId(modelId);
                if (
                  packageId !== null &&
                  managedModels.live2d.some(
                    (managed) => managed.id === packageId,
                  )
                ) {
                  update({ ...value, modelId });
                }
              }}
            >
              <option value="">未选择 Live2D 模型</option>
              {managedModels.live2d.map((model) => {
                const selectable = isManagedAvatarModelSelectable(
                  "live2d",
                  model.format,
                  selectedRuntimeReady,
                );
                return (
                  <option
                    key={managedAvatarModelId(model.id)}
                    value={managedAvatarModelId(model.id)}
                    disabled={!selectable}
                  >
                    {live2dModelLabel(model)}
                    {selectable ? "" : "（结构校验通过，等待运行时支持）"}
                  </option>
                );
              })}
            </select>
          </label>
          {selectedModelIsHiyori ? (
            <p className="live2d-note">
              This content uses sample data owned and copyrighted by Live2D Inc.
            </p>
          ) : null}
          <label className="live2d-setting-row">
            <span>渲染质量</span>
            <select
              value={value.quality}
              onChange={(event) =>
                update({
                  ...value,
                  quality: event.target.value as Live2dSettings["quality"],
                })
              }
            >
              <option value="low">节能 · 20 FPS</option>
              <option value="balanced">均衡 · 30 FPS</option>
              <option value="high">精细 · 45 FPS</option>
            </select>
          </label>
          <label className="live2d-setting-row">
            <span>模型缩放</span>
            <span className="live2d-scale-control">
              <input
                type="range"
                min="0.5"
                max="4"
                step="0.5"
                value={value.scale}
                onChange={(event) =>
                  update({ ...value, scale: Number(event.target.value) })
                }
              />
              <output>{value.scale.toFixed(1)}×</output>
            </span>
          </label>
          <AiAvatarModelLibraryControls
            mode="live2d"
            onModelsChanged={onManagedModelsChanged}
          />
        </AvatarSettingsBand>
      ) : null}
      {selectedMode === "vrm3d" ? (
        <AvatarSettingsBand full={full} title="3D 模型设置" compactFieldset>
          <label className="live2d-setting-row">
            <span>渲染方案</span>
            <select
              aria-label="3D 模型渲染方案"
              value={vrm3dValue.useGpu ? "gpu" : "cpu"}
              onChange={(event) => {
                const useGpu = event.target.value === "gpu";
                const availability = useGpu
                  ? vrm3dGpuAvailability
                  : vrm3dCpuAvailability;
                if (availability.ready) updateVrm3d({ useGpu });
              }}
            >
              <option value="cpu" disabled={!vrm3dCpuAvailability.ready}>
                CPU
                {vrm3dCpuAvailability.ready ? "" : "（当前不可用）"}
              </option>
              <option value="gpu" disabled={!vrm3dGpuAvailability.ready}>
                GPU
                {vrm3dGpuAvailability.ready ? "" : "（当前不可用）"}
              </option>
            </select>
          </label>
          <label className="live2d-setting-row">
            <span>模型</span>
            <select
              value={vrm3dValue.modelId}
              onChange={(event) => updateVrm3d({ modelId: event.target.value })}
            >
              <option value="vrm1-constraint-twist-sample">
                VRM1 Constraint Twist Sample
              </option>
              {managedModels.vrm3d.map((model) => {
                const selectable = isManagedAvatarModelSelectable(
                  "vrm3d",
                  model.format,
                  selectedRuntimeReady,
                );
                return (
                  <option
                    key={managedAvatarModelId(model.id)}
                    value={managedAvatarModelId(model.id)}
                    disabled={!selectable}
                  >
                    {model.displayName}
                    {selectable ? "" : "（结构校验通过，等待运行时支持）"}
                  </option>
                );
              })}
            </select>
          </label>
          <AiAvatarModelLibraryControls
            mode="vrm3d"
            onModelsChanged={onManagedModelsChanged}
          />
          <label className="live2d-setting-row">
            <span>渲染质量</span>
            <select
              value={vrm3dValue.quality}
              onChange={(event) =>
                updateVrm3d({
                  quality: event.target
                    .value as AiAvatarVrm3dSettings["quality"],
                })
              }
            >
              <option value="low">节能</option>
              <option value="balanced">均衡</option>
              <option value="high">精细</option>
            </select>
          </label>
          <label className="live2d-setting-row">
            <span>模型缩放</span>
            <span className="live2d-scale-control">
              <input
                type="range"
                min="0.25"
                max="4"
                step="0.25"
                value={vrm3dValue.scale}
                onChange={(event) =>
                  updateVrm3d({ scale: Number(event.target.value) })
                }
              />
              <output>{vrm3dValue.scale.toFixed(2)}×</output>
            </span>
          </label>
          <label className="live2d-setting-row">
            <span>待机动作</span>
            <input
              type="checkbox"
              checked={vrm3dValue.idleMotion}
              onChange={(event) =>
                updateVrm3d({ idleMotion: event.target.checked })
              }
            />
          </label>
          <label className="live2d-setting-row">
            <span>说话时固定张口</span>
            <input
              type="checkbox"
              checked={vrm3dValue.fixedMouthAnimation}
              onChange={(event) =>
                updateVrm3d({
                  fixedMouthAnimation: event.target.checked,
                })
              }
            />
          </label>
        </AvatarSettingsBand>
      ) : null}
      {selectedMode === "desktopPet" ? (
        <AvatarSettingsBand full={full} title="桌宠设置" compactFieldset>
          <div className="live2d-setting-row">
            <span>渲染方案</span>
            <output aria-label="桌宠渲染方案">
              Canvas2D（固定，无独立 GPU 方案）
            </output>
          </div>
          <label className="live2d-setting-row">
            <span>桌宠</span>
            <select
              value={desktopPetValue.modelId ?? ""}
              onChange={(event) =>
                updateDesktopPet({ modelId: event.target.value || null })
              }
            >
              <option value="">未选择桌宠</option>
              <option value="xiaochen">小辰</option>
              {managedModels.desktopPet.map((model) => {
                const selectable = isManagedAvatarModelSelectable(
                  "desktopPet",
                  model.format,
                  selectedRuntimeReady,
                );
                return (
                  <option
                    key={managedAvatarModelId(model.id)}
                    value={managedAvatarModelId(model.id)}
                    disabled={!selectable}
                  >
                    {model.displayName}
                    {selectable ? "" : "（结构校验通过，等待运行时支持）"}
                  </option>
                );
              })}
            </select>
          </label>
          <AiAvatarModelLibraryControls
            mode="desktopPet"
            onModelsChanged={onManagedModelsChanged}
          />
          <label className="live2d-setting-row">
            <span>桌宠缩放</span>
            <span className="live2d-scale-control">
              <input
                type="range"
                min="0.5"
                max="2.25"
                step="0.25"
                value={desktopPetValue.scale}
                onChange={(event) =>
                  updateDesktopPet({ scale: Number(event.target.value) })
                }
              />
              <output>{desktopPetValue.scale.toFixed(2)}×</output>
            </span>
          </label>
          {(
            [
              ["roamDesktop", "桌面漫游"],
              ["climbWindows", "窗口与屏幕边缘攀爬"],
              ["mouseGrab", "鼠标抓取"],
              ["throwOnRelease", "松手抛掷与恢复"],
              ["randomActions", "随机动作"],
              ["fixedMouthAnimation", "说话时固定张口"],
            ] as const
          ).map(([key, label]) => (
            <label className="live2d-setting-row" key={key}>
              <span>{label}</span>
              <input
                type="checkbox"
                checked={desktopPetValue[key]}
                onChange={(event) =>
                  updateDesktopPet({ [key]: event.target.checked })
                }
              />
            </label>
          ))}
        </AvatarSettingsBand>
      ) : null}
        <AvatarSettingsBand full={full} title="气泡设置" compactFieldset>
          <label className="live2d-setting-row">
            <span>字体大小</span>
            <input
              type="number"
              min="10"
              max="32"
              value={value.bubbleFontSize}
              onChange={(event) =>
                update({
                  ...value,
                  bubbleFontSize: Number(event.target.value),
                })
              }
            />
          </label>
          <label className="live2d-setting-row">
            <span>字体风格</span>
            <select
              value={value.bubbleFontStyle}
              onChange={(event) =>
                update({
                  ...value,
                  bubbleFontStyle: event.target
                    .value as Live2dSettings["bubbleFontStyle"],
                })
              }
            >
              <option value="system">系统字体</option>
              <option value="rounded">圆体</option>
              <option value="serif">宋体</option>
              <option value="monospace">等宽字体</option>
            </select>
          </label>
          <label className="live2d-setting-row">
            <span>气泡透明度</span>
            <input
              type="range"
              min="0.2"
              max="1"
              step="0.05"
              value={value.bubbleOpacity}
              onChange={(event) =>
                update({
                  ...value,
                  bubbleOpacity: Number(event.target.value),
                })
              }
            />
          </label>
          <label className="live2d-setting-row">
            <span>边框颜色</span>
            <input
              type="color"
              value={value.bubbleBorderColor}
              onChange={(event) =>
                update({ ...value, bubbleBorderColor: event.target.value })
              }
            />
          </label>
          <label className="live2d-setting-row">
            <span>背景颜色</span>
            <input
              type="color"
              value={value.bubbleBackgroundColor}
              onChange={(event) =>
                update({ ...value, bubbleBackgroundColor: event.target.value })
              }
            />
          </label>
          <label className="live2d-setting-row">
            <span>回复停留（秒）</span>
            <input
              type="number"
              min="120"
              max="3600"
              step="10"
              value={Math.round(value.bubbleDurationMs / 1000)}
              onChange={(event) =>
                update({
                  ...value,
                  bubbleDurationMs: Number(event.target.value) * 1000,
                })
              }
            />
          </label>
          <div className="live2d-bubble-position-actions">
            <button
              type="button"
                className={full ? "settings-button" : undefined}
              disabled={!bubblePreviewEnabled}
              onClick={() => runCommand(setLive2dBubblesEditing(true))}
              {...effectAttributes("press_feedback")}
            >
              <Move size={15} /> 调节气泡位置和大小
            </button>
          </div>
        </AvatarSettingsBand>
      {full && selectedMode === "live2d" ? (
        <SettingsGroup title="动作与预览">
          <label className="live2d-setting-row">
            <span>待机动作</span>
            <input
              type="checkbox"
              disabled={selectedManagedModel === undefined}
              checked={value.idleMotion}
              onChange={(event) =>
                update({ ...value, idleMotion: event.target.checked })
              }
            />
          </label>
          {selectedModelIsHiyori ? <fieldset className="live2d-activity-bindings">
            <legend>状态与动作映射</legend>
            <div className="live2d-activity-binding-grid">
              <span aria-hidden="true">状态</span>
              <span aria-hidden="true">动作</span>
              <span aria-hidden="true">预览</span>
              {LIVE2D_ACTIVITY_CUES.map((cue) => {
                const binding = value.activityBindings[cue];
                return (
                  <div className="live2d-activity-binding-row" key={cue}>
                    <strong>{cueLabels[cue]}</strong>
                    <select
                      aria-label={`${cueLabels[cue]}动作`}
                      value={motionValue(binding)}
                      onChange={(event) =>
                        updateBinding(cue, {
                          ...binding,
                          ...parseMotion(event.target.value),
                        })
                      }
                    >
                      {motionOptions.map((option) => (
                        <option key={option.value} value={option.value}>
                          {option.label}
                        </option>
                      ))}
                    </select>
                    <button
                      type="button"
                      className="settings-icon-button"
                      disabled={!live2dPreviewEnabled || committed.modelId !== value.modelId}
                      title={`预览${cueLabels[cue]}`}
                      aria-label={`预览${cueLabels[cue]}映射`}
                      onClick={() =>
                        runCommand(publishLive2dControl({ kind: "cue", cue }))
                      }
                      {...effectAttributes("press_feedback")}
                    >
                      <Activity size={15} aria-hidden="true" />
                    </button>
                  </div>
                );
              })}
            </div>
            <button
              type="button"
              className="live2d-bindings-reset settings-button"
              onClick={() =>
                update({
                  ...value,
                  activityBindings: defaultLive2dActivityBindings,
                })
              }
              {...effectAttributes("press_feedback")}
            >
              <RotateCcw size={15} aria-hidden="true" /> 恢复默认映射
            </button>
          </fieldset> : null}
          <label className="live2d-setting-row">
            <span>视线跟随</span>
            <input
              type="checkbox"
              checked={value.pointerTracking}
              onChange={(event) =>
                update({ ...value, pointerTracking: event.target.checked })
              }
            />
          </label>
          <label className="live2d-setting-row">
            <span>回复动作</span>
            <input
              type="checkbox"
              disabled={!selectedModelIsHiyori}
              checked={value.replyMotion}
              onChange={(event) =>
                update({ ...value, replyMotion: event.target.checked })
              }
            />
          </label>
          <label className="live2d-setting-row">
            <span>说话时固定张口</span>
            <input
              type="checkbox"
              checked={value.textLipSync}
              onChange={(event) =>
                update({ ...value, textLipSync: event.target.checked })
              }
            />
          </label>
          <fieldset className="live2d-preview-actions">
            <legend className="visually-hidden">Live2D 预览</legend>
            <button
              type="button"
              className="settings-button"
              disabled={!live2dPreviewEnabled || !selectedModelIsHiyori || committed.modelId !== value.modelId}
              title="预览回复动作"
              onClick={() =>
                runCommand(
                  publishLive2dControl({
                    kind: "motion",
                    group: "TapBody",
                  }),
                )
              }
              {...effectAttributes("press_feedback")}
            >
              <Activity size={16} /> 动作
            </button>
            <button
              type="button"
              className="settings-button"
              disabled={!live2dPreviewEnabled}
              title="预览固定张口"
              onClick={previewMouth}
              {...effectAttributes("press_feedback")}
            >
              <MessageCircle size={16} /> 张口
            </button>
            <button
              type="button"
              className="settings-button"
              disabled={!live2dPreviewEnabled}
              title="恢复到主屏右下角"
              onClick={() => runCommand(resetLive2dWindowPosition())}
              {...effectAttributes("press_feedback")}
            >
              <RotateCcw size={16} /> 复位
            </button>
          </fieldset>
          <p className="live2d-note">
            当前不分析音频，说话期间只播放固定张口动画。
          </p>
        </SettingsGroup>
      ) : null}
      {full ? (
        <SettingsSaveStatus message={sourceChanged
          ? "形象设置来源已变化，当前草稿仍保留。"
          : settingsDirty ? "有未保存的修改" : "无未保存的修改"}
          {...(sourceChanged ? { tone: "error" } : {})}>
          <button type="button" className="settings-button" disabled={!settingsDirty && !sourceChanged}
            onClick={discardDraft} {...effectAttributes("press_feedback")}>
            <RotateCcw size={15} aria-hidden="true" /> 放弃修改
          </button>
          <button type="button" className="settings-button" disabled={!settingsDirty || !selectedRuntimeReady || sourceChanged}
            onClick={() => commitDraft()} {...effectAttributes("press_feedback")}>
            <Save size={15} aria-hidden="true" /> 保存设置
          </button>
        </SettingsSaveStatus>
      ) : <footer className="live2d-settings-savebar">
        <span>{settingsDirty ? "存在尚未保存的修改" : "当前设置已保存"}</span>
        <div>
          <button
            type="button"
            disabled={!settingsDirty}
            onClick={discardDraft}
            {...effectAttributes("press_feedback")}
          >
            <RotateCcw size={15} aria-hidden="true" /> 撤销
          </button>
          <button
            type="button"
            disabled={!settingsDirty || !selectedRuntimeReady}
            onClick={() => commitDraft()}
            {...effectAttributes("press_feedback")}
          >
            <Save size={15} aria-hidden="true" /> 保存设置
          </button>
        </div>
      </footer>}
      {full ? <PixelAiAvatarControls personId={personId} /> : null}
    </section>
  );
}

function AvatarSettingsBand({ full, title, compactFieldset = false, children }: Readonly<{
  full: boolean;
  title: string;
  compactFieldset?: boolean;
  children: ReactNode;
}>) {
  if (full) return <SettingsGroup title={title}>{children}</SettingsGroup>;
  return compactFieldset ? <fieldset className="live2d-bubble-settings"><legend>{title}</legend>{children}</fieldset> : <>{children}</>;
}

/** Complete, embeddable surface for the global YiChen settings page. */
export function AiAvatarSettingsPanel({
  personId,
}: Readonly<{ personId: string }>) {
  return <Live2dPanel personId={personId} full />;
}

/** @deprecated Use AiAvatarSettingsPanel. Kept for one release as an import alias. */
export const Live2dSettingsPanel = AiAvatarSettingsPanel;
