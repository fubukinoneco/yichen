import type { LucideIcon } from "lucide-react";
import {
  ArrowDown,
  ArrowLeft,
  ArrowRight,
  ArrowUp,
  Ban,
  Check,
  ChevronDown,
  Clock3,
  Cloud,
  DoorOpen,
  Download,
  Eraser,
  FolderPlus,
  Hand,
  ImagePlus,
  Lamp,
  Map as MapIcon,
  Moon,
  MousePointer2,
  Paintbrush,
  Pause,
  Play,
  Plus,
  Redo2,
  RotateCcw,
  Settings2,
  Sofa,
  Sun,
  SunDim,
  Sunrise,
  Sunset,
  Trash2,
  Undo2,
  Upload,
  UserRound,
  X,
} from "lucide-react";
import type { ChangeEvent, CSSProperties, ReactNode } from "react";
import { useEffect, useMemo, useRef, useState } from "react";
import { StandardGuidanceHelpButton } from "../../../components/guidance/standard-guidance-help-button.js";
import { clipFrames } from "./animation.js";
import { useClipFrame } from "./animation-hooks.js";
import { useSceneAssets } from "./asset-provider.js";
import { exportSceneCharacterPackage, resolveFrameSprite } from "./assets.js";
import { mapCharacterImages } from "./character-assets.js";
import { CharacterContactEditor } from "./character-contact-editor.js";
import {
  applyCharacter,
  avatarAnimationClip,
  BUILTIN_CHARACTER_IDS,
  getBuiltinCharacterPackageHref,
  getCharacterLibrary,
  importCharacterFile,
  resolveAvatarCharacter,
  selectCharacter,
} from "./characters.js";
import { DetailDialog } from "./detail-dialog.js";
import { FurnitureUsePointEditor } from "./furniture-use-point-editor.js";
import {
  defaultFurnitureAnimationAction,
  furnitureStaticVisual,
  synchronizeFurnitureStatic,
  withFurnitureStaticImage,
} from "./furniture-visual.js";
import type { LibraryCollection, LibraryKind } from "./library.js";
import { getLibraryCollection, withLibraryCollection } from "./library.js";
import { LibraryBrowser } from "./library-browser.js";
import { furnitureLightCell } from "./lighting.js";
import {
  defaultLightingSettings,
  LIGHTING_PHASE_LABELS,
  LIGHTING_PHASE_START_HOURS,
  WEATHER_STYLES,
} from "./lighting-config.js";
import { walkable } from "./model.js";
import { WALK_ANIMATION_CYCLE_MS } from "./movement.js";
import { PixelPainter } from "./painter.js";
import { arrivalFor } from "./runtime.js";
import { SpriteAvatar, SpriteThumb } from "./scene.js";
import { furnitureCells } from "./spatial.js";
import type {
  ActionKind,
  ActorActionId,
  ActorId,
  AnimationClip,
  Avatar,
  CharacterDefinition,
  Direction,
  FurnitureAction,
  FurnitureCell,
  FurnitureDefinition,
  FurnitureLight,
  LightingPhase,
  LightingSettings,
  Point,
  Portal,
  RoomMap,
  RoomToolsProps,
  SceneDocument,
  TileKind,
  WeatherKind,
} from "./types.js";
import { ACTOR_ACTIONS, LIGHTING_PHASES, WEATHER_KINDS } from "./types.js";
import "./panels.css";

const TILES: {
  kind: TileKind;
  label: string;
  color: string;
  pattern?: string | undefined;
}[] = [
  { kind: "grass", label: "草地", color: "#8bad70" },
  { kind: "wood", label: "木地板", color: "#c9a576", pattern: "wood" },
  { kind: "stone", label: "石砖", color: "#bdc7c4", pattern: "stone" },
  { kind: "wall", label: "墙壁", color: "#85928d", pattern: "wall" },
  { kind: "water", label: "水面", color: "#87b4bf", pattern: "water" },
  { kind: "flower", label: "花草", color: "#93ad70", pattern: "flower" },
  { kind: "sand", label: "沙地", color: "#d5c792" },
];
const ACTION_LABELS: Record<ActionKind, string> = {
  status: "设置状态",
  content: "分享内容",
  module: "模块快捷方式",
  animation: "无附加效果",
};
const ACTOR_ACTION_LABELS: Record<ActorActionId, string> = {
  idle: "待命",
  walk: "行走",
  sit: "坐下",
  lie: "躺下 / 睡觉",
  work: "站立工作",
  "work-seated": "坐着工作",
  exercise: "锻炼",
};
const DIRECTIONS: { value: Direction; label: string; icon: LucideIcon }[] = [
  { value: "down", label: "正面", icon: ArrowDown },
  { value: "left", label: "左面", icon: ArrowLeft },
  { value: "up", label: "背面", icon: ArrowUp },
  { value: "right", label: "右面", icon: ArrowRight },
];
const PHASE_ICONS: Record<LightingPhase, LucideIcon> = {
  "deep-night": Moon,
  dawn: Sunrise,
  morning: SunDim,
  noon: Sun,
  afternoon: SunDim,
  evening: Sunset,
};

function IconButton({
  icon: Icon,
  label,
  onClick,
  disabled = false,
  pressed,
}: {
  icon: LucideIcon;
  label: string;
  onClick: () => void;
  disabled?: boolean | undefined;
  pressed?: boolean | undefined;
}) {
  return (
    <button
      type="button"
      className="pixel-tools-icon-button"
      title={label}
      aria-label={label}
      onClick={onClick}
      disabled={disabled}
      aria-pressed={pressed}
    >
      <Icon size={17} />
    </button>
  );
}

function Toggle({
  label,
  checked,
  onChange,
  disabled = false,
}: {
  label: string;
  checked: boolean;
  onChange: (value: boolean) => void;
  disabled?: boolean | undefined;
}) {
  return (
    <label
      className={`pixel-tools-toggle-row${disabled ? " pixel-tools-toggle-row--disabled" : ""}`}
    >
      <span>{label}</span>
      <input
        type="checkbox"
        checked={checked}
        onChange={(event) => onChange(event.target.checked)}
        disabled={disabled}
      />
      <span className="pixel-tools-toggle-track" aria-hidden="true" />
    </label>
  );
}

function Section({
  title,
  children,
  extra,
}: {
  title: string;
  children: ReactNode;
  extra?: ReactNode | undefined;
}) {
  return (
    <section className="pixel-tools-tool-section">
      <header className="pixel-tools-section-heading">
        <h3>{title}</h3>
        {extra}
      </header>
      {children}
    </section>
  );
}

function emptyClip(): AnimationClip {
  return {
    frames: [],
    directions: { down: [], left: [], up: [], right: [] },
    frameMs: 1000,
    playback: "loop",
  };
}

function withDirectionFrames(
  clip: AnimationClip,
  direction: Direction,
  frames: string[],
): AnimationClip {
  return {
    ...clip,
    ...(direction === "down" ? { frames } : {}),
    directions: { ...clip.directions, [direction]: frames },
  };
}

function DirectionPicker({
  value,
  label,
  disabled = false,
  wall = false,
  onChange,
}: {
  value: Direction;
  label: string;
  disabled?: boolean | undefined;
  wall?: boolean | undefined;
  onChange: (direction: Direction) => void;
}) {
  return (
    <fieldset className="pixel-tools-direction-picker" aria-label={label}>
      {DIRECTIONS.map(({ value: direction, label: name, icon: Icon }) => (
        <button
          type="button"
          key={direction}
          title={`${label}：${name}`}
          aria-label={`${label}：${name}`}
          aria-pressed={value === direction}
          disabled={
            disabled ||
            (wall && (direction === "left" || direction === "right"))
          }
          onClick={() => onChange(direction)}
        >
          <Icon size={14} />
          <span>{name}</span>
        </button>
      ))}
    </fieldset>
  );
}

function FrameImage({
  image,
  name = "",
}: {
  image: string;
  name?: string | undefined;
}) {
  const assets = useSceneAssets();
  const [resolved, setResolved] = useState<{
    image: string;
    src: string;
    owner: number | undefined;
  } | null>(null);
  useEffect(() => {
    let current = true;
    resolveFrameSprite(image, "furniture", undefined, "down", false, assets)
      .then((sprite) => {
        if (current)
          setResolved({ image, src: sprite.src, owner: assets?.cacheId });
      })
      .catch(() => undefined);
    return () => {
      current = false;
    };
  }, [image, assets]);
  return (
    <span className="pixel-tools-frame-bitmap">
      {resolved?.image === image && resolved.owner === assets?.cacheId && (
        <img src={resolved.src} alt={name} draggable={false} />
      )}
    </span>
  );
}

function ClipEditor({
  clip,
  direction,
  fallback,
  label,
  disabled,
  animations,
  onChange,
  onDirection,
  onPaint,
  onImport,
}: {
  clip: AnimationClip;
  direction: Direction;
  fallback: string;
  label: string;
  disabled: boolean;
  animations: boolean;
  onChange: (clip: AnimationClip) => void;
  onDirection: (direction: Direction) => void;
  onPaint: (direction: Direction, index: number | null) => void;
  onImport: (direction: Direction) => void;
}) {
  const frames = clipFrames(clip, direction);
  const [playing, setPlaying] = useState(false);
  const [restart, setRestart] = useState(0);
  const [frameMsText, setFrameMsText] = useState(String(clip.frameMs));
  useEffect(() => {
    setFrameMsText(String(clip.frameMs));
  }, [clip.frameMs]);
  // biome-ignore lint/correctness/useExhaustiveDependencies: A changed clip identity stops preview even when its timing values are unchanged.
  useEffect(() => {
    setPlaying(false);
  }, [direction, label]);
  useEffect(() => {
    if (frames.length < 2) setPlaying(false);
  }, [frames.length]);
  const frame = useClipFrame(clip, direction, {
    enabled: playing && animations,
    restartKey: restart,
  });
  function changeFrames(next: string[]) {
    onChange(withDirectionFrames(clip, direction, next));
  }
  function moveFrame(index: number, offset: number) {
    const next = frames.slice();
    const target = index + offset;
    if (
      target < 0 ||
      target >= next.length ||
      next[index] === undefined ||
      next[target] === undefined
    )
      return;
    [next[index], next[target]] = [next[target]!, next[index]!];
    changeFrames(next);
  }
  return (
    <div
      className="pixel-tools-clip-editor"
      data-clip-editor="furniture"
      data-frame-count={frames.length}
      data-direction={direction}
    >
      <DirectionPicker
        label={`${label}动画朝向`}
        value={direction}
        onChange={onDirection}
      />
      <div className="pixel-tools-animation-preview">
        <div
          className="pixel-tools-animation-preview-image"
          data-preview-frame={frame.index}
        >
          <FrameImage
            image={frame.image ?? fallback}
            name={`${label}动画预览`}
          />
        </div>
        <div className="pixel-tools-animation-preview-meta">
          <span>
            {frames.length === 0
              ? "静态"
              : frames.length === 1
                ? "锁定形态"
                : `${frames.length} 帧 / ${clip.playback === "loop" ? "循环" : "单次"}`}
          </span>
          <div className="pixel-tools-icon-pair">
            <IconButton
              icon={playing ? Pause : Play}
              label={playing ? `暂停${label}预览` : `播放${label}预览`}
              disabled={frames.length < 2 || !animations}
              onClick={() => {
                setRestart((value) => value + 1);
                setPlaying((value) => !value);
              }}
            />
            <IconButton
              icon={RotateCcw}
              label={`重播${label}预览`}
              disabled={frames.length < 2 || !animations}
              onClick={() => {
                setPlaying(true);
                setRestart((value) => value + 1);
              }}
            />
          </div>
        </div>
      </div>
      <div className="pixel-tools-subsection-heading">
        <h4>
          图片组 <span className="pixel-tools-count">{frames.length}/10</span>
        </h4>
        <div className="pixel-tools-icon-pair">
          <IconButton
            icon={Upload}
            label={`导入${label}动画帧`}
            disabled={disabled || frames.length >= 10}
            onClick={() => onImport(direction)}
          />
          <IconButton
            icon={Paintbrush}
            label={`绘制${label}动画帧`}
            disabled={disabled || frames.length >= 10}
            onClick={() => onPaint(direction, null)}
          />
          <IconButton
            icon={Trash2}
            label={`清空${label}当前朝向动画帧`}
            disabled={disabled || frames.length === 0}
            onClick={() => changeFrames([])}
          />
        </div>
      </div>
      {frames.length > 0 && (
        <div className="pixel-tools-frame-list">
          {frames.map((image, index) => (
            <div
              className="pixel-tools-frame-item"
              // biome-ignore lint/suspicious/noArrayIndexKey: Repeated images have no identity; this element represents an ordered animation slot.
              key={`${index}-${image.slice(0, 48)}`}
            >
              <button
                type="button"
                className="pixel-tools-frame-image"
                title={`编辑第 ${index + 1} 帧`}
                aria-label={`编辑${label}第 ${index + 1} 帧`}
                disabled={disabled}
                onClick={() => onPaint(direction, index)}
              >
                <FrameImage image={image} name={`第 ${index + 1} 帧`} />
                <span>{index + 1}</span>
              </button>
              <div className="pixel-tools-frame-controls">
                <IconButton
                  icon={ArrowLeft}
                  label={`第 ${index + 1} 帧前移`}
                  disabled={disabled || index === 0}
                  onClick={() => moveFrame(index, -1)}
                />
                <IconButton
                  icon={X}
                  label={`删除第 ${index + 1} 帧`}
                  disabled={disabled}
                  onClick={() =>
                    changeFrames(
                      frames.filter((_, current) => current !== index),
                    )
                  }
                />
                <IconButton
                  icon={ArrowRight}
                  label={`第 ${index + 1} 帧后移`}
                  disabled={disabled || index + 1 === frames.length}
                  onClick={() => moveFrame(index, 1)}
                />
              </div>
            </div>
          ))}
        </div>
      )}
      <div className="pixel-tools-field-pair">
        <label className="pixel-tools-field">
          <span>帧间隔 / 毫秒</span>
          <input
            aria-label={`${label}帧间隔 / 毫秒`}
            type="number"
            min={500}
            max={10000}
            step={250}
            value={frameMsText}
            disabled={disabled || frames.length < 2}
            onChange={(event) => setFrameMsText(event.target.value)}
            onBlur={() => {
              const frameMs = Math.max(
                500,
                Math.min(10000, Math.round(Number(frameMsText) || 1000)),
              );
              setFrameMsText(String(frameMs));
              if (frameMs !== clip.frameMs) onChange({ ...clip, frameMs });
            }}
            onKeyDown={(event) => {
              if (event.key === "Enter") event.currentTarget.blur();
            }}
          />
        </label>
        <label className="pixel-tools-field">
          <span>播放方式</span>
          <select
            aria-label={`${label}播放方式`}
            value={clip.playback}
            disabled={disabled || frames.length < 2}
            onChange={(event) =>
              onChange({
                ...clip,
                playback: event.target.value as AnimationClip["playback"],
              })
            }
          >
            <option value="loop">循环</option>
            <option value="once">单次后锁定</option>
          </select>
        </label>
      </div>
    </div>
  );
}

function definitionWithImage(image: string): FurnitureDefinition {
  return {
    id: `custom-${crypto.randomUUID()}`,
    name: "我的家具",
    image,
    width: 1,
    height: 1,
    renderHeight: 2,
    layer: "object",
    blocking: true,
    cellRules: [{ x: 0, y: 0, blocked: true, interactive: true }],
    usePoints: [],
    capacity: 1,
    frames: [],
    frameMs: 1000,
    actions: [
      {
        id: crypto.randomUUID(),
        label: "使用",
        kind: "status",
        status: "正在使用",
      },
    ],
  };
}

function characterAvatars(
  document: Pick<SceneDocument, "avatars" | "characters">,
): Avatar[] {
  const library = getCharacterLibrary(document);
  return document.avatars.map((avatar) =>
    resolveAvatarCharacter(avatar, library),
  );
}

function spatialPatch(
  definition: FurnitureDefinition,
  width: number,
  height: number,
  layer = definition.layer ?? "object",
): Partial<FurnitureDefinition> {
  const current = furnitureCells(definition);
  const depth = layer === "wall" ? 1 : height;
  const cellRules: FurnitureCell[] = [];
  for (let y = 0; y < depth; y++)
    for (let x = 0; x < width; x++) {
      const previous = current.find((cell) => cell.x === x && cell.y === y);
      cellRules.push({
        x,
        y,
        blocked: layer === "object" && Boolean(previous?.blocked),
        interactive: Boolean(previous?.interactive),
      });
    }
  const previousLightCell = furnitureLightCell(definition);
  const light = definition.light
    ? {
        ...definition.light,
        cell: {
          x: Math.min(width - 1, previousLightCell.x),
          y: Math.min(depth - 1, previousLightCell.y),
        },
      }
    : undefined;
  return {
    width,
    height: depth,
    renderHeight: Math.max(definition.renderHeight ?? definition.height, depth),
    layer,
    cellRules,
    blocking: cellRules.some((cell) => cell.blocked),
    ...(light ? { light } : {}),
  };
}

function FootprintEditor({
  definition,
  disabled,
  onChange,
}: {
  definition: FurnitureDefinition;
  disabled: boolean;
  onChange: (patch: Partial<FurnitureDefinition>) => void;
}) {
  const [mode, setMode] = useState<"blocked" | "interactive">("blocked");
  const layer = definition.layer ?? "object";
  const activeMode = layer !== "object" ? "interactive" : mode;
  const cells = furnitureCells(definition);
  const renderHeight = definition.renderHeight ?? definition.height;
  const previewStyle = {
    "--preview-width": definition.width,
    "--preview-ground-height": definition.height,
    "--preview-render-height": renderHeight,
    "--preview-height": Math.max(renderHeight, definition.height),
  } as CSSProperties;

  function toggleCell(point: Point) {
    if (disabled) return;
    const cellRules = cells.map((cell) => {
      if (cell.x !== point.x || cell.y !== point.y) return cell;
      return { ...cell, [activeMode]: !cell[activeMode] };
    });
    onChange({ cellRules, blocking: cellRules.some((cell) => cell.blocked) });
  }

  return (
    <div className="pixel-tools-footprint-editor">
      <div className="pixel-tools-spatial-preview">
        <div
          className="pixel-tools-visual-preview"
          role="img"
          style={previewStyle}
          aria-label={`图像高 ${renderHeight} 格，地面宽 ${definition.width} 格，深 ${definition.height} 格`}
        >
          <div className="pixel-tools-visual-preview-object">
            <SpriteThumb {...furnitureStaticVisual(definition)} name="" />
            <span className="pixel-tools-preview-ground" />
          </div>
        </div>
        <dl className="pixel-tools-spatial-metrics">
          <div>
            <dt>图像高度</dt>
            <dd>{renderHeight} 格</dd>
          </div>
          <div>
            <dt>地面范围</dt>
            <dd>
              {definition.width} × {definition.height} 格
            </dd>
          </div>
          <div>
            <dt>阻挡 / 交互</dt>
            <dd>
              {cells.filter((cell) => cell.blocked).length} /{" "}
              {cells.filter((cell) => cell.interactive).length} 格
            </dd>
          </div>
          <div>
            <dt>同时使用</dt>
            <dd>{definition.capacity ?? 1} 人</dd>
          </div>
        </dl>
      </div>
      <div className="pixel-tools-subsection-heading">
        <h4>地面格</h4>
        <fieldset className="pixel-tools-cell-modes" aria-label="地面格属性">
          {(
            [
              ["blocked", "阻挡", Ban],
              ["interactive", "交互", Hand],
            ] as const
          ).map(([value, label, Icon]) => (
            <button
              type="button"
              key={value}
              aria-label={`编辑${label}格`}
              title={label}
              aria-pressed={activeMode === value}
              disabled={
                disabled || (layer !== "object" && value !== "interactive")
              }
              onClick={() => setMode(value)}
            >
              <Icon size={13} />
              <span>{label}</span>
            </button>
          ))}
        </fieldset>
      </div>
      <fieldset
        className="pixel-tools-footprint-grid"
        style={{ gridTemplateColumns: `repeat(${definition.width}, 36px)` }}
        aria-label="家具地面格"
      >
        {cells.map((cell) => {
          const state = [
            cell.blocked ? "阻挡" : "通行",
            cell.interactive ? "交互" : null,
          ]
            .filter(Boolean)
            .join("、");
          return (
            <button
              type="button"
              key={`${cell.x},${cell.y}`}
              className={`pixel-tools-footprint-cell${cell.blocked ? " pixel-tools-footprint-cell--blocked" : ""}`}
              data-furniture-cell={`${cell.x},${cell.y}`}
              data-blocked={cell.blocked}
              data-interactive={cell.interactive}
              title={`地面格 ${cell.x + 1}, ${cell.y + 1}：${state}`}
              aria-label={`地面格 ${cell.x + 1}, ${cell.y + 1}，${state}`}
              aria-pressed={cell[activeMode]}
              disabled={disabled}
              onClick={() => toggleCell(cell)}
            >
              {cell.blocked && (
                <Ban size={13} className="pixel-tools-cell-blocked" />
              )}
              {cell.interactive && (
                <Hand size={12} className="pixel-tools-cell-interactive" />
              )}
            </button>
          );
        })}
      </fieldset>
    </div>
  );
}

function FurnitureLightingEditor({
  definition,
  disabled,
  onChange,
}: {
  definition: FurnitureDefinition;
  disabled: boolean;
  onChange: (patch: Partial<FurnitureDefinition>) => void;
}) {
  const light: FurnitureLight = definition.light ?? {
    enabled: false,
    kind: "lamp",
    color: "#ffe3a3",
    radius: 6,
    intensity: 0.95,
  };
  const selectedCell = furnitureLightCell(definition, light);
  const shapeActions = definition.actions.filter((action) => action.animation);
  function changeLight(patch: Partial<FurnitureLight>) {
    onChange({ light: { ...light, cell: selectedCell, ...patch } });
  }
  const bounded = (value: string, min: number, max: number, fallback: number) =>
    Math.max(min, Math.min(max, Number(value) || fallback));
  return (
    <div
      className="pixel-tools-furniture-lighting"
      data-furniture-lighting={definition.id}
    >
      <div className="pixel-tools-subsection-heading">
        <h4>光源</h4>
        <Lamp size={14} />
      </div>
      <Toggle
        label="家具作为光源"
        checked={light.enabled}
        disabled={disabled}
        onChange={(enabled) => changeLight({ enabled })}
      />
      {light.enabled && (
        <>
          <div className="pixel-tools-subsection-heading">
            <h4>发光格</h4>
            <span className="pixel-tools-count">
              {selectedCell.x + 1}, {selectedCell.y + 1}
            </span>
          </div>
          <fieldset
            className="pixel-tools-footprint-grid"
            style={{
              gridTemplateColumns: `repeat(${definition.width}, minmax(0, 36px))`,
            }}
            aria-label="家具发光格"
          >
            {furnitureCells(definition).map((cell) => {
              const selected =
                cell.x === selectedCell.x && cell.y === selectedCell.y;
              return (
                <button
                  type="button"
                  key={`${cell.x},${cell.y}`}
                  className="pixel-tools-footprint-cell"
                  style={{ width: "100%" }}
                  data-light-cell={`${cell.x},${cell.y}`}
                  title={`发光格 ${cell.x + 1}, ${cell.y + 1}`}
                  aria-label={`发光格 ${cell.x + 1}, ${cell.y + 1}`}
                  aria-pressed={selected}
                  disabled={disabled}
                  onClick={() =>
                    changeLight({ cell: { x: cell.x, y: cell.y } })
                  }
                >
                  {selected && <Lamp size={17} />}
                </button>
              );
            })}
          </fieldset>
          <label className="pixel-tools-field pixel-tools-field--horizontal">
            <span>光源类型</span>
            <select
              aria-label="光源类型"
              value={light.kind}
              disabled={disabled}
              onChange={(event) =>
                changeLight({
                  kind: event.target.value as FurnitureLight["kind"],
                })
              }
            >
              <option value="lamp">固定灯光</option>
              <option value="window">窗户透光</option>
            </select>
          </label>
          <label className="pixel-tools-field pixel-tools-field--horizontal">
            <span>光源颜色</span>
            <input
              aria-label="光源颜色"
              type="color"
              value={light.color}
              disabled={disabled}
              onChange={(event) => changeLight({ color: event.target.value })}
            />
          </label>
          <label className="pixel-tools-field pixel-tools-field--horizontal">
            <span>光源半径 / 格</span>
            <input
              aria-label="光源半径 / 格"
              type="number"
              min={0.5}
              max={12}
              step={0.5}
              value={light.radius}
              disabled={disabled}
              onChange={(event) =>
                changeLight({
                  radius: bounded(event.target.value, 0.5, 12, light.radius),
                })
              }
            />
          </label>
          <label className="pixel-tools-field">
            <span>
              光源强度 <output>{Math.round(light.intensity * 100)}%</output>
            </span>
            <input
              aria-label="光源强度"
              type="range"
              min={0}
              max={1}
              step={0.05}
              value={light.intensity}
              disabled={disabled}
              onChange={(event) =>
                changeLight({ intensity: Number(event.target.value) })
              }
            />
          </label>
          <Toggle
            label="随家具形态开关"
            checked={light.activeActionIds !== undefined}
            disabled={disabled || shapeActions.length === 0}
            onChange={(enabled) =>
              changeLight({
                activeActionIds: enabled
                  ? [definition.defaultAnimationActionId ?? shapeActions[0]!.id]
                  : undefined,
              })
            }
          />
          {light.activeActionIds !== undefined && (
            <fieldset
              className="pixel-tools-light-action-list"
              aria-label="发光形态"
            >
              {shapeActions.map((action) => (
                <label key={action.id}>
                  <input
                    type="checkbox"
                    aria-label={`形态 ${action.label} 发光`}
                    checked={light.activeActionIds!.includes(action.id)}
                    disabled={disabled}
                    onChange={(event) =>
                      changeLight({
                        activeActionIds: event.target.checked
                          ? [...light.activeActionIds!, action.id]
                          : light.activeActionIds!.filter(
                              (id) => id !== action.id,
                            ),
                      })
                    }
                  />
                  <span>{action.label}</span>
                </label>
              ))}
            </fieldset>
          )}
        </>
      )}
    </div>
  );
}

function LightingPage({ props }: { props: RoomToolsProps }) {
  const settings =
    props.document.settings.lighting ?? defaultLightingSettings();
  const disabled =
    Boolean(props.paused) ||
    !props.editor.enabled ||
    !(
      props.canEdit ??
      (props.map.ownerId === props.viewerId ||
        (props.map.ownerId === "public" && props.admin))
    );
  function change(patch: Partial<LightingSettings>) {
    if (disabled) return;
    props.onSettings({
      ...props.document.settings,
      lighting: { ...settings, ...patch },
    });
  }
  return (
    <Section title="光影" extra={<Sun size={16} />}>
      <fieldset
        className="pixel-tools-lighting-settings"
        data-lighting-settings
        disabled={disabled}
      >
        <Toggle
          label="光照"
          checked={settings.enabled}
          onChange={(enabled) => change({ enabled })}
        />
        <Toggle
          label="柔和阴影"
          checked={settings.shadows}
          onChange={(shadows) => change({ shadows })}
        />
        <fieldset
          className="pixel-tools-lighting-mode"
          aria-label="光照时段模式"
        >
          <button
            type="button"
            aria-pressed={settings.mode === "auto"}
            onClick={() => change({ mode: "auto" })}
          >
            <Clock3 size={14} />
            <span>自动</span>
          </button>
          <button
            type="button"
            aria-pressed={settings.mode === "manual"}
            onClick={() => change({ mode: "manual" })}
          >
            <Sun size={14} />
            <span>手动</span>
          </button>
        </fieldset>
        {settings.mode === "auto" && (
          <div className="pixel-tools-lighting-clock">
            <Clock3 size={13} />
            <span>房间时间</span>
          </div>
        )}
        <fieldset className="pixel-tools-lighting-phases" aria-label="光照时段">
          {LIGHTING_PHASES.map((phase, index) => {
            const Icon = PHASE_ICONS[phase];
            return (
              <button
                type="button"
                key={phase}
                aria-label={`光照时段：${LIGHTING_PHASE_LABELS[phase]}`}
                aria-pressed={
                  settings.mode === "manual" && settings.phase === phase
                }
                onClick={() => change({ mode: "manual", phase })}
              >
                <Icon size={17} />
                <strong>{LIGHTING_PHASE_LABELS[phase]}</strong>
                <span>
                  {String(LIGHTING_PHASE_START_HOURS[index]).padStart(2, "0")}
                  :00–
                  {String(LIGHTING_PHASE_START_HOURS[index + 1] ?? 24).padStart(
                    2,
                    "0",
                  )}
                  :00
                </span>
              </button>
            );
          })}
        </fieldset>
        <div className="pixel-tools-weather-settings">
          <div className="pixel-tools-subsection-heading">
            <h4>天气</h4>
            <Cloud size={15} />
          </div>
          <label className="pixel-tools-field pixel-tools-field--horizontal">
            <span>当前天气</span>
            <select
              aria-label="天气"
              value={settings.weather ?? "sunny"}
              onChange={(event) =>
                change({ weather: event.target.value as WeatherKind })
              }
            >
              {WEATHER_KINDS.map((weather) => (
                <option key={weather} value={weather}>
                  {WEATHER_STYLES[weather].label}
                </option>
              ))}
            </select>
          </label>
          <Toggle
            label="天气效果"
            checked={settings.weatherEffects ?? true}
            onChange={(weatherEffects) => change({ weatherEffects })}
          />
        </div>
      </fieldset>
    </Section>
  );
}

function DefinitionEditor({
  definition,
  disabled,
  animations,
  placedDirection,
  avatars,
  spriteScale,
  availableShortcuts = [],
  onDirection,
  onChange,
  onPaint,
  onImport,
  onFramePaint,
  onFrameImport,
}: {
  definition: FurnitureDefinition;
  disabled: boolean;
  animations: boolean;
  placedDirection: Direction;
  avatars: Avatar[];
  spriteScale: number;
  availableShortcuts?: RoomToolsProps["availableShortcuts"] | undefined;
  onDirection: (direction: Direction) => void;
  onChange: (definition: FurnitureDefinition) => void;
  onPaint: (direction: Direction) => void;
  onImport: (direction: Direction) => void;
  onFramePaint: (
    actionId: string,
    direction: Direction,
    index: number | null,
  ) => void;
  onFrameImport: (actionId: string, direction: Direction) => void;
}) {
  const [draft, setDraft] = useState(definition);
  const [page, setPage] = useState<
    "visual" | "space" | "use-points" | "actions" | "lighting"
  >("actions");
  const [imageDirection, setImageDirection] = useState<Direction>("down");
  const [animationDirection, setAnimationDirection] =
    useState<Direction>("down");
  const [actionId, setActionId] = useState(
    definition.actions.find((action) => action.animation)?.id ??
      definition.actions[0]?.id ??
      "",
  );
  useEffect(() => {
    setDraft(definition);
  }, [definition]);
  const selectedAction =
    draft.actions.find((action) => action.id === actionId) ?? draft.actions[0];
  const selectedActionIndex = selectedAction
    ? draft.actions.indexOf(selectedAction)
    : -1;
  function commit(patch: Partial<FurnitureDefinition> = {}) {
    if (disabled) return;
    const next = { ...synchronizeFurnitureStatic(draft), ...patch };
    next.name = next.name.trim().slice(0, 48) || definition.name;
    next.actions = next.actions.map((action, index) => ({
      ...action,
      label: action.label.trim().slice(0, 32) || `动作 ${index + 1}`,
      ...(action.kind === "status"
        ? { status: action.status?.trim().slice(0, 80) || "正在使用" }
        : {}),
    }));
    if (next.light?.activeActionIds !== undefined)
      next.light = {
        ...next.light,
        activeActionIds: next.light.activeActionIds.filter((actionId) =>
          next.actions.some(
            (action) => action.id === actionId && action.animation,
          ),
        ),
      };
    if (
      !next.actions.some(
        (action) =>
          action.id === next.defaultAnimationActionId && action.animation,
      )
    )
      next.defaultAnimationActionId = next.actions.find(
        (action) => action.animation,
      )?.id;
    setDraft(definition);
    onChange(next);
  }
  function updateAction(
    index: number,
    patch: Partial<FurnitureAction>,
    save = false,
  ) {
    const actions = draft.actions.map((action, current) =>
      current === index ? { ...action, ...patch } : action,
    );
    if (save) commit({ actions });
    else setDraft({ ...draft, actions });
  }
  return (
    <div className="pixel-tools-definition-editor">
      <div
        className="pixel-tools-detail-tabs pixel-tools-detail-tabs--furniture"
        role="tablist"
        aria-label="家具设置分组"
      >
        {(
          [
            ["visual", "外观"],
            ["space", "占用"],
            ["use-points", "作用点"],
            ["actions", "交互"],
            ["lighting", "光源"],
          ] as const
        ).map(([value, label]) => (
          <button
            type="button"
            role="tab"
            key={value}
            aria-selected={page === value}
            onClick={() => setPage(value)}
          >
            {label}
          </button>
        ))}
      </div>
      {page === "visual" && (
        <>
          <div className="pixel-tools-field">
            <span>放置朝向</span>
            <DirectionPicker
              label="家具放置朝向"
              value={placedDirection}
              disabled={disabled}
              wall={draft.layer === "wall"}
              onChange={onDirection}
            />
          </div>
          <div className="pixel-tools-field">
            <span>静态图片朝向</span>
            <DirectionPicker
              label="家具图片朝向"
              value={imageDirection}
              onChange={setImageDirection}
            />
          </div>
          <div className="pixel-tools-definition-image">
            <SpriteThumb
              {...furnitureStaticVisual(draft, imageDirection)}
              name={draft.name}
            />
            <div>
              <button
                type="button"
                className="pixel-tools-button"
                disabled={disabled}
                onClick={() => onImport(imageDirection)}
              >
                <Upload size={14} />
                换图片
              </button>
              <button
                type="button"
                className="pixel-tools-button"
                disabled={disabled}
                onClick={() => onPaint(imageDirection)}
              >
                <Paintbrush size={14} />
                画图片
              </button>
            </div>
          </div>
          {draft.actions.some((action) => action.animation) && (
            <label className="pixel-tools-field">
              <span>默认静态：动作第 0 帧</span>
              <select
                aria-label="默认静态动作"
                value={defaultFurnitureAnimationAction(draft)?.id ?? ""}
                disabled={disabled}
                onChange={(event) =>
                  commit({ defaultAnimationActionId: event.target.value })
                }
              >
                <option value="" disabled>
                  选择动作第 0 帧
                </option>
                {draft.actions
                  .filter((action) => action.animation)
                  .map((action) => (
                    <option key={action.id} value={action.id}>
                      {action.label}
                    </option>
                  ))}
              </select>
            </label>
          )}
          <label className="pixel-tools-field">
            <span>家具名称</span>
            <input
              value={draft.name}
              maxLength={48}
              disabled={disabled}
              onChange={(event) =>
                setDraft({ ...draft, name: event.target.value })
              }
              onBlur={() => commit()}
              onKeyDown={(event) => {
                if (event.key === "Enter") event.currentTarget.blur();
              }}
            />
          </label>
          <label className="pixel-tools-field pixel-tools-field--horizontal">
            <span>图像高度 / 格</span>
            <input
              type="number"
              min={draft.height}
              max={8}
              step={1}
              value={draft.renderHeight ?? draft.height}
              disabled={disabled}
              onChange={(event) =>
                commit({
                  renderHeight: Math.max(
                    draft.height,
                    Math.min(
                      8,
                      Math.round(Number(event.target.value) || draft.height),
                    ),
                  ),
                })
              }
            />
          </label>
        </>
      )}
      {page === "space" && (
        <>
          <label className="pixel-tools-field pixel-tools-field--horizontal">
            <span>放置层</span>
            <select
              aria-label="家具放置层"
              value={draft.layer ?? "object"}
              disabled={disabled}
              onChange={(event) =>
                commit(
                  spatialPatch(
                    draft,
                    draft.width,
                    draft.height,
                    event.target.value as FurnitureDefinition["layer"],
                  ),
                )
              }
            >
              <option value="floor">地面装饰</option>
              <option value="object">落地家具</option>
              <option value="wall">墙上物件</option>
            </select>
          </label>
          <div className="pixel-tools-field-pair">
            <label className="pixel-tools-field">
              <span>地面宽度 / 格</span>
              <input
                type="number"
                min={1}
                max={4}
                step={1}
                value={draft.width}
                disabled={disabled}
                onChange={(event) =>
                  commit(
                    spatialPatch(
                      draft,
                      Math.max(
                        1,
                        Math.min(
                          4,
                          Math.round(Number(event.target.value) || 1),
                        ),
                      ),
                      draft.height,
                    ),
                  )
                }
              />
            </label>
            <label className="pixel-tools-field">
              <span>地面深度 / 格</span>
              <input
                type="number"
                min={1}
                max={4}
                step={1}
                value={draft.height}
                disabled={disabled || draft.layer === "wall"}
                onChange={(event) =>
                  commit(
                    spatialPatch(
                      draft,
                      draft.width,
                      Math.max(
                        1,
                        Math.min(
                          4,
                          Math.round(Number(event.target.value) || 1),
                        ),
                      ),
                    ),
                  )
                }
              />
            </label>
          </div>
          <label className="pixel-tools-field pixel-tools-field--horizontal">
            <span>同时使用 / 人</span>
            <input
              type="number"
              min={1}
              max={4}
              step={1}
              value={draft.capacity ?? 1}
              disabled={disabled}
              onChange={(event) =>
                commit({
                  capacity: Math.max(
                    1,
                    Math.min(4, Math.round(Number(event.target.value) || 1)),
                  ),
                })
              }
            />
          </label>
          <FootprintEditor
            definition={draft}
            disabled={disabled}
            onChange={commit}
          />
        </>
      )}
      {page === "use-points" && (
        <FurnitureUsePointEditor
          definition={draft}
          avatars={avatars}
          spriteScale={spriteScale}
          disabled={disabled}
          initialDirection={placedDirection}
          onChange={commit}
        />
      )}
      {page === "lighting" && (
        <FurnitureLightingEditor
          definition={draft}
          disabled={disabled}
          onChange={commit}
        />
      )}
      {page === "actions" && (
        <>
          <div className="pixel-tools-subsection-heading">
            <h4>交互动作</h4>
            <IconButton
              icon={Plus}
              label="添加交互动作"
              disabled={disabled || draft.actions.length >= 8}
              onClick={() => {
                const id = crypto.randomUUID();
                setActionId(id);
                commit({
                  actions: [
                    ...draft.actions,
                    {
                      id,
                      label: `动作 ${draft.actions.length + 1}`,
                      kind: "status",
                      status: "正在使用",
                    },
                  ],
                });
              }}
            />
          </div>
          <fieldset
            className="pixel-tools-menu-selector"
            aria-label="家具菜单项"
          >
            {draft.actions.map((action, index) => (
              <button
                type="button"
                key={action.id}
                aria-label={`编辑菜单项 ${index + 1} ${action.label}`}
                aria-pressed={selectedAction?.id === action.id}
                onClick={() => setActionId(action.id)}
              >
                <strong>
                  {index + 1}. {action.label}
                </strong>
                <span>
                  {action.characterAction
                    ? ACTOR_ACTION_LABELS[action.characterAction]
                    : "无人物动作"}{" "}
                  ·{" "}
                  {DIRECTIONS.find(
                    (direction) =>
                      direction.value === action.characterDirection,
                  )?.label ?? "自动"}
                </span>
                <small>{action.animation ? "家具动画" : "家具静态"}</small>
              </button>
            ))}
          </fieldset>
          <div className="pixel-tools-action-list">
            {draft.actions.length === 0 && (
              <div className="pixel-tools-empty-label">无交互动作</div>
            )}
            {draft.actions
              .filter((action) => action.id === selectedAction?.id)
              .map((action) => {
                const index = draft.actions.indexOf(action);
                return (
                  <div className="pixel-tools-action-item" key={action.id}>
                    <div className="pixel-tools-action-top">
                      <input
                        aria-label={`动作 ${index + 1} 名称`}
                        value={action.label}
                        maxLength={32}
                        disabled={disabled}
                        onChange={(event) =>
                          updateAction(index, { label: event.target.value })
                        }
                        onBlur={() => commit()}
                      />
                      <IconButton
                        icon={Trash2}
                        label={`删除动作 ${index + 1}`}
                        disabled={disabled}
                        onClick={() =>
                          commit({
                            actions: draft.actions.filter(
                              (_, current) => current !== index,
                            ),
                          })
                        }
                      />
                    </div>
                    <label className="pixel-tools-field pixel-tools-field--horizontal">
                      <span>效果</span>
                      <select
                        aria-label={`动作 ${index + 1} 效果`}
                        value={action.kind}
                        disabled={disabled}
                        onChange={(event) => {
                          const kind = event.target.value as ActionKind;
                          updateAction(
                            index,
                            {
                              kind,
                              status:
                                kind === "status"
                                  ? action.status || "正在使用"
                                  : undefined,
                              module:
                                kind === "module" ? action.module : undefined,
                              moduleKind:
                                kind === "module"
                                  ? action.moduleKind
                                  : undefined,
                            },
                            true,
                          );
                        }}
                      >
                        {Object.entries(ACTION_LABELS).map(([value, label]) => (
                          <option value={value} key={value}>
                            {label}
                          </option>
                        ))}
                      </select>
                    </label>
                    {action.kind === "status" && (
                      <input
                        aria-label={`动作 ${index + 1} 状态`}
                        placeholder="当前动作"
                        value={action.status ?? ""}
                        maxLength={80}
                        disabled={disabled}
                        onChange={(event) =>
                          updateAction(index, { status: event.target.value })
                        }
                        onBlur={() => commit()}
                      />
                    )}
                    {action.kind === "module" && (
                      <select
                        aria-label={`动作 ${index + 1} 软件入口`}
                        value={
                          action.module
                            ? `${action.moduleKind ?? "module"}:${action.module}`
                            : ""
                        }
                        disabled={disabled}
                        onChange={(event) => {
                          const selected = availableShortcuts.find(
                            (target) =>
                              `${target.kind}:${target.id}` ===
                              event.target.value,
                          );
                          updateAction(
                            index,
                            {
                              module: selected?.id,
                              moduleKind: selected?.kind,
                            },
                            true,
                          );
                        }}
                      >
                        <option value="">未绑定</option>
                        {action.module &&
                          !availableShortcuts.some(
                            (target) =>
                              target.id === action.module &&
                              target.kind === (action.moduleKind ?? "module"),
                          ) && (
                            <option
                              value={`${action.moduleKind ?? "module"}:${action.module}`}
                              disabled
                            >
                              {action.module}（暂不可用）
                            </option>
                          )}
                        {availableShortcuts.map((target) => (
                          <option
                            key={`${target.kind}:${target.id}`}
                            value={`${target.kind}:${target.id}`}
                          >
                            {target.label}
                          </option>
                        ))}
                      </select>
                    )}
                    <label className="pixel-tools-field pixel-tools-field--horizontal">
                      <span>人物动作</span>
                      <select
                        aria-label={`动作 ${index + 1} 人物动作`}
                        value={action.characterAction ?? ""}
                        disabled={disabled}
                        onChange={(event) =>
                          updateAction(
                            index,
                            {
                              pose: undefined,
                              characterAction: event.target.value
                                ? (event.target.value as ActorActionId)
                                : undefined,
                            },
                            true,
                          )
                        }
                      >
                        <option value="">无人物动作</option>
                        {ACTOR_ACTIONS.map((value) => (
                          <option key={value} value={value}>
                            {ACTOR_ACTION_LABELS[value]}
                          </option>
                        ))}
                      </select>
                    </label>
                    <label className="pixel-tools-field pixel-tools-field--horizontal">
                      <span>人物朝向</span>
                      <select
                        aria-label={`动作 ${index + 1} 人物朝向`}
                        value={action.characterDirection ?? "auto"}
                        disabled={disabled}
                        onChange={(event) =>
                          updateAction(
                            index,
                            {
                              characterDirection: event.target.value as
                                | Direction
                                | "auto",
                            },
                            true,
                          )
                        }
                      >
                        <option value="auto">自动适配</option>
                        {DIRECTIONS.map((direction) => (
                          <option key={direction.value} value={direction.value}>
                            {direction.label}
                          </option>
                        ))}
                      </select>
                    </label>
                    <label className="pixel-tools-field pixel-tools-field--horizontal">
                      <span>作用点</span>
                      <select
                        aria-label={`动作 ${index + 1} 作用点范围`}
                        value={
                          action.usePointIds === undefined
                            ? "default"
                            : "selected"
                        }
                        disabled={disabled}
                        onChange={(event) =>
                          updateAction(
                            index,
                            {
                              usePointIds:
                                event.target.value === "default"
                                  ? undefined
                                  : [
                                      ...(action.usePointIds ??
                                        draft.usePoints?.map(
                                          (point) => point.id,
                                        ) ??
                                        []),
                                    ],
                            },
                            true,
                          )
                        }
                      >
                        <option value="default">
                          {["sit", "lie", "work-seated"].includes(
                            action.characterAction ?? "",
                          )
                            ? "全部作用点"
                            : "不绑定作用点"}
                        </option>
                        <option value="selected">指定作用点</option>
                      </select>
                    </label>
                    {action.usePointIds !== undefined && (
                      <fieldset
                        className="pixel-tools-action-use-points"
                        aria-label={`动作 ${index + 1} 作用点`}
                      >
                        {!draft.usePoints?.length && (
                          <span className="pixel-tools-empty-label">
                            暂无作用点
                          </span>
                        )}
                        {draft.usePoints?.map((point) => (
                          <label key={point.id}>
                            <input
                              type="checkbox"
                              aria-label={`动作 ${index + 1} 绑定 ${point.label}`}
                              checked={action.usePointIds!.includes(point.id)}
                              disabled={disabled}
                              onChange={(event) =>
                                updateAction(
                                  index,
                                  {
                                    usePointIds: event.target.checked
                                      ? [...action.usePointIds!, point.id]
                                      : action.usePointIds!.filter(
                                          (id) => id !== point.id,
                                        ),
                                  },
                                  true,
                                )
                              }
                            />
                            <span>{point.label}</span>
                          </label>
                        ))}
                      </fieldset>
                    )}
                    <Toggle
                      label="家具显示在人物上方"
                      checked={Boolean(action.furnitureInFront)}
                      disabled={disabled}
                      onChange={(furnitureInFront) =>
                        updateAction(index, { furnitureInFront }, true)
                      }
                    />
                  </div>
                );
              })}
          </div>
          {selectedAction && (
            <div className="pixel-tools-action-clip-section">
              <div className="pixel-tools-subsection-heading">
                <h4>{selectedAction.label} · 家具形态</h4>
              </div>
              <Toggle
                label="切换家具形态"
                checked={Boolean(selectedAction.animation)}
                disabled={disabled}
                onChange={(enabled) =>
                  updateAction(
                    selectedActionIndex,
                    { animation: enabled ? emptyClip() : undefined },
                    true,
                  )
                }
              />
              {selectedAction.animation && (
                <ClipEditor
                  key={selectedAction.id}
                  clip={selectedAction.animation}
                  direction={animationDirection}
                  fallback={
                    furnitureStaticVisual(draft, animationDirection).image
                  }
                  label={selectedAction.label}
                  disabled={disabled}
                  animations={animations}
                  onDirection={setAnimationDirection}
                  onChange={(animation) =>
                    updateAction(selectedActionIndex, { animation }, true)
                  }
                  onPaint={(direction, index) =>
                    onFramePaint(selectedAction.id, direction, index)
                  }
                  onImport={(direction) =>
                    onFrameImport(selectedAction.id, direction)
                  }
                />
              )}
            </div>
          )}
        </>
      )}
    </div>
  );
}

function AvatarEditor({
  avatar,
  character,
  props,
  loading,
  onImport,
}: {
  avatar: Avatar;
  character?: CharacterDefinition | undefined;
  props: RoomToolsProps;
  loading: boolean;
  onImport: () => void;
}) {
  const assets = useSceneAssets();
  const [name, setName] = useState(avatar.name);
  const [direction, setDirection] = useState<Direction>("down");
  const [action, setAction] = useState<ActorActionId>("idle");
  const [playing, setPlaying] = useState(false);
  const [exporting, setExporting] = useState(false);
  const exportInFlight = useRef(false);
  const actorStatus =
    props.actors.find((actor) => actor.id === props.viewerId)?.status ?? "";
  const [status, setStatus] = useState(actorStatus);
  useEffect(() => {
    setName(avatar.name);
  }, [avatar.name]);
  // biome-ignore lint/correctness/useExhaustiveDependencies: Switching the edited member resets an unsaved status even when the current status text matches.
  useEffect(() => {
    setStatus(actorStatus);
  }, [actorStatus, props.viewerId]);
  // biome-ignore lint/correctness/useExhaustiveDependencies: Appearance, action and direction changes deliberately stop animation preview.
  useEffect(() => {
    setPlaying(false);
  }, [avatar.characterId, character?.id, action, direction]);
  const editable = avatar.id === props.viewerId;
  const library = getCharacterLibrary(props.document);
  const selected =
    character ??
    library.find((character) => character.id === avatar.characterId);
  const reviewedAvatar = useMemo(
    () => (selected ? applyCharacter(avatar, selected) : avatar),
    [avatar, selected],
  );
  const storedAvatar =
    props.document.avatars.find((item) => item.id === avatar.id) ?? avatar;
  const clip = useMemo(
    () => avatarAnimationClip(reviewedAvatar, action, direction),
    [reviewedAvatar, action, direction],
  );
  const frames = clipFrames(clip, direction);
  const animations =
    !props.paused &&
    props.document.settings.animations &&
    !props.document.settings.weakNetwork;
  const frame = useClipFrame(clip, direction, {
    enabled: playing && animations,
    restartKey: `${selected?.id ?? avatar.characterId}:${action}:${direction}`,
    cycleDurationMs: action === "walk" ? WALK_ANIMATION_CYCLE_MS : undefined,
  });
  const imported = Boolean(
    selected && !BUILTIN_CHARACTER_IDS.includes(selected.id),
  );

  async function exportCharacter() {
    if (!selected || exportInFlight.current) return;
    exportInFlight.current = true;
    setExporting(true);
    try {
      const portable = await exportSceneCharacterPackage({ ...selected, contactPoints: reviewedAvatar.contactPoints }, assets);
      assets?.signal.throwIfAborted();
      const url = URL.createObjectURL(
        new Blob([portable], {
          type: "application/json",
        }),
      );
      const link = document.createElement("a");
      link.href = url;
      link.download = `pixel-character-${selected.id}.json`;
      link.click();
      window.setTimeout(() => URL.revokeObjectURL(url), 0);
    } catch (error) {
      props.onNotice(error instanceof Error ? error.message : "角色无法导出。");
    } finally {
      exportInFlight.current = false;
      setExporting(false);
    }
  }

  return (
    <div className="pixel-tools-avatar-editor">
      <label className="pixel-tools-field">
        <span>名字</span>
        <input
          aria-label="人物名字"
          value={name}
          disabled={!editable}
          maxLength={24}
          onChange={(event) => setName(event.target.value)}
          onBlur={() => {
            const next = name.trim().slice(0, 24);
            if (editable && next && next !== avatar.name)
              props.onAvatar({ ...storedAvatar, name: next });
            else setName(avatar.name);
          }}
          onKeyDown={(event) => {
            if (event.key === "Enter") event.currentTarget.blur();
          }}
        />
      </label>
      <label className="pixel-tools-field pixel-tools-field--horizontal">
        <span>标识颜色</span>
        <input
          aria-label="人物标识颜色"
          type="color"
          value={avatar.accent}
          disabled={!editable}
          onChange={(event) =>
            props.onAvatar({ ...storedAvatar, accent: event.target.value })
          }
        />
      </label>
      <div className="pixel-tools-subsection-heading">
        <h4>{selected?.name ?? "当前形象"}</h4>
        <div className="pixel-tools-icon-pair">
          <StandardGuidanceHelpButton
            className="pixel-tools-icon-button"
            guideId="yichen.framework.operating_guide"
            purpose="pixel_character"
            title="角色制作指南"
          />
          <IconButton
            icon={Upload}
            label="导入角色"
            disabled={!editable || loading}
            onClick={onImport}
          />
          <IconButton
            icon={Download}
            label="导出选中角色"
            disabled={
              !selected ||
              (!imported && !getBuiltinCharacterPackageHref(selected.id)) ||
              loading || exporting
            }
            onClick={exportCharacter}
          />
          <IconButton
            icon={Trash2}
            label="删除选中角色"
            disabled={!editable || !imported || loading}
            onClick={() => {
              if (
                selected &&
                window.confirm(
                  `删除角色「${selected.name}」？使用这个角色的成员将恢复基础形象。`,
                )
              )
                props.onCharacters(
                  (props.document.characters ?? []).filter(
                    (character) => character.id !== selected.id,
                  ),
                );
            }}
          />
        </div>
      </div>
      {selected && (
        <button
          type="button"
          className="pixel-tools-button pixel-tools-button--primary pixel-tools-equip-character"
          disabled={
            !editable || loading || storedAvatar.characterId === selected.id
          }
          onClick={() =>
            props.onAvatar(selectCharacter(storedAvatar, selected.id))
          }
        >
          <Check size={16} />
          {storedAvatar.characterId === selected.id ? "正在使用" : "使用此角色"}
        </button>
      )}
      <div className="pixel-tools-subsection-heading">
        <h4>动作预览</h4>
      </div>
      <label className="pixel-tools-field">
        <span>标准动作</span>
        <select
          aria-label="人物标准动作"
          value={action}
          onChange={(event) => setAction(event.target.value as ActorActionId)}
        >
          {ACTOR_ACTIONS.map((value) => (
            <option key={value} value={value}>
              {ACTOR_ACTION_LABELS[value]}
            </option>
          ))}
        </select>
      </label>
      <DirectionPicker
        label="人物预览朝向"
        value={direction}
        onChange={setDirection}
      />
      <div
        className="pixel-tools-character-preview"
        data-character-id={selected?.id}
        data-action={action}
        data-direction={direction}
        data-preview-frame={frame.index}
        data-frame-count={frames.length}
      >
        <SpriteAvatar
          avatar={reviewedAvatar}
          size={96}
          direction={direction}
          image={frame.image}
        />
        <div>
          <strong>{selected?.name ?? "当前旧版形象"}</strong>
          <span>
            {frames.length === 0
              ? "静态"
              : frames.length === 1
                ? "固定形态"
                : `${frames.length} 帧`}
          </span>
        </div>
        <IconButton
          icon={playing ? Pause : Play}
          label={playing ? "暂停人物预览" : "播放人物预览"}
          disabled={frames.length < 2 || !animations}
          onClick={() => setPlaying((value) => !value)}
        />
      </div>
      <CharacterContactEditor
        avatar={reviewedAvatar}
        action={action}
        direction={direction}
        disabled={
          !editable ||
          loading ||
          Boolean(
            selected && !imported && storedAvatar.characterId !== selected.id,
          )
        }
        onChange={(contactPoints) => {
          if (!editable) return;
          if (selected && imported)
            props.onCharacters(
              (props.document.characters ?? []).map((item) =>
                item.id === selected.id ? { ...item, contactPoints } : item,
              ),
            );
          else if (!selected || storedAvatar.characterId === selected.id)
            props.onAvatar({ ...storedAvatar, contactPoints });
        }}
      />
      {editable && (
        <label className="pixel-tools-field pixel-tools-status-field">
          <span>当前动作</span>
          <div className="pixel-tools-input-action">
            <input
              value={status}
              maxLength={80}
              placeholder="正在发呆"
              onChange={(event) => setStatus(event.target.value)}
              onKeyDown={(event) => {
                if (event.key === "Enter") props.onStatus(status.trim());
              }}
            />
            <IconButton
              icon={Check}
              label="设置当前动作"
              onClick={() => props.onStatus(status.trim())}
            />
          </div>
        </label>
      )}
    </div>
  );
}

function NewMapDialog({
  onClose,
  onCreate,
}: {
  onClose: () => void;
  onCreate: (name: string, outdoor: boolean) => void;
}) {
  const [name, setName] = useState("我的小屋");
  const [outdoor, setOutdoor] = useState(false);
  const inputRef = useRef<HTMLInputElement>(null);
  useEffect(() => {
    inputRef.current?.select();
  }, []);
  return (
    <div
      className="pixel-tools-modal-backdrop"
      onPointerDown={(event) => {
        if (event.target === event.currentTarget) onClose();
      }}
    >
      <form
        className="pixel-tools-map-dialog"
        role="dialog"
        aria-modal="true"
        aria-label="新建空间"
        onKeyDown={(event) => {
          if (event.key === "Escape") onClose();
        }}
        onSubmit={(event) => {
          event.preventDefault();
          if (name.trim()) onCreate(name.trim().slice(0, 32), outdoor);
        }}
      >
        <header>
          <h2>新建空间</h2>
          <IconButton icon={X} label="关闭新建空间" onClick={onClose} />
        </header>
        <label className="pixel-tools-field">
          <span>地图名称</span>
          <input
            ref={inputRef}
            value={name}
            maxLength={32}
            onChange={(event) => setName(event.target.value)}
          />
        </label>
        <fieldset className="pixel-tools-map-kind">
          <legend>场景</legend>
          <label>
            <input
              type="radio"
              name="map-kind"
              checked={!outdoor}
              onChange={() => {
                setOutdoor(false);
                setName((current) =>
                  current === "我的庭院" ? "我的小屋" : current,
                );
              }}
            />
            <span>室内</span>
          </label>
          <label>
            <input
              type="radio"
              name="map-kind"
              checked={outdoor}
              onChange={() => {
                setOutdoor(true);
                setName((current) =>
                  current === "我的小屋" ? "我的庭院" : current,
                );
              }}
            />
            <span>室外</span>
          </label>
        </fieldset>
        <footer>
          <button
            type="button"
            className="pixel-tools-button"
            onClick={onClose}
          >
            取消
          </button>
          <button
            type="submit"
            className="pixel-tools-button pixel-tools-button--primary"
            disabled={!name.trim()}
          >
            <Plus size={15} />
            创建空间
          </button>
        </footer>
      </form>
    </div>
  );
}

type DefinitionTarget = {
  definition: FurnitureDefinition;
  instanceId: string | null;
};
type PainterTarget = (
  | { kind: "new" }
  | ({ kind: "furniture"; direction: Direction } & DefinitionTarget)
  | ({
      kind: "frame";
      actionId: string;
      direction: Direction;
      index: number | null;
    } & DefinitionTarget)
  | { kind: "tile"; tile: TileKind }
) & { initialImage?: string | undefined };
type DetailTarget =
  | { kind: "furniture"; instanceId: string | null }
  | { kind: "terrain"; tile: TileKind }
  | { kind: "character"; characterId?: string | undefined }
  | { kind: "map" };

export function PortalEditor({
  portal,
  sourceMapId,
  document,
  disabled,
  onChange,
  onConnect,
  editableMapIds,
  onDelete,
  onNotice,
}: {
  portal: Portal;
  sourceMapId?: string | undefined;
  document: SceneDocument;
  disabled: boolean;
  onChange: (portal: Portal) => void;
  onConnect?: RoomToolsProps["onConnectPortal"];
  editableMapIds?: RoomToolsProps["editableMapIds"];
  onDelete?: (() => void) | undefined;
  onNotice: (text: string) => void;
}) {
  const x = portal.arrival.x,
    y = portal.arrival.y;
  const [coordinates, setCoordinates] = useState({
    x: String(x),
    y: String(y),
  });
  const [paired, setPaired] = useState(Boolean(portal.pairedPortalId));
  useEffect(() => {
    setPaired(Boolean(portal.pairedPortalId));
  }, [portal.pairedPortalId]);
  useEffect(() => {
    setCoordinates({ x: String(x), y: String(y) });
  }, [x, y]);
  const target = document.maps.find((map) => map.id === portal.targetMapId);
  const canPair = Boolean(
    onConnect && target && editableMapIds?.includes(target.id),
  );
  const pairTargets =
    target?.portals.filter(
      (item) => target.id !== sourceMapId || item.id !== portal.id,
    ) ?? [];
  function update(next: Portal) {
    if (onConnect) onConnect(next, next.pairedPortalId);
    else onChange(next);
  }
  function commit() {
    const next = { x: Number(coordinates.x), y: Number(coordinates.y) };
    if (
      !target ||
      !coordinates.x.trim() ||
      !coordinates.y.trim() ||
      !Number.isInteger(next.x) ||
      !Number.isInteger(next.y) ||
      !walkable(document, target, next) ||
      target.portals.some((item) => item.x === next.x && item.y === next.y)
    ) {
      setCoordinates({ x: String(x), y: String(y) });
      onNotice("到达点必须是目标地图中可行走、没有入口的格子。");
      return;
    }
    if (next.x !== x || next.y !== y) update({ ...portal, arrival: next });
  }
  return (
    <div className="pixel-tools-portal-editor">
      <div className="pixel-tools-subsection-heading">
        <h4>{portal.name}</h4>
        <IconButton
          icon={Trash2}
          label="删除入口"
          disabled={disabled || !onDelete}
          onClick={() => onDelete?.()}
        />
      </div>
      <label className="pixel-tools-field">
        <span>目标地图</span>
        <select
          aria-label={`${portal.name}目标地图`}
          value={portal.targetMapId}
          disabled={disabled}
          onChange={(event) => {
            const map = document.maps.find(
              (item) => item.id === event.target.value,
            );
            const arrival = map && arrivalFor(document, map);
            if (!map || !arrival) {
              onNotice("目标地图没有可用的到达点。");
              return;
            }
            setCoordinates({ x: String(arrival.x), y: String(arrival.y) });
            const { pairedPortalId: _paired, ...single } = portal;
            setPaired(false);
            update({
              ...single,
              targetMapId: map.id,
              arrival,
              name: map.name,
            });
          }}
        >
          {document.maps.map((map) => (
            <option key={map.id} value={map.id}>
              {map.name}
            </option>
          ))}
        </select>
      </label>
      <fieldset className="pixel-tools-map-kind">
        <legend>连接方式</legend>
        <label>
          <input
            type="radio"
            name={`connection-${portal.id}`}
            checked={!paired}
            disabled={disabled}
            onChange={() => {
              setPaired(false);
              const { pairedPortalId: _paired, ...single } = portal;
              update(single);
            }}
          />
          <span>单向入口</span>
        </label>
        <label>
          <input
            type="radio"
            name={`connection-${portal.id}`}
            checked={paired}
            disabled={disabled || !canPair || pairTargets.length === 0}
            onChange={() => setPaired(true)}
          />
          <span>双向配对</span>
        </label>
      </fieldset>
      {paired && (
        <label className="pixel-tools-field">
          <span>目标入口</span>
          <select
            aria-label={`${portal.name}配对入口`}
            value={portal.pairedPortalId ?? ""}
            disabled={disabled || !canPair}
            onChange={(event) => {
              const { pairedPortalId: _paired, ...single } = portal;
              const id = event.target.value;
              if (id && !pairTargets.some((item) => item.id === id)) return;
              onConnect?.(single, id || undefined);
            }}
          >
            <option value="">未配对</option>
            {pairTargets.map((item) => (
              <option key={item.id} value={item.id}>
                {item.name} ({item.x}, {item.y})
              </option>
            ))}
          </select>
        </label>
      )}
      <div className="pixel-tools-field-pair">
        {(["x", "y"] as const).map((axis) => (
          <label className="pixel-tools-field" key={axis}>
            <span>{axis === "x" ? "到达列 X" : "到达行 Y"}</span>
            <input
              type="number"
              aria-label={`${portal.name}到达${axis === "x" ? "列" : "行"}`}
              min={0}
              max={((axis === "x" ? target?.width : target?.height) ?? 1) - 1}
              step={1}
              disabled={disabled}
              value={coordinates[axis]}
              onChange={(event) =>
                setCoordinates((current) => ({
                  ...current,
                  [axis]: event.target.value,
                }))
              }
              onBlur={commit}
              onKeyDown={(event) => {
                if (event.key === "Enter") event.currentTarget.blur();
              }}
            />
          </label>
        ))}
      </div>
    </div>
  );
}

function MapEditor({
  props,
  disabled,
  onNewMap,
}: {
  props: RoomToolsProps;
  disabled: boolean;
  onNewMap: () => void;
}) {
  const { map } = props;
  const [name, setName] = useState(map.name);
  useEffect(() => {
    setName(map.name);
  }, [map.name]);
  const readonly = disabled || !props.onMap;
  function update(next: RoomMap) {
    props.onMap?.(next);
  }
  return (
    <div className="pixel-tools-terrain-detail">
      <div className="pixel-tools-map-summary">
        <span>
          {map.width} × {map.height} 格
        </span>
        <span>{map.outdoor ? "室外" : "室内"}</span>
      </div>
      <label className="pixel-tools-field">
        <span>地图名称</span>
        <input
          aria-label="地图名称"
          maxLength={32}
          disabled={readonly}
          value={name}
          onChange={(event) => setName(event.target.value)}
          onBlur={() => {
            const next = name.trim();
            if (next && next !== map.name) update({ ...map, name: next });
            else setName(map.name);
          }}
          onKeyDown={(event) => {
            if (event.key === "Enter") event.currentTarget.blur();
          }}
        />
      </label>
      <Toggle
        label="室外场景"
        checked={map.outdoor}
        disabled={readonly}
        onChange={(outdoor) => update({ ...map, outdoor })}
      />
      <div className="pixel-tools-portal-list">
        {map.portals.map((portal) => (
          <PortalEditor
            key={portal.id}
            portal={portal}
            sourceMapId={map.id}
            document={props.document}
            disabled={readonly}
            editableMapIds={props.editableMapIds}
            onConnect={props.onConnectPortal}
            onChange={(next) =>
              update({
                ...map,
                portals: map.portals.map((item) =>
                  item.id === next.id ? next : item,
                ),
              })
            }
            onDelete={() =>
              update({
                ...map,
                portals: map.portals.filter((item) => item.id !== portal.id),
              })
            }
            onNotice={props.onNotice}
          />
        ))}
      </div>
      <button
        type="button"
        className="pixel-tools-button"
        disabled={disabled || props.canCreateMap === false}
        onClick={onNewMap}
      >
        <FolderPlus size={15} />
        新建空间
      </button>
    </div>
  );
}

function ToolsPage(props: RoomToolsProps) {
  const assets = useSceneAssets();
  const [section, setSection] = useState<
    "terrain" | "furniture" | "avatar" | "lighting"
  >("furniture");
  const [avatarId, setAvatarId] = useState<ActorId>(props.viewerId);
  const [painter, setPainter] = useState<PainterTarget | null>(null);
  const [newMap, setNewMap] = useState(false);
  const [detail, setDetail] = useState<DetailTarget | null>(null);
  const [loading, setLoading] = useState(false);
  const imageRef = useRef<HTMLInputElement>(null);
  const frameRef = useRef<HTMLInputElement>(null);
  const characterFileRef = useRef<HTMLInputElement>(null);
  const importTarget = useRef<PainterTarget>({ kind: "new" });
  const mounted = useRef(true);
  const contextKey = `${props.viewerId}:${props.map.id}`;
  const latestContext = useRef(contextKey);
  latestContext.current = contextKey;
  const latestProps = useRef(props);
  latestProps.current = props;
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);
  useEffect(() => {
    setAvatarId(props.viewerId);
  }, [props.viewerId]);
  // biome-ignore lint/correctness/useExhaustiveDependencies: Changing room or viewer closes editors belonging to the previous editing scope.
  useEffect(() => {
    setPainter(null);
    setNewMap(false);
    setDetail(null);
  }, [props.viewerId, props.map.id]);
  const avatars = useMemo(
    () =>
      characterAvatars({
        avatars: props.document.avatars,
        characters: props.document.characters,
      }),
    [props.document.avatars, props.document.characters],
  );
  const canEdit =
    props.canEdit ??
    (props.map.ownerId === props.viewerId ||
      (props.map.ownerId === "public" && props.admin));
  const editAllowed = canEdit && props.editor.enabled;
  const definition =
    props.document.definitions.find(
      (item) =>
        item.id === (props.selected?.definitionId ?? props.editor.definitionId),
    ) ?? props.document.definitions[0];
  const avatar =
    avatars.find((item) => item.id === avatarId) ??
    avatars.find((item) => item.id === props.viewerId)!;
  const characters = useMemo(
    () => getCharacterLibrary({ characters: props.document.characters }),
    [props.document.characters],
  );
  const [characterId, setCharacterId] = useState<string | undefined>(
    avatar?.characterId,
  );
  // biome-ignore lint/correctness/useExhaustiveDependencies: Only viewer changes reset the catalog selection; choosing another library entry must remain independent of avatar updates.
  useEffect(() => {
    setCharacterId(
      props.document.avatars.find((item) => item.id === props.viewerId)
        ?.characterId,
    );
  }, [props.viewerId]);
  useEffect(() => {
    if (!characters.some((item) => item.id === characterId))
      setCharacterId(avatar?.characterId);
  }, [characters, characterId, avatar?.characterId]);
  const selectedTile =
    TILES.find((tile) => tile.kind === props.editor.tile) ?? TILES[0]!;
  const selectedTileImage = props.document.tileImages?.[selectedTile.kind];
  const terrainItems = useMemo(
    () => TILES.map((tile) => ({ ...tile, id: tile.kind, name: tile.label })),
    [],
  );
  const detailInstance =
    detail?.kind === "furniture" && detail.instanceId
      ? props.map.furniture.find((item) => item.id === detail.instanceId)
      : undefined;
  const detailDefinition =
    detail?.kind === "furniture"
      ? detail.instanceId
        ? props.document.definitions.find(
            (item) => item.id === detailInstance?.definitionId,
          )
        : definition
      : undefined;
  function collection(kind: LibraryKind) {
    return getLibraryCollection(props.document.library, props.viewerId, kind);
  }
  function changeCollection(kind: LibraryKind, value: LibraryCollection) {
    const current = latestProps.current;
    current.onLibrary(
      withLibraryCollection(
        current.document.library,
        current.viewerId,
        kind,
        value,
      ),
    );
  }

  function openImport(target: PainterTarget) {
    if (!editAllowed) return;
    importTarget.current = target;
    imageRef.current?.click();
  }

  function currentDefinition(
    target: DefinitionTarget,
  ): FurnitureDefinition | undefined {
    const current = latestProps.current;
    if (target.instanceId) {
      if (current.selected?.id !== target.instanceId) return undefined;
      const instance = current.map.furniture.find(
        (item) => item.id === target.instanceId,
      );
      return current.document.definitions.find(
        (item) => item.id === instance?.definitionId,
      );
    }
    if (
      current.selected ||
      current.editor.definitionId !== target.definition.id
    )
      return undefined;
    return current.document.definitions.find(
      (item) => item.id === target.definition.id,
    );
  }

  async function openPainter(target: PainterTarget) {
    if (!editAllowed) return;
    if (!props.adoptImage) {
      props.onNotice("当前工作区暂未提供绘图素材保存入口。");
      return;
    }
    let image: string | undefined;
    if (target.kind === "furniture")
      image = furnitureStaticVisual(target.definition, target.direction).image;
    else if (target.kind === "frame")
      image =
        target.index === null
          ? undefined
          : clipFrames(
              target.definition.actions.find(
                (action) => action.id === target.actionId,
              )?.animation,
              target.direction,
            )[target.index];
    else if (target.kind === "tile")
      image = latestProps.current.document.tileImages?.[target.tile];
    if (!image) {
      setPainter(target);
      return;
    }
    setLoading(true);
    try {
      const bitmap = await resolveFrameSprite(
        image,
        "furniture",
        undefined,
        "down",
        false,
        assets,
      );
      if (mounted.current && latestContext.current === contextKey)
        setPainter({ ...target, initialImage: bitmap.src });
    } catch (error) {
      if (mounted.current)
        props.onNotice(
          error instanceof Error ? error.message : "图片无法载入画板。",
        );
    } finally {
      if (mounted.current) setLoading(false);
    }
  }

  function applyImage(target: PainterTarget, image: string) {
    const current = latestProps.current;
    const mayEdit =
      current.editor.enabled &&
      (current.canEdit ??
        (current.map.ownerId === current.viewerId ||
          (current.map.ownerId === "public" && current.admin)));
    if (mayEdit && target.kind === "tile") {
      current.onTileImage(target.tile, image);
    } else if (mayEdit && target.kind === "new") {
      const next = definitionWithImage(image);
      current.onDefinition(next);
      current.onEditor({
        mode: "place",
        definitionId: next.id,
        selectedId: null,
      });
      setSection("furniture");
    } else if (mayEdit && target.kind === "furniture") {
      const definition = currentDefinition(target);
      if (definition)
        current.onDefinition(
          withFurnitureStaticImage(definition, target.direction, image),
        );
    } else if (mayEdit && target.kind === "frame") {
      const definition = currentDefinition(target);
      const action = definition?.actions.find(
        (item) => item.id === target.actionId,
      );
      if (!definition || !action?.animation) return;
      const frames = clipFrames(action.animation, target.direction).slice();
      if (target.index === null) {
        if (frames.length >= 10) return;
        frames.push(image);
      } else {
        if (target.index >= frames.length) return;
        frames[target.index] = image;
      }
      current.onDefinition({
        ...definition,
        actions: definition.actions.map((item) =>
          item.id === action.id
            ? {
                ...item,
                animation: withDirectionFrames(
                  action.animation!,
                  target.direction,
                  frames,
                ),
              }
            : item,
        ),
      });
    }
  }

  async function importImage(event: ChangeEvent<HTMLInputElement>) {
    const file = event.target.files?.[0];
    event.target.value = "";
    if (!file) return;
    const target = importTarget.current;
    setLoading(true);
    try {
      if (!props.importImage)
        throw new Error("当前工作区暂未提供素材导入入口。");
      const image = await props.importImage(file);
      if (mounted.current && latestContext.current === contextKey)
        applyImage(target, image);
    } catch (error) {
      if (mounted.current)
        props.onNotice(error instanceof Error ? error.message : "导入失败。");
    } finally {
      if (mounted.current) setLoading(false);
    }
  }

  async function importFrames(event: ChangeEvent<HTMLInputElement>) {
    const files = Array.from(event.target.files ?? []);
    event.target.value = "";
    const target = importTarget.current;
    if (!files.length || target.kind !== "frame") return;
    const initialClip = currentDefinition(target)?.actions.find(
      (action) => action.id === target.actionId,
    )?.animation;
    if (files.length + clipFrames(initialClip, target.direction).length > 10) {
      props.onNotice("一个动作的每个朝向最多 10 帧。");
      return;
    }
    setLoading(true);
    try {
      const frames: string[] = [];
      if (!props.importImage)
        throw new Error("当前工作区暂未提供素材导入入口。");
      for (const file of files) frames.push(await props.importImage(file));
      if (mounted.current && latestContext.current === contextKey) {
        const current = latestProps.current;
        const mayEdit =
          current.editor.enabled &&
          (current.canEdit ??
            (current.map.ownerId === current.viewerId ||
              (current.map.ownerId === "public" && current.admin)));
        const definition = currentDefinition(target);
        const action = definition?.actions.find(
          (item) => item.id === target.actionId,
        );
        if (!mayEdit || !definition || !action?.animation) return;
        const previous = clipFrames(action.animation, target.direction);
        if (previous.length + frames.length > 10)
          throw new Error("一个动作的每个朝向最多 10 帧。");
        current.onDefinition({
          ...definition,
          actions: definition.actions.map((item) =>
            item.id === action.id
              ? {
                  ...item,
                  animation: withDirectionFrames(
                    action.animation!,
                    target.direction,
                    [...previous, ...frames],
                  ),
                }
              : item,
          ),
        });
      }
    } catch (error) {
      if (mounted.current)
        props.onNotice(
          error instanceof Error ? error.message : "动画帧导入失败。",
        );
    } finally {
      if (mounted.current) setLoading(false);
    }
  }

  async function importCharacter(event: ChangeEvent<HTMLInputElement>) {
    const file = event.target.files?.[0];
    event.target.value = "";
    if (!file || loading) return;
    setLoading(true);
    try {
      const imported = await importCharacterFile(file);
      if (!props.adoptImage)
        throw new Error("当前工作区暂未提供角色素材保存入口。");
      const character = await mapCharacterImages(imported, async (source) => {
        if (!mounted.current || latestContext.current !== contextKey)
          throw new Error("角色导入已取消。");
        const value = await props.adoptImage!(source);
        if (!value.startsWith("asset:"))
          throw new Error("角色素材未保存为稳定资产引用。");
        return value;
      });
      if (!mounted.current || latestContext.current !== contextKey) return;
      const current = latestProps.current;
      if (
        getCharacterLibrary(current.document).some(
          (item) => item.id === character.id,
        )
      )
        throw new Error("角色编号已存在，请使用不同编号。");
      if (
        await current.onCharacters([
          ...(current.document.characters ?? []),
          character,
        ])
      ) {
        if (!mounted.current || latestContext.current !== contextKey) return;
        setAvatarId(current.viewerId);
        setCharacterId(character.id);
        setDetail({ kind: "character", characterId: character.id });
        current.onNotice(`已导入「${character.name}」`);
      }
    } catch (error) {
      if (mounted.current)
        latestProps.current.onNotice(
          error instanceof Error ? error.message : "角色导入失败",
        );
    } finally {
      if (mounted.current) setLoading(false);
    }
  }

  return (
    <div className="pixel-tools-tools-page">
      <div className="pixel-tools-editor-header">
        <div>
          <strong>{props.map.name}</strong>
          <span>
            {props.map.ownerId === "public"
              ? "公共区域"
              : (props.document.avatars.find(
                  (item) => item.id === props.map.ownerId,
                )?.name ?? "个人房间")}
          </span>
        </div>
        <Toggle
          label="编辑模式"
          checked={props.editor.enabled}
          disabled={!canEdit}
          onChange={(enabled) => props.onEditor({ enabled, mode: "select" })}
        />
      </div>
      <div
        className="pixel-tools-editor-toolbar"
        role="toolbar"
        aria-label="地图编辑工具"
      >
        {(
          [
            ["select", "选择家具", MousePointer2],
            ["paint", "绘制地形", Paintbrush],
            ["erase", "擦除", Eraser],
            ["place", "放置家具", Sofa],
            ["door", "放置传送门", DoorOpen],
          ] as const
        ).map(([mode, label, Icon]) => (
          <IconButton
            key={mode}
            icon={Icon}
            label={label}
            pressed={props.editor.mode === mode}
            onClick={() => {
              props.onEditor({ mode });
              if (mode === "paint" || mode === "erase") setSection("terrain");
              if (mode === "place" || mode === "select")
                setSection("furniture");
            }}
          />
        ))}
        <select
          className="pixel-tools-editor-layer-select"
          aria-label="选择物件层"
          title="选择物件层"
          value={props.editor.pickLayer ?? "all"}
          disabled={!canEdit}
          onChange={(event) =>
            props.onEditor({
              pickLayer: event.target
                .value as RoomToolsProps["editor"]["pickLayer"],
            })
          }
        >
          <option value="all">全部物件</option>
          <option value="floor">地面装饰</option>
          <option value="object">落地家具</option>
          <option value="wall">墙上物件</option>
        </select>
        <span className="pixel-tools-toolbar-divider" />
        <IconButton
          icon={Undo2}
          label="撤销"
          disabled={!editAllowed || !props.canUndo}
          onClick={props.onUndo}
        />
        <IconButton
          icon={Redo2}
          label="重做"
          disabled={!editAllowed || !props.canRedo}
          onClick={props.onRedo}
        />
      </div>
      <div
        className="pixel-tools-tool-subtabs"
        role="tablist"
        aria-label="工具分类"
      >
        {(
          [
            ["terrain", "地形", MapIcon],
            ["furniture", "家具", Sofa],
            ["avatar", "人物", UserRound],
            ["lighting", "光影", Sun],
          ] as const
        ).map(([value, label, Icon]) => (
          <button
            type="button"
            role="tab"
            aria-selected={section === value}
            className={
              section === value
                ? "pixel-tools-subtab pixel-tools-subtab--active"
                : "pixel-tools-subtab"
            }
            key={value}
            onClick={() => setSection(value)}
          >
            <Icon size={15} />
            <span>{label}</span>
          </button>
        ))}
      </div>
      <div className="pixel-tools-tool-scroll" aria-busy={loading}>
        {section === "lighting" && <LightingPage props={props} />}
        {section === "terrain" && (
          <>
            <Section title="地块库">
              <LibraryBrowser
                key={`terrain:${props.viewerId}`}
                kind="terrain"
                items={terrainItems}
                collection={collection("terrain")}
                selectedId={props.editor.tile}
                busy={loading}
                onChange={(value) => changeCollection("terrain", value)}
                onNotice={props.onNotice}
                onSelect={(id) =>
                  props.onEditor({ mode: "paint", tile: id as TileKind })
                }
                onOpen={(id) => {
                  props.onEditor({ mode: "paint", tile: id as TileKind });
                  setDetail({ kind: "terrain", tile: id as TileKind });
                }}
                renderItem={(tile) => (
                  <span
                    className={`pixel-tools-tile-swatch${tile.pattern ? ` pixel-tools-tile-swatch--${tile.pattern}` : ""}`}
                    style={{ backgroundColor: tile.color }}
                  >
                    {props.document.tileImages?.[tile.kind] && (
                      <FrameImage
                        image={props.document.tileImages[tile.kind]!}
                      />
                    )}
                  </span>
                )}
              />
            </Section>
            <button
              type="button"
              className="pixel-tools-button pixel-tools-map-details-command"
              onClick={() => setDetail({ kind: "map" })}
            >
              <MapIcon size={15} />
              地图与入口
            </button>
          </>
        )}
        {section === "furniture" && (
          <>
            {props.selected && definition && (
              <div className="pixel-tools-selected-context">
                <SpriteThumb
                  {...furnitureStaticVisual(
                    definition,
                    props.selected.direction,
                  )}
                  name={definition.name}
                />
                <strong>{definition.name}</strong>
                <IconButton
                  icon={Settings2}
                  label="查看家具详情"
                  onClick={() =>
                    setDetail({
                      kind: "furniture",
                      instanceId: props.selected!.id,
                    })
                  }
                />
              </div>
            )}
            <Section title="家具库">
              <LibraryBrowser
                key={`furniture:${props.viewerId}`}
                kind="furniture"
                items={props.document.definitions}
                collection={collection("furniture")}
                selectedId={definition?.id}
                busy={loading}
                onChange={(value) => changeCollection("furniture", value)}
                onNotice={props.onNotice}
                onSelect={(id) =>
                  props.onEditor({
                    mode: "place",
                    definitionId: id,
                    selectedId: null,
                  })
                }
                onOpen={(id) => {
                  props.onEditor({
                    mode: "place",
                    definitionId: id,
                    selectedId: null,
                  });
                  setDetail({ kind: "furniture", instanceId: null });
                }}
                renderItem={(item) => (
                  <SpriteThumb
                    {...furnitureStaticVisual(item)}
                    name={item.name}
                  />
                )}
                commands={
                  <>
                    <IconButton
                      icon={ImagePlus}
                      label="导入家具"
                      disabled={!editAllowed || loading}
                      onClick={() => openImport({ kind: "new" })}
                    />
                    <IconButton
                      icon={Paintbrush}
                      label="绘制新家具"
                      disabled={!editAllowed || loading}
                      onClick={() => void openPainter({ kind: "new" })}
                    />
                  </>
                }
              />
            </Section>
          </>
        )}
        {section === "avatar" && avatar && (
          <>
            <Section title="房间成员">
              <div className="pixel-tools-member-list">
                {avatars.map((item) => (
                  <button
                    type="button"
                    key={item.id}
                    data-actor-id={item.id}
                    aria-pressed={avatarId === item.id}
                    title={item.name}
                    onClick={() => {
                      setAvatarId(item.id);
                      setCharacterId(item.characterId);
                    }}
                    onDoubleClick={() => {
                      setAvatarId(item.id);
                      setDetail({
                        kind: "character",
                        characterId: item.characterId,
                      });
                    }}
                  >
                    <SpriteAvatar avatar={item} size={32} />
                    <span>{item.name}</span>
                    {item.id === props.viewerId && (
                      <span className="pixel-tools-member-me">我</span>
                    )}
                  </button>
                ))}
              </div>
            </Section>
            <Section title="角色库">
              <LibraryBrowser
                key={`characters:${props.viewerId}`}
                kind="characters"
                items={characters}
                collection={collection("characters")}
                selectedId={characterId}
                busy={loading}
                onSelect={setCharacterId}
                onOpen={(id) => {
                  setCharacterId(id);
                  setDetail({ kind: "character", characterId: id });
                }}
                onChange={(value) => changeCollection("characters", value)}
                onNotice={props.onNotice}
                renderItem={(character) => (
                  <SpriteAvatar
                    avatar={applyCharacter(avatar, character)}
                    size={52}
                  />
                )}
                commands={
                  <IconButton
                    icon={Upload}
                    label="导入角色"
                    disabled={loading}
                    onClick={() => characterFileRef.current?.click()}
                  />
                }
              />
            </Section>
            <button
              type="button"
              className="pixel-tools-button pixel-tools-map-details-command"
              onClick={() => setDetail({ kind: "character", characterId })}
            >
              <UserRound size={15} />
              查看人物详情
            </button>
          </>
        )}
        <details className="pixel-tools-settings-section">
          <summary>
            <Settings2 size={16} />
            <span>显示设置</span>
            <ChevronDown size={14} />
          </summary>
          <div className="pixel-tools-settings-body">
            <Toggle
              label="播放动画"
              checked={props.document.settings.animations}
              onChange={(animations) =>
                props.onSettings({ ...props.document.settings, animations })
              }
            />
            <Toggle
              label="弱网 / 静态"
              checked={props.document.settings.weakNetwork}
              onChange={(weakNetwork) =>
                props.onSettings({ ...props.document.settings, weakNetwork })
              }
            />
            <label className="pixel-tools-field">
              <span>
                人物比例{" "}
                <output>
                  {Math.round(props.document.settings.spriteScale * 100)}%
                </output>
              </span>
              <input
                type="range"
                min={0.85}
                max={1.15}
                step={0.15}
                value={props.document.settings.spriteScale}
                onChange={(event) =>
                  props.onSettings({
                    ...props.document.settings,
                    spriteScale: Number(event.target.value),
                  })
                }
              />
            </label>
            <label className="pixel-tools-field">
              <span>
                地图缩放{" "}
                <output>
                  {Math.round(props.document.settings.zoom * 100)}%
                </output>
              </span>
              <input
                type="range"
                min={0.75}
                max={2}
                step={0.05}
                value={props.document.settings.zoom}
                onChange={(event) =>
                  props.onSettings({
                    ...props.document.settings,
                    zoom: Number(event.target.value),
                  })
                }
              />
            </label>
          </div>
        </details>
      </div>
      {props.editor.enabled && (
        <footer className="pixel-tools-editor-footer">
          <button
            type="button"
            className="pixel-tools-button"
            onClick={() => props.onEditor({ enabled: false, mode: "select" })}
          >
            退出编辑
          </button>
          <button
            type="button"
            className="pixel-tools-button pixel-tools-button--primary"
            disabled={!editAllowed}
            onClick={props.onPublish}
          >
            <Check size={15} />
            保存方案
          </button>
        </footer>
      )}
      {detail && (
        <DetailDialog
          title={
            detail.kind === "furniture"
              ? "家具详情"
              : detail.kind === "terrain"
                ? "地块详情"
                : detail.kind === "character"
                  ? "人物详情"
                  : "地图与入口"
          }
          onClose={() => setDetail(null)}
          suspended={Boolean(painter || newMap)}
        >
          {(detail.kind === "furniture" ||
            detail.kind === "terrain" ||
            detail.kind === "map") && (
            <div className="pixel-tools-detail-mode">
              {editAllowed ? "编辑中" : "只读"}
            </div>
          )}
          {detail.kind === "furniture" && detailDefinition && (
            <>
              {detailInstance && (
                <div className="pixel-tools-detail-instance">
                  <span>
                    {detailDefinition.name} · {detailInstance.x + 1},{" "}
                    {detailInstance.y + 1}
                  </span>
                  <IconButton
                    icon={Trash2}
                    label="删除选中家具"
                    disabled={!editAllowed}
                    onClick={() => {
                      props.onDelete();
                      setDetail(null);
                    }}
                  />
                </div>
              )}
              <DefinitionEditor
                key={detail.instanceId ?? "library-furniture"}
                definition={detailDefinition}
                disabled={!editAllowed || loading}
                animations={
                  !props.paused &&
                  props.document.settings.animations &&
                  !props.document.settings.weakNetwork
                }
                placedDirection={
                  detailInstance?.direction ?? props.editor.direction ?? "down"
                }
                avatars={avatars}
                spriteScale={props.document.settings.spriteScale}
                availableShortcuts={props.availableShortcuts}
                onDirection={props.onDirection}
                onChange={props.onDefinition}
                onPaint={(direction) =>
                  void openPainter({
                    kind: "furniture",
                    definition: detailDefinition,
                    instanceId: detail.instanceId,
                    direction,
                  })
                }
                onImport={(direction) =>
                  openImport({
                    kind: "furniture",
                    definition: detailDefinition,
                    instanceId: detail.instanceId,
                    direction,
                  })
                }
                onFramePaint={(actionId, direction, index) =>
                  void openPainter({
                    kind: "frame",
                    definition: detailDefinition,
                    instanceId: detail.instanceId,
                    actionId,
                    direction,
                    index,
                  })
                }
                onFrameImport={(actionId, direction) => {
                  if (!editAllowed) return;
                  importTarget.current = {
                    kind: "frame",
                    definition: detailDefinition,
                    instanceId: detail.instanceId,
                    actionId,
                    direction,
                    index: null,
                  };
                  frameRef.current?.click();
                }}
              />
            </>
          )}
          {detail.kind === "terrain" && (
            <div className="pixel-tools-terrain-detail">
              <div className="pixel-tools-custom-tile-preview">
                <span
                  className={`pixel-tools-tile-swatch${selectedTile.pattern ? ` pixel-tools-tile-swatch--${selectedTile.pattern}` : ""}`}
                  style={{ backgroundColor: selectedTile.color }}
                >
                  {selectedTileImage && (
                    <FrameImage
                      image={selectedTileImage}
                      name={`${selectedTile.label}图片`}
                    />
                  )}
                </span>
                <strong>{selectedTile.label}</strong>
                <span>
                  {selectedTile.kind === "wall"
                    ? "墙根阻隔"
                    : selectedTile.kind === "water"
                      ? "不可通行"
                      : "可通行"}
                </span>
              </div>
              {selectedTile.kind === "wall" && (
                <label className="pixel-tools-field pixel-tools-field--horizontal pixel-tools-wall-height">
                  <span>墙面高度 / 格</span>
                  <input
                    aria-label="墙面高度 / 格"
                    type="number"
                    min={2}
                    max={8}
                    step={1}
                    value={props.map.wallHeight ?? 3}
                    disabled={!editAllowed || loading}
                    onChange={(event) =>
                      props.onWallHeight(
                        Math.max(
                          2,
                          Math.min(
                            8,
                            Math.round(Number(event.target.value) || 3),
                          ),
                        ),
                      )
                    }
                  />
                </label>
              )}
              <div className="pixel-tools-tile-image-actions">
                <button
                  type="button"
                  className="pixel-tools-button"
                  disabled={!editAllowed || loading}
                  onClick={() =>
                    void openPainter({ kind: "tile", tile: selectedTile.kind })
                  }
                >
                  <Paintbrush size={14} />
                  画地块
                </button>
                <button
                  type="button"
                  className="pixel-tools-button"
                  disabled={!editAllowed || loading}
                  onClick={() =>
                    openImport({ kind: "tile", tile: selectedTile.kind })
                  }
                >
                  <Upload size={14} />
                  导入地块
                </button>
                <button
                  type="button"
                  className="pixel-tools-button"
                  disabled={!editAllowed || loading || !selectedTileImage}
                  onClick={() =>
                    props.onTileImage(selectedTile.kind, undefined)
                  }
                >
                  <RotateCcw size={14} />
                  恢复默认
                </button>
              </div>
            </div>
          )}
          {detail.kind === "character" && avatar && (
            <AvatarEditor
              key={avatar.id}
              avatar={avatar}
              character={characters.find(
                (item) => item.id === detail.characterId,
              )}
              props={props}
              loading={loading}
              onImport={() => characterFileRef.current?.click()}
            />
          )}
          {detail.kind === "map" && (
            <MapEditor
              props={props}
              disabled={!editAllowed || loading}
              onNewMap={() => setNewMap(true)}
            />
          )}
        </DetailDialog>
      )}
      <input
        hidden
        type="file"
        aria-label="角色文件"
        ref={characterFileRef}
        accept="application/json,.json,image/png,.png"
        disabled={loading}
        onChange={(event) => void importCharacter(event)}
      />
      <input
        hidden
        type="file"
        aria-label="导入静态图片文件"
        ref={imageRef}
        accept="image/png,image/jpeg,image/webp"
        onChange={(event) => void importImage(event)}
      />
      <input
        hidden
        type="file"
        aria-label="导入动作动画图片文件"
        ref={frameRef}
        multiple
        accept="image/png,image/jpeg,image/webp"
        onChange={(event) => void importFrames(event)}
      />
      {painter && (
        <PixelPainter
          title={
            painter.kind === "frame"
              ? "绘制动画帧"
              : painter.kind === "new"
                ? "绘制新家具"
                : painter.kind === "tile"
                  ? `绘制${TILES.find((tile) => tile.kind === painter.tile)?.label ?? "地块"}`
                  : "绘制家具图片"
          }
          initialImage={painter.initialImage}
          onClose={() => setPainter(null)}
          onConfirm={async (image) => {
            if (!props.adoptImage || loading) return;
            const target = painter;
            setLoading(true);
            try {
              const reference = await props.adoptImage(image);
              if (mounted.current && latestContext.current === contextKey) {
                applyImage(target, reference);
                setPainter(null);
              }
            } catch (error) {
              if (mounted.current)
                props.onNotice(
                  error instanceof Error ? error.message : "绘图素材保存失败。",
                );
            } finally {
              if (mounted.current) setLoading(false);
            }
          }}
        />
      )}
      {newMap && editAllowed && props.canCreateMap !== false && (
        <NewMapDialog
          onClose={() => setNewMap(false)}
          onCreate={(name, outdoor) => {
            props.onAddMap(name, outdoor);
            setNewMap(false);
          }}
        />
      )}
    </div>
  );
}

export function RoomTools(props: RoomToolsProps) {
  return (
    <aside className="pixel-tools-panel" aria-label="房间工具">
      <ToolsPage {...props} />
    </aside>
  );
}

export const ToolsPanel = RoomTools;
