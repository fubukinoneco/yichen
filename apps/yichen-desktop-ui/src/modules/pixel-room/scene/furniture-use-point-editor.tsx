import type { LucideIcon } from "lucide-react";
import {
  ArrowDown,
  ArrowLeft,
  ArrowRight,
  ArrowUp,
  Crosshair,
  Plus,
  RotateCcw,
  Trash2,
} from "lucide-react";
import type { CSSProperties, KeyboardEvent, PointerEvent } from "react";
import { useEffect, useRef, useState } from "react";
import { clipFrames } from "./animation.js";
import { avatarAnimationClip } from "./characters.js";
import {
  editedUsePointCoordinate,
  furniturePointPercentage,
  normalizedImagePosition,
  withoutUsePoint,
  withUsePointPosition,
} from "./furniture-use-point-editing.js";
import { furnitureStaticVisual } from "./furniture-visual.js";
import { SpriteAvatar, SpriteThumb } from "./scene.js";
import { orientedDefinition } from "./spatial.js";
import type {
  ActorActionId,
  ActorId,
  Avatar,
  Direction,
  FurnitureDefinition,
  FurnitureUsePoint,
  Point,
} from "./types.js";
import { ACTOR_ACTIONS } from "./types.js";
import { alignedAvatarTopLeft } from "./use-point-alignment.js";
import {
  furniturePointPosition,
  MAX_FURNITURE_USE_POINTS,
} from "./use-points.js";
import "./furniture-use-point-editor.css";

const DIRECTIONS: { value: Direction; label: string; icon: LucideIcon }[] = [
  { value: "down", label: "正面", icon: ArrowDown },
  { value: "left", label: "左面", icon: ArrowLeft },
  { value: "up", label: "背面", icon: ArrowUp },
  { value: "right", label: "右面", icon: ArrowRight },
];
const ACTION_LABELS: Record<ActorActionId, string> = {
  idle: "待命",
  walk: "行走",
  sit: "坐下",
  lie: "躺下 / 睡觉",
  work: "站立工作",
  "work-seated": "坐着工作",
  exercise: "锻炼",
};

type PointDrag = {
  pointerId: number;
  id: string;
  direction: Direction;
  start: Point;
  position: Point;
  offset: Point;
  previousSelection: string;
  created?: FurnitureUsePoint | undefined;
};

function ToolButton({
  icon: Icon,
  label,
  disabled,
  onClick,
}: {
  icon: LucideIcon;
  label: string;
  disabled: boolean;
  onClick: () => void;
}) {
  return (
    <button
      type="button"
      className="pixel-tools-icon-button"
      title={label}
      aria-label={label}
      disabled={disabled}
      onClick={onClick}
    >
      <Icon size={17} />
    </button>
  );
}

export function FurnitureUsePointEditor({
  definition,
  avatars,
  spriteScale,
  disabled,
  initialDirection = "down",
  onChange,
}: {
  definition: FurnitureDefinition;
  avatars: Avatar[];
  spriteScale: number;
  disabled: boolean;
  initialDirection?: Direction | undefined;
  onChange: (patch: Partial<FurnitureDefinition>) => void;
}) {
  const [direction, setDirection] = useState(initialDirection);
  const [selectedId, setSelectedId] = useState(
    definition.usePoints?.[0]?.id ?? "",
  );
  const [avatarId, setAvatarId] = useState<ActorId | "">(avatars[0]?.id ?? "");
  const [previewAction, setPreviewAction] = useState<ActorActionId>(
    definition.actions.find((action) => action.characterAction)
      ?.characterAction ?? "sit",
  );
  const [previewDirection, setPreviewDirection] = useState<Direction | "auto">(
    "auto",
  );
  const [showAvatar, setShowAvatar] = useState(true);
  const [draftDrag, setDraftDrag] = useState<PointDrag | null>(null);
  const [label, setLabel] = useState("");
  const [coordinates, setCoordinates] = useState({ x: "", y: "" });
  const [box, setBox] = useState({ width: 0, height: 0 });
  const imageBox = useRef<HTMLFieldSetElement>(null);
  const drag = useRef<PointDrag | null>(null);
  const points = definition.usePoints ?? [];
  const displayPoints = draftDrag?.created
    ? [...points, draftDrag.created]
    : points;
  const selected = displayPoints.find((point) => point.id === selectedId);
  const currentPosition = selected
    ? draftDrag?.id === selected.id && draftDrag.direction === direction
      ? draftDrag.position
      : furniturePointPosition(
          { ...definition, usePoints: displayPoints },
          selected.id,
          direction,
        )
    : undefined;
  const selectedAvatar =
    avatars.find((avatar) => avatar.id === avatarId) ?? avatars[0];
  const avatarDirection =
    previewDirection === "auto" ? direction : previewDirection;
  const previewFurnitureAction = definition.actions.find(
    (action) => action.characterAction === previewAction,
  );
  const furnitureImage =
    clipFrames(previewFurnitureAction?.animation, direction)[0] ??
    furnitureStaticVisual(definition, direction).image;
  const layout = orientedDefinition(definition, direction);
  const renderHeight = layout.renderHeight ?? layout.height;
  const size =
    (box.width / layout.width) * 2 * Math.max(0.8, Math.min(1.5, spriteScale));
  const avatarPosition =
    selectedAvatar && currentPosition && box.width > 0
      ? alignedAvatarTopLeft(
          {
            x: currentPosition.x * box.width,
            y: currentPosition.y * box.height,
          },
          selectedAvatar,
          previewAction,
          avatarDirection,
          size,
        )
      : undefined;
  const previewFrame = selectedAvatar
    ? clipFrames(
        avatarAnimationClip(selectedAvatar, previewAction, avatarDirection),
        avatarDirection,
      )[0]
    : undefined;

  // biome-ignore lint/correctness/useExhaustiveDependencies: The source use-point list is stable; points only has a new empty fallback when the list is absent.
  useEffect(() => {
    if (!draftDrag?.created && !points.some((point) => point.id === selectedId))
      setSelectedId(points[0]?.id ?? "");
  }, [definition.usePoints, selectedId, draftDrag?.created]);
  // biome-ignore lint/correctness/useExhaustiveDependencies: Changing selection must reset an unsaved label even when two points have the same label.
  useEffect(() => {
    setLabel(selected?.label ?? "");
  }, [selected?.id, selected?.label]);
  // biome-ignore lint/correctness/useExhaustiveDependencies: Draft coordinates reset by primitive position values and selection, not the derived point object's identity.
  useEffect(() => {
    setCoordinates(
      currentPosition
        ? {
            x: furniturePointPercentage(currentPosition.x),
            y: furniturePointPercentage(currentPosition.y),
          }
        : { x: "", y: "" },
    );
  }, [selectedId, direction, currentPosition?.x, currentPosition?.y]);
  useEffect(() => {
    if (!disabled) return;
    drag.current = null;
    setDraftDrag(null);
  }, [disabled]);
  useEffect(() => {
    const element = imageBox.current;
    if (!element) return;
    const observer = new ResizeObserver(() =>
      setBox({ width: element.clientWidth, height: element.clientHeight }),
    );
    observer.observe(element);
    return () => observer.disconnect();
  }, []);

  function pointAt(event: PointerEvent<HTMLElement>) {
    return normalizedImagePosition(
      { x: event.clientX, y: event.clientY },
      event.currentTarget.getBoundingClientRect(),
    );
  }

  function newPoint(position: Point): FurnitureUsePoint {
    let index = 1;
    while (points.some((point) => point.label === `作用点 ${index}`)) index++;
    return {
      id: crypto.randomUUID(),
      label: `作用点 ${index}`,
      positions: {
        down: { ...position },
        ...(direction !== "down" ? { [direction]: { ...position } } : {}),
      },
    };
  }

  function addPoint(position: Point = { x: 0.5, y: 0.6 }) {
    if (disabled || points.length >= MAX_FURNITURE_USE_POINTS) return;
    const point = newPoint(position);
    setSelectedId(point.id);
    onChange({ usePoints: [...points, point] });
  }

  function beginDrag(event: PointerEvent<HTMLElement>) {
    if (disabled || event.button !== 0 || drag.current) return;
    const marker = (event.target as HTMLElement).closest<HTMLElement>(
      "[data-use-point-marker]",
    );
    const id = marker?.dataset.usePointMarker ?? selectedId;
    const existing = points.find((point) => point.id === id);
    if (!existing && points.length >= MAX_FURNITURE_USE_POINTS) return;
    const bounds = event.currentTarget.getBoundingClientRect();
    const pointer = pointAt(event);
    const position = existing
      ? furniturePointPosition(definition, existing.id, direction)!
      : pointer;
    const created = existing ? undefined : newPoint(pointer);
    const next: PointDrag = {
      pointerId: event.pointerId,
      id: existing?.id ?? created!.id,
      direction,
      start: position,
      position: marker ? position : pointer,
      offset: marker
        ? {
            x: (event.clientX - bounds.left) / bounds.width - position.x,
            y: (event.clientY - bounds.top) / bounds.height - position.y,
          }
        : { x: 0, y: 0 },
      previousSelection: selectedId,
      created,
    };
    const focused = document.activeElement;
    if (
      focused instanceof HTMLElement &&
      event.currentTarget
        .closest(".pixel-tools-use-point-editor")
        ?.contains(focused)
    )
      focused.blur();
    event.preventDefault();
    event.currentTarget.setPointerCapture(event.pointerId);
    marker?.focus({ preventScroll: true });
    setSelectedId(next.id);
    drag.current = next;
    setDraftDrag(next);
  }

  function moveDrag(event: PointerEvent<HTMLElement>) {
    const previous = drag.current;
    if (!previous || previous.pointerId !== event.pointerId || disabled) return;
    const bounds = event.currentTarget.getBoundingClientRect();
    const position = normalizedImagePosition(
      {
        x: event.clientX - previous.offset.x * bounds.width,
        y: event.clientY - previous.offset.y * bounds.height,
      },
      bounds,
    );
    const next = { ...previous, position };
    drag.current = next;
    setDraftDrag(next);
  }

  function endDrag(event: PointerEvent<HTMLElement>, cancelled = false) {
    const previous = drag.current;
    if (!previous || previous.pointerId !== event.pointerId) return;
    if (!cancelled) moveDrag(event);
    const finished = drag.current!;
    drag.current = null;
    setDraftDrag(null);
    if (event.currentTarget.hasPointerCapture(event.pointerId))
      event.currentTarget.releasePointerCapture(event.pointerId);
    if (cancelled || disabled) {
      if (finished.created) setSelectedId(finished.previousSelection);
      return;
    }
    if (
      finished.created
        ? points.length >= MAX_FURNITURE_USE_POINTS
        : !points.some((point) => point.id === finished.id)
    )
      return;
    if (
      !finished.created &&
      Math.abs(finished.position.x - finished.start.x) < 0.000001 &&
      Math.abs(finished.position.y - finished.start.y) < 0.000001
    )
      return;
    // A gesture is one persisted edit, regardless of how many pointer moves it produced.
    const current = finished.created ? [...points, finished.created] : points;
    onChange({
      usePoints: withUsePointPosition(
        current,
        finished.id,
        finished.direction,
        finished.position,
      ),
    });
  }

  function saveLabel() {
    if (!selected || disabled) return;
    const next = label.trim().slice(0, 32) || selected.label;
    setLabel(next);
    if (next !== selected.label)
      onChange({
        usePoints: points.map((point) =>
          point.id === selected.id ? { ...point, label: next } : point,
        ),
      });
  }

  function saveCoordinate(axis: "x" | "y") {
    if (!selected || !currentPosition || disabled) return;
    const position = editedUsePointCoordinate(
      currentPosition,
      axis,
      coordinates[axis],
    );
    setCoordinates((previous) => ({
      ...previous,
      [axis]: furniturePointPercentage((position ?? currentPosition)[axis]),
    }));
    if (position)
      onChange({
        usePoints: withUsePointPosition(
          points,
          selected.id,
          direction,
          position,
        ),
      });
  }

  function nudge(
    event: KeyboardEvent<HTMLButtonElement>,
    point: FurnitureUsePoint,
  ) {
    if (disabled) return;
    const step = event.shiftKey ? 0.01 : 0.001;
    const offsets: Record<string, Point> = {
      ArrowLeft: { x: -step, y: 0 },
      ArrowRight: { x: step, y: 0 },
      ArrowUp: { x: 0, y: -step },
      ArrowDown: { x: 0, y: step },
    };
    const offset = offsets[event.key];
    if (!offset) return;
    event.preventDefault();
    setSelectedId(point.id);
    const position = furniturePointPosition(definition, point.id, direction)!;
    onChange({
      usePoints: withUsePointPosition(points, point.id, direction, {
        x: position.x + offset.x,
        y: position.y + offset.y,
      }),
    });
  }

  return (
    <div
      className="pixel-tools-use-point-editor"
      data-use-point-editor={definition.id}
      data-use-point-direction={direction}
    >
      <div className="pixel-tools-use-point-main">
        <fieldset
          className="pixel-tools-direction-picker"
          aria-label="作用点家具朝向"
        >
          {DIRECTIONS.map(({ value, label: name, icon: Icon }) => (
            <button
              type="button"
              key={value}
              title={`作用点家具朝向：${name}`}
              aria-label={`作用点家具朝向：${name}`}
              aria-pressed={direction === value}
              onClick={() => setDirection(value)}
            >
              <Icon size={14} />
              <span>{name}</span>
            </button>
          ))}
        </fieldset>
        <div className="pixel-tools-use-point-stage">
          <fieldset
            ref={imageBox}
            className="pixel-tools-use-point-image"
            style={
              {
                aspectRatio: `${layout.width} / ${renderHeight}`,
                "--use-point-image-width": `${Math.min(420, (280 * layout.width) / renderHeight)}px`,
              } as CSSProperties
            }
            data-use-point-image={definition.id}
            data-furniture-image={furnitureImage}
            aria-label={`${definition.name}作用点图像`}
            data-readonly={disabled}
            onPointerDown={beginDrag}
            onPointerMove={moveDrag}
            onPointerUp={(event) => endDrag(event)}
            onPointerCancel={(event) => endDrag(event, true)}
            onLostPointerCapture={(event) => endDrag(event, true)}
          >
            <div
              className="pixel-tools-use-point-furniture"
              style={{
                zIndex: previewFurnitureAction?.furnitureInFront ? 2 : 0,
              }}
            >
              <SpriteThumb
                image={furnitureImage}
                frame
                name={definition.name}
              />
            </div>
            {showAvatar && selectedAvatar && avatarPosition && (
              <div
                className="pixel-tools-use-point-avatar"
                style={{ left: avatarPosition.x, top: avatarPosition.y }}
                data-use-point-preview={selectedId}
                data-action={previewAction}
                data-direction={avatarDirection}
              >
                <SpriteAvatar
                  avatar={selectedAvatar}
                  direction={avatarDirection}
                  size={size}
                  image={previewFrame}
                />
              </div>
            )}
            {displayPoints.map((point, index) => {
              const position =
                draftDrag?.id === point.id && draftDrag.direction === direction
                  ? draftDrag.position
                  : furniturePointPosition(
                      { ...definition, usePoints: displayPoints },
                      point.id,
                      direction,
                    )!;
              return (
                <button
                  type="button"
                  key={point.id}
                  className={`pixel-tools-use-point-marker${!point.positions[direction] ? " pixel-tools-use-point-marker--fallback" : ""}`}
                  data-use-point-marker={point.id}
                  data-use-point-position={`${position.x},${position.y}`}
                  title={point.label}
                  aria-label={`选择作用点 ${point.label}`}
                  aria-pressed={point.id === selectedId}
                  style={{
                    left: `${position.x * 100}%`,
                    top: `${position.y * 100}%`,
                  }}
                  onClick={() => setSelectedId(point.id)}
                  onKeyDown={(event) => nudge(event, point)}
                >
                  <Crosshair size={20} />
                  <span aria-hidden="true">{index + 1}</span>
                </button>
              );
            })}
          </fieldset>
        </div>
      </div>
      <div className="pixel-tools-use-point-controls">
        <div className="pixel-tools-subsection-heading">
          <h4>
            作用点{" "}
            <span className="pixel-tools-count">
              {points.length}/{MAX_FURNITURE_USE_POINTS}
            </span>
          </h4>
          <div className="pixel-tools-icon-pair">
            <ToolButton
              icon={Plus}
              label="添加作用点"
              disabled={disabled || points.length >= MAX_FURNITURE_USE_POINTS}
              onClick={() => addPoint()}
            />
            <ToolButton
              icon={Trash2}
              label="删除选中作用点"
              disabled={disabled || !selected}
              onClick={() => {
                if (selected)
                  onChange(withoutUsePoint(definition, selected.id));
              }}
            />
          </div>
        </div>
        <label className="pixel-tools-field">
          <span>当前作用点</span>
          <select
            aria-label="当前作用点"
            value={selected?.id ?? ""}
            disabled={!displayPoints.length}
            onChange={(event) => setSelectedId(event.target.value)}
          >
            {!displayPoints.length && <option value="">暂无作用点</option>}
            {displayPoints.map((point, index) => (
              <option key={point.id} value={point.id}>
                {index + 1}. {point.label}
              </option>
            ))}
          </select>
        </label>
        <label className="pixel-tools-field">
          <span>名称</span>
          <input
            aria-label="作用点名称"
            value={label}
            maxLength={32}
            disabled={disabled || !selected}
            onChange={(event) => setLabel(event.target.value)}
            onBlur={saveLabel}
            onKeyDown={(event) => {
              if (event.key === "Enter") event.currentTarget.blur();
            }}
          />
        </label>
        <div className="pixel-tools-subsection-heading">
          <h4>
            {DIRECTIONS.find((item) => item.value === direction)?.label}位置
          </h4>
          <ToolButton
            icon={RotateCcw}
            label="恢复正面位置"
            disabled={
              disabled ||
              direction === "down" ||
              !selected?.positions[direction]
            }
            onClick={() => {
              if (!selected || direction === "down") return;
              const positions = { ...selected.positions };
              delete positions[direction];
              onChange({
                usePoints: points.map((point) =>
                  point.id === selected.id ? { ...point, positions } : point,
                ),
              });
            }}
          />
        </div>
        <div className="pixel-tools-field-pair">
          {(["x", "y"] as const).map((axis) => (
            <label className="pixel-tools-field" key={axis}>
              <span>{axis === "x" ? "水平 / %" : "垂直 / %"}</span>
              <input
                aria-label={`作用点${axis === "x" ? "水平" : "垂直"}位置 / %`}
                type="number"
                min={0}
                max={100}
                step={0.1}
                value={coordinates[axis]}
                disabled={disabled || !selected}
                onChange={(event) =>
                  setCoordinates((previous) => ({
                    ...previous,
                    [axis]: event.target.value,
                  }))
                }
                onBlur={() => saveCoordinate(axis)}
                onKeyDown={(event) => {
                  if (event.key === "Enter") event.currentTarget.blur();
                }}
              />
            </label>
          ))}
        </div>
        <div className="pixel-tools-use-point-preview-controls">
          <label className="pixel-tools-use-point-show-avatar">
            <input
              type="checkbox"
              aria-label="显示试用人物"
              checked={showAvatar}
              onChange={(event) => setShowAvatar(event.target.checked)}
            />
            <span>试用人物</span>
          </label>
          <label className="pixel-tools-field">
            <span>人物</span>
            <select
              aria-label="试用人物"
              value={selectedAvatar?.id ?? ""}
              disabled={!avatars.length}
              onChange={(event) => setAvatarId(event.target.value as ActorId)}
            >
              {avatars.map((avatar) => (
                <option value={avatar.id} key={avatar.id}>
                  {avatar.name}
                </option>
              ))}
            </select>
          </label>
          <label className="pixel-tools-field">
            <span>姿态</span>
            <select
              aria-label="试用人物姿态"
              value={previewAction}
              onChange={(event) =>
                setPreviewAction(event.target.value as ActorActionId)
              }
            >
              {ACTOR_ACTIONS.map((action) => (
                <option key={action} value={action}>
                  {ACTION_LABELS[action]}
                </option>
              ))}
            </select>
          </label>
          <label className="pixel-tools-field">
            <span>人物朝向</span>
            <select
              aria-label="试用人物朝向"
              value={previewDirection}
              onChange={(event) =>
                setPreviewDirection(event.target.value as Direction | "auto")
              }
            >
              <option value="auto">随家具</option>
              {DIRECTIONS.map((item) => (
                <option key={item.value} value={item.value}>
                  {item.label}
                </option>
              ))}
            </select>
          </label>
        </div>
      </div>
    </div>
  );
}
