import { Crosshair, RotateCcw } from "lucide-react";
import type { PointerEvent } from "react";
import { useEffect, useRef, useState } from "react";
import { avatarAnimationClip, avatarCanvasSize } from "./characters.js";
import { SpriteAvatar } from "./scene.js";
import type { ActorActionId, Avatar, Direction, Point } from "./types.js";
import { characterContactPoint } from "./use-point-alignment.js";
import "./character-contact-editor.css";

interface Props {
  avatar: Avatar;
  action: ActorActionId;
  direction: Direction;
  disabled: boolean;
  onChange: (points: Avatar["contactPoints"]) => void;
}

const clamp = (value: number) =>
  Math.round(Math.max(0, Math.min(1, value)) * 1000) / 1000;

export function CharacterContactEditor({
  avatar,
  action,
  direction,
  disabled,
  onChange,
}: Props) {
  const clip = avatarAnimationClip(avatar, action, direction);
  const actualAction = clip ? action : "idle";
  const current = characterContactPoint(avatar, action, direction);
  const [point, setPoint] = useState(current);
  const draft = useRef(current);
  const canvas = avatarCanvasSize(avatar);
  const size = 224,
    scale = Math.min(size / canvas.width, size / canvas.height);
  const width = canvas.width * scale,
    height = canvas.height * scale;
  const left = (size - width) / 2,
    top = size - height;
  // biome-ignore lint/correctness/useExhaustiveDependencies: Reset drafts by contact values and editing identity, not the freshly derived point object.
  useEffect(() => {
    setPoint(current);
    draft.current = current;
  }, [current.x, current.y, actualAction, direction, avatar.characterId]);
  function commit(next: Point) {
    draft.current = next;
    setPoint(next);
    onChange({
      ...avatar.contactPoints,
      [actualAction]: {
        ...avatar.contactPoints?.[actualAction],
        [direction]: next,
      },
    });
  }
  function move(event: PointerEvent<HTMLElement>) {
    const rect = event.currentTarget.getBoundingClientRect();
    const x = ((event.clientX - rect.left) * size) / rect.width;
    const y = ((event.clientY - rect.top) * size) / rect.height;
    const next = { x: clamp((x - left) / width), y: clamp((y - top) / height) };
    draft.current = next;
    setPoint(next);
  }
  return (
    <details className="pixel-tools-character-contact-editor">
      <summary>
        接触点校准{!clip && action !== "idle" ? " · 静态回退" : ""}
      </summary>
      <section
        className="pixel-tools-character-contact-canvas"
        aria-label="人物接触点画布"
        data-contact-action={actualAction}
        data-contact-direction={direction}
        onPointerDown={(event) => {
          if (disabled || event.button !== 0) return;
          event.preventDefault();
          event.currentTarget.setPointerCapture(event.pointerId);
          move(event);
        }}
        onPointerMove={(event) => {
          if (
            !disabled &&
            event.currentTarget.hasPointerCapture(event.pointerId)
          )
            move(event);
        }}
        onPointerUp={(event) => {
          if (
            disabled ||
            !event.currentTarget.hasPointerCapture(event.pointerId)
          )
            return;
          move(event);
          event.currentTarget.releasePointerCapture(event.pointerId);
          commit(draft.current);
        }}
        onPointerCancel={() => {
          draft.current = current;
          setPoint(current);
        }}
      >
        <SpriteAvatar
          avatar={avatar}
          size={size}
          direction={direction}
          image={clip?.frames[0]}
        />
        <button
          type="button"
          className="pixel-tools-character-contact-marker"
          aria-label="人物接触点"
          title="人物接触点"
          disabled={disabled}
          style={{
            left: `${((left + point.x * width) / size) * 100}%`,
            top: `${((top + point.y * height) / size) * 100}%`,
          }}
          onKeyDown={(event) => {
            const step = event.shiftKey
              ? 0.05
              : 1 / Math.max(canvas.width, canvas.height);
            const deltas: Record<string, readonly [number, number]> = {
              ArrowLeft: [-step, 0],
              ArrowRight: [step, 0],
              ArrowUp: [0, -step],
              ArrowDown: [0, step],
            };
            const delta = deltas[event.key];
            if (disabled || !delta) return;
            event.preventDefault();
            commit({
              x: clamp(point.x + delta[0]),
              y: clamp(point.y + delta[1]),
            });
          }}
        >
          <Crosshair size={22} />
        </button>
      </section>
      <div className="pixel-tools-character-contact-controls">
        <label>
          X{" "}
          <input
            type="number"
            aria-label="人物接触点 X"
            min="0"
            max="100"
            step="0.1"
            disabled={disabled}
            value={Number((point.x * 100).toFixed(1))}
            onChange={(event) => {
              if (
                event.target.value !== "" &&
                Number.isFinite(event.target.valueAsNumber)
              )
                commit({
                  ...point,
                  x: clamp(event.target.valueAsNumber / 100),
                });
            }}
          />
        </label>
        <label>
          Y{" "}
          <input
            type="number"
            aria-label="人物接触点 Y"
            min="0"
            max="100"
            step="0.1"
            disabled={disabled}
            value={Number((point.y * 100).toFixed(1))}
            onChange={(event) => {
              if (
                event.target.value !== "" &&
                Number.isFinite(event.target.valueAsNumber)
              )
                commit({
                  ...point,
                  y: clamp(event.target.valueAsNumber / 100),
                });
            }}
          />
        </label>
        <button
          type="button"
          className="pixel-tools-icon-button"
          title="恢复默认接触点"
          aria-label="恢复默认接触点"
          disabled={disabled}
          onClick={() => {
            const points = {
              ...avatar.contactPoints,
              [actualAction]: { ...avatar.contactPoints?.[actualAction] },
            };
            delete points[actualAction]?.[direction];
            onChange(points);
          }}
        >
          <RotateCcw size={17} />
        </button>
      </div>
    </details>
  );
}
