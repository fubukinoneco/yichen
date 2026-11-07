import {
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type PointerEvent as ReactPointerEvent,
} from "react";
import {
  Check,
  Eraser,
  Move,
  Pencil,
  Plus,
  Redo2,
  Trash2,
  Type,
  Undo2,
  X,
} from "lucide-react";
import { clone, uid, type ElementData } from "../document-core/contracts.js";
import {
  assertInkObject,
  growInkSlot,
  inkOf,
  inkSlotLines,
  inkStrokePath,
  inkText,
  makeInk,
  type InkObject,
  type InkPoint,
  type InkSlot,
} from "../document-core/ink-object.js";
import "./ink-editor.css";
import {
  useDocumentEditorComposition,
  type DocumentEditorInteractionState,
} from "./interaction-state.js";

export interface InkEditorProps {
  initial?: ElementData;
  maxWidth: number;
  onSave: (element: ElementData) => void;
  onCancel: () => void;
  initialDraft?: InkEditorDraft;
  onDraftChange?: (draft: InkEditorDraft) => void;
  interactionState?: DocumentEditorInteractionState;
}
type Mode = "pen" | "erase" | "select" | "text";
export interface InkEditorDraft {
  sourceFingerprint: string | null;
  object: InkObject;
  mode: Mode;
  color: string;
  penWidth: number;
  selected: string | null;
  editing: string | null;
  error: string;
  history: { past: InkObject[]; future: InkObject[] };
  editBefore: InkObject | null;
  textSelection?: {
    start: number;
    end: number;
    direction: "forward" | "backward" | "none";
  };
}
function initialInk(
  initial: ElementData | undefined,
  maxWidth: number,
): InkObject {
  const known = inkOf(initial);
  if (known) {
    assertInkObject(known);
    return clone(known);
  }
  const width = Math.max(64, Math.min(800, maxWidth)),
    height = Math.max(160, Math.round(width * 0.6));
  const object: InkObject = {
    kind: "yichen.ink",
    version: 1,
    objectId: initial?.id || uid("ink"),
    width,
    height,
    strokes: [],
    slots: [],
    fallbackText: "",
  };
  if (initial) {
    object.width = Math.max(64, Math.min(2048, Number(initial.width) || width));
    object.height = Math.max(
      48,
      Math.min(4096, Number(initial.height) || height),
    );
    object.background = { kind: "legacy-bitmap", dataUrl: initial.value };
    if (initial.extension !== undefined)
      object.background.legacyExtension = clone(initial.extension);
  }
  assertInkObject(object);
  return object;
}
const distanceToSegment = (point: InkPoint, a: InkPoint, b: InkPoint) => {
  const dx = b.x - a.x,
    dy = b.y - a.y,
    length = dx * dx + dy * dy;
  const t = length
    ? Math.max(
        0,
        Math.min(1, ((point.x - a.x) * dx + (point.y - a.y) * dy) / length),
      )
    : 0;
  return Math.hypot(point.x - a.x - t * dx, point.y - a.y - t * dy);
};
const contentBottom = (object: InkObject) =>
  object.strokes.reduce(
    (bottom, stroke) =>
      stroke.points.reduce((value, point) => Math.max(value, point.y), bottom),
    object.slots.reduce(
      (bottom, slot) => Math.max(bottom, slot.y + slot.height),
      48,
    ),
  );

export function InkEditor(props: InkEditorProps) {
  const ext = props.initial?.extension as
    | { kind?: string; version?: number }
    | undefined;
  if (
    ext &&
    !(
      (ext.kind === "yichen.ink" || ext.kind === "yichen.ink-preview") &&
      ext.version === 1
    )
  )
    return (
      <div className="ink-editor">
        <p className="ink-editor-error">
          此手写对象使用不支持的版本，当前保留原始内容，不改写源数据。
        </p>
        <div className="ink-editor-footer">
          <button type="button" onClick={props.onCancel}>
            <X size={15} />
            关闭
          </button>
        </div>
      </div>
    );
  return <InkEditorBody {...props} />;
}

function InkEditorBody({
  initial,
  maxWidth,
  onSave,
  onCancel,
  initialDraft,
  onDraftChange,
  interactionState,
}: InkEditorProps) {
  const compositionHandlers = useDocumentEditorComposition(interactionState);
  const [sourceFingerprint] = useState(() =>
    initial ? JSON.stringify(initial) : null,
  );
  const saved =
    initialDraft?.sourceFingerprint === sourceFingerprint
      ? initialDraft
      : undefined;
  const [object, setObject] = useState(() =>
    saved ? clone(saved.object) : initialInk(initial, maxWidth),
  );
  const current = useRef(object);
  current.current = object;
  const [mode, setMode] = useState<Mode>(saved?.mode || "pen");
  const [color, setColor] = useState(saved?.color || "#283f36"),
    [penWidth, setPenWidth] = useState(saved?.penWidth || 2.5);
  const [selected, setSelected] = useState<string | null>(
      saved?.selected || null,
    ),
    [editing, setEditing] = useState<string | null>(saved?.editing || null);
  const [error, setError] = useState(saved?.error || "");
  const [textSelection, setTextSelection] = useState(saved?.textSelection);
  const selectionToRestore = useRef(textSelection);
  selectionToRestore.current = textSelection;
  const [availableWidth, setAvailableWidth] = useState(600);
  const [initialHistory] = useState(() =>
    clone(saved?.history || { past: [], future: [] }),
  );
  const history = useRef<{ past: InkObject[]; future: InkObject[] }>(
    initialHistory,
  );
  const draftListener = useRef(onDraftChange);
  draftListener.current = onDraftChange;
  const [, tick] = useState(0);
  const surface = useRef<HTMLDivElement>(null),
    viewport = useRef<HTMLDivElement>(null),
    textInput = useRef<HTMLTextAreaElement>(null);
  const gesture = useRef<{
    kind: "pen" | "erase" | "move";
    before: InkObject;
    start: InkPoint;
    id?: string;
    changed: boolean;
  } | null>(null);
  const editBefore = useRef<InkObject | null>(saved?.editBefore || null);
  const zoom = Math.min(1, Math.max(180, availableWidth - 28) / object.width);
  useEffect(() => {
    const target = viewport.current;
    if (!target) return;
    const observer = new ResizeObserver((entries) => {
      const entry = entries[0];
      if (entry && entry.contentRect.width > 0)
        setAvailableWidth(entry.contentRect.width);
    });
    observer.observe(target);
    return () => observer.disconnect();
  }, []);
  useLayoutEffect(() => {
    if (!draftListener.current) return;
    const snapshotHistory = {
      past: [...history.current.past],
      future: [...history.current.future],
    };
    if (gesture.current?.changed)
      snapshotHistory.past.push(clone(gesture.current.before));
    draftListener.current({
      sourceFingerprint,
      object: clone(object),
      mode,
      color,
      penWidth,
      selected,
      editing,
      error,
      history: snapshotHistory,
      editBefore: clone(editBefore.current),
      ...(textSelection ? { textSelection } : {}),
    });
  }, [
    object,
    mode,
    color,
    penWidth,
    selected,
    editing,
    error,
    sourceFingerprint,
    textSelection,
  ]);
  useEffect(() => {
    if (editing) {
      const selection = selectionToRestore.current;
      textInput.current?.focus();
      const end = textInput.current?.value.length || 0;
      textInput.current?.setSelectionRange(
        selection?.start ?? end,
        selection?.end ?? end,
        selection?.direction,
      );
    }
  }, [editing]);
  const remember = (before: InkObject) => {
    history.current.past.push(clone(before));
    history.current.past = history.current.past.slice(-60);
    history.current.future = [];
  };
  const commit = (next: InkObject, rememberChange = true) => {
    if (rememberChange) remember(current.current);
    next.fallbackText = inkText(next);
    current.current = next;
    setObject(next);
    setError("");
  };
  const change = (update: (draft: InkObject) => void) => {
    const next = clone(current.current);
    update(next);
    commit(next);
  };
  const point = (event: {
    clientX: number;
    clientY: number;
    pressure?: number;
  }): InkPoint => {
    const target = surface.current;
    if (!target) throw new Error("text_editor.ink_surface_unavailable");
    const rect = target.getBoundingClientRect();
    return {
      x: Math.max(
        0,
        Math.min(current.current.width, (event.clientX - rect.left) / zoom),
      ),
      y: Math.max(
        0,
        Math.min(current.current.height, (event.clientY - rect.top) / zoom),
      ),
      pressure: Math.max(0, Math.min(1, event.pressure || 0.5)),
    };
  };
  const erase = (at: InkPoint) => {
    const next = clone(current.current),
      hit = next.strokes
        .map((stroke, index) => {
          const first = stroke.points[0];
          let distance = first
            ? Math.hypot(at.x - first.x, at.y - first.y)
            : Infinity;
          for (let i = 1; i < stroke.points.length; i++) {
            const before = stroke.points[i - 1],
              after = stroke.points[i];
            if (before && after)
              distance = Math.min(
                distance,
                distanceToSegment(at, before, after),
              );
          }
          return { index, distance, radius: 8 + stroke.width / 2 };
        })
        .filter((item) => item.distance <= item.radius)
        .sort((a, b) => a.distance - b.distance)[0];
    if (hit) {
      next.strokes.splice(hit.index, 1);
      commit(next, false);
      if (gesture.current) gesture.current.changed = true;
    }
  };
  const addSlot = (at: InkPoint) => {
    const width = Math.min(180, current.current.width - 16),
      height = 42;
    const slot: InkSlot = {
      id: uid("ink_slot"),
      label: `文字 ${current.current.slots.length + 1}`,
      text: "",
      x: Math.max(0, Math.min(current.current.width - width, at.x)),
      y: Math.max(0, Math.min(current.current.height - height, at.y)),
      width,
      height,
      fontSize: 16,
      color,
    };
    change((draft) => {
      draft.slots.push(slot);
    });
    setSelected(slot.id);
    setMode("select");
    beginEdit(slot.id);
  };
  const beginEdit = (id: string) => {
    editBefore.current = clone(current.current);
    setTextSelection(undefined);
    setSelected(id);
    setEditing(id);
  };
  const finishEdit = (cancel = false) => {
    if (!editing) return;
    if (cancel && editBefore.current) commit(clone(editBefore.current), false);
    else if (
      editBefore.current &&
      JSON.stringify(editBefore.current) !== JSON.stringify(current.current)
    )
      remember(editBefore.current);
    editBefore.current = null;
    setEditing(null);
    tick((value) => value + 1);
  };
  const updateSlotText = (id: string, text: string) => {
    const next = clone(current.current),
      slot = next.slots.find((item) => item.id === id);
    if (!slot) return;
    if (text.length > 20_000) {
      setError("单个文字槽最多 20,000 字符。");
      return;
    }
    slot.text = text;
    const maxHeight = Math.min(4096, Math.floor(8_000_000 / next.width)),
      needed = inkSlotLines(slot).length * slot.fontSize * 1.5 + 10;
    if (slot.y + needed > maxHeight) {
      setError("文字超出可保存高度，请缩短内容或另建文字槽。");
      return;
    }
    Object.assign(slot, growInkSlot(slot, maxHeight));
    next.height = Math.max(next.height, slot.y + slot.height);
    commit(next, false);
  };
  const down = (event: ReactPointerEvent, id?: string) => {
    if (event.button !== 0) return;
    if (editing) finishEdit();
    event.preventDefault();
    event.stopPropagation();
    const at = point(event);
    if (mode === "text") {
      addSlot(at);
      return;
    }
    if (id && mode !== "erase") {
      setSelected(id);
      gesture.current = {
        kind: "move",
        before: clone(current.current),
        start: at,
        id,
        changed: false,
      };
    } else if (mode === "pen") {
      if (current.current.strokes.length >= 2000) {
        setError("笔迹数量已达上限，请分成多个手写图。");
        return;
      }
      const before = clone(current.current),
        strokeId = uid("stroke");
      gesture.current = {
        kind: "pen",
        before,
        start: at,
        id: strokeId,
        changed: true,
      };
      const next = clone(before);
      next.strokes.push({ id: strokeId, color, width: penWidth, points: [at] });
      commit(next, false);
      setSelected(null);
    } else if (mode === "erase") {
      gesture.current = {
        kind: "erase",
        before: clone(current.current),
        start: at,
        changed: false,
      };
      erase(at);
    } else {
      setSelected(id || null);
      return;
    }
    (event.currentTarget as HTMLElement).setPointerCapture(event.pointerId);
  };
  const move = (event: ReactPointerEvent) => {
    const active = gesture.current;
    if (!active) return;
    const at = point(event);
    if (active.kind === "erase") {
      erase(at);
      return;
    }
    const next = clone(current.current);
    if (active.kind === "pen") {
      const stroke = next.strokes.find((item) => item.id === active.id);
      if (!stroke) return;
      const points = event.nativeEvent.getCoalescedEvents?.() || [];
      for (const item of points.length ? points : [event.nativeEvent]) {
        const p = point(item),
          last = stroke.points.at(-1);
        if (!last || Math.hypot(p.x - last.x, p.y - last.y) >= 0.4)
          stroke.points.push(p);
      }
      if (
        next.strokes.reduce((sum, item) => sum + item.points.length, 0) >
        200_000
      ) {
        setError("笔迹点数量已达上限，请分成多个手写图。");
        return;
      }
    } else {
      const original = active.before.slots.find(
          (item) => item.id === active.id,
        ),
        slot = next.slots.find((item) => item.id === active.id);
      if (!original || !slot) return;
      slot.x = Math.max(
        0,
        Math.min(next.width - slot.width, original.x + at.x - active.start.x),
      );
      slot.y = Math.max(
        0,
        Math.min(next.height - slot.height, original.y + at.y - active.start.y),
      );
      active.changed = slot.x !== original.x || slot.y !== original.y;
    }
    commit(next, false);
  };
  const up = () => {
    const active = gesture.current;
    if (!active) return;
    if (active.changed) remember(active.before);
    gesture.current = null;
    tick((value) => value + 1);
  };
  const undo = () => {
    finishEdit();
    const before = history.current.past.pop();
    if (!before) return;
    history.current.future.push(clone(current.current));
    commit(before, false);
    setSelected(null);
  };
  const redo = () => {
    finishEdit();
    const next = history.current.future.pop();
    if (!next) return;
    history.current.past.push(clone(current.current));
    commit(next, false);
    setSelected(null);
  };
  const selectedSlot = object.slots.find((slot) => slot.id === selected);
  const save = () => {
    finishEdit();
    try {
      const element = makeInk({
        ...current.current,
        id: current.current.objectId,
        displayWidth: maxWidth,
        block: initial?.imgDisplay !== "inline",
      });
      onSave({
        ...initial,
        ...element,
        extension: { ...current.current, ...(element.extension as object) },
      });
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : String(reason));
    }
  };
  return (
    <section
      className="ink-editor"
      aria-label="手写图编辑器"
      {...compositionHandlers}
      onSelectCapture={(event) => {
        const input = textInput.current;
        if (input && event.target === input)
          setTextSelection({
            start: input.selectionStart,
            end: input.selectionEnd,
            direction: input.selectionDirection,
          });
      }}
      onKeyDown={(event) => {
        if (
          ["INPUT", "TEXTAREA", "SELECT"].includes(
            (event.target as HTMLElement).tagName,
          )
        )
          return;
        if (
          (event.ctrlKey || event.metaKey) &&
          event.key.toLowerCase() === "z"
        ) {
          event.preventDefault();
          event.shiftKey ? redo() : undo();
        }
        if (event.key === "Delete" && selected) {
          event.preventDefault();
          change((draft) => {
            draft.slots = draft.slots.filter((slot) => slot.id !== selected);
          });
          setSelected(null);
        }
      }}
    >
      <div className="ink-editor-toolbar">
        <fieldset className="ink-editor-modes" aria-label="手写工具">
          {(
            [
              { value: "pen", icon: Pencil, label: "画笔" },
              { value: "erase", icon: Eraser, label: "橡皮" },
              { value: "select", icon: Move, label: "选择和移动" },
              { value: "text", icon: Type, label: "文字槽" },
            ] as const
          ).map((tool) => (
            <button
              type="button"
              key={tool.value}
              aria-label={tool.label}
              title={tool.label}
              aria-pressed={mode === tool.value}
              className={mode === tool.value ? "is-active" : ""}
              onClick={() => {
                finishEdit();
                setMode(tool.value);
              }}
            >
              <tool.icon size={16} />
            </button>
          ))}
        </fieldset>
        <label className="ink-color">
          <span>颜色</span>
          <input
            type="color"
            aria-label="笔迹和文字颜色"
            value={color}
            onChange={(event) => setColor(event.target.value)}
          />
        </label>
        <label className="ink-pen-width">
          粗细
          <input
            aria-label="画笔粗细"
            type="range"
            min={0.5}
            max={12}
            step={0.5}
            value={penWidth}
            onChange={(event) => setPenWidth(Number(event.target.value))}
          />
          <output>{penWidth}</output>
        </label>
        <div className="ink-editor-history">
          <button
            type="button"
            aria-label="撤销手写修改"
            title="撤销手写修改"
            disabled={!history.current.past.length}
            onClick={undo}
          >
            <Undo2 size={16} />
          </button>
          <button
            type="button"
            aria-label="重做手写修改"
            title="重做手写修改"
            disabled={!history.current.future.length}
            onClick={redo}
          >
            <Redo2 size={16} />
          </button>
        </div>
      </div>
      <div className="ink-editor-body">
        <div className="ink-editor-viewport" ref={viewport}>
          <div
            className={`ink-editor-surface is-${mode}`}
            ref={surface}
            role="application"
            // biome-ignore lint/a11y/noNoninteractiveTabindex: The drawing surface needs a keyboard focus target for Delete and undo commands; its text slots remain separately focusable.
            tabIndex={0}
            aria-label="手写源画布"
            style={{ width: object.width * zoom, height: object.height * zoom }}
            onPointerDown={(event) => down(event)}
            onPointerMove={move}
            onPointerUp={up}
            onPointerCancel={up}
          >
            <svg
              viewBox={`0 0 ${object.width} ${object.height}`}
              width="100%"
              height="100%"
              aria-hidden="true"
            >
              {object.background && (
                <image
                  href={object.background.dataUrl}
                  width={object.width}
                  height={object.height}
                  preserveAspectRatio="none"
                />
              )}
              {object.strokes.map((stroke) => {
                const first = stroke.points[0];
                return stroke.points.length === 1 && first ? (
                  <circle
                    key={stroke.id}
                    cx={first.x}
                    cy={first.y}
                    r={stroke.width / 2}
                    fill={stroke.color}
                  />
                ) : (
                  <path
                    key={stroke.id}
                    d={inkStrokePath(stroke)}
                    stroke={stroke.color}
                    strokeWidth={stroke.width}
                    fill="none"
                    strokeLinecap="round"
                    strokeLinejoin="round"
                  />
                );
              })}
            </svg>
            {object.slots.map((slot) => (
              // biome-ignore lint/a11y/useSemanticElements: A draggable slot contains its editable textarea, which cannot be nested inside a native button; Enter and Space begin editing.
              <div
                key={slot.id}
                role="button"
                tabIndex={0}
                aria-label={slot.label}
                aria-pressed={selected === slot.id}
                className={`ink-editor-slot${selected === slot.id ? " is-selected" : ""}`}
                style={{
                  left: slot.x * zoom,
                  top: slot.y * zoom,
                  width: slot.width * zoom,
                  height: slot.height * zoom,
                  fontSize: slot.fontSize * zoom,
                  color: slot.color,
                }}
                onPointerDown={(event) => down(event, slot.id)}
                onDoubleClick={(event) => {
                  event.stopPropagation();
                  beginEdit(slot.id);
                }}
                onKeyDown={(event) => {
                  if (event.key === "Enter" || event.key === " ") {
                    event.preventDefault();
                    beginEdit(slot.id);
                  }
                }}
              >
                {editing === slot.id ? (
                  <textarea
                    ref={textInput}
                    aria-label={`编辑 ${slot.label}`}
                    value={slot.text}
                    onPointerDown={(event) => event.stopPropagation()}
                    onChange={(event) =>
                      updateSlotText(slot.id, event.target.value)
                    }
                    onBlur={() => finishEdit()}
                    onKeyDown={(event) => {
                      event.stopPropagation();
                      if (event.key === "Escape") {
                        event.preventDefault();
                        finishEdit(true);
                      }
                      if (
                        (event.ctrlKey || event.metaKey) &&
                        event.key === "Enter"
                      ) {
                        event.preventDefault();
                        finishEdit();
                      }
                    }}
                  />
                ) : (
                  <span>{slot.text}</span>
                )}
              </div>
            ))}
          </div>
        </div>
        <aside className="ink-editor-properties">
          <h3>手写图属性</h3>
          <label>
            画布高度
            <input
              type="number"
              aria-label="手写画布高度"
              min={Math.ceil(contentBottom(object))}
              max={Math.min(4096, Math.floor(8_000_000 / object.width))}
              value={Math.round(object.height)}
              onChange={(event) => {
                const min = Math.ceil(contentBottom(object));
                const value = Math.max(
                  min,
                  Math.min(
                    4096,
                    Math.floor(8_000_000 / object.width),
                    Number(event.target.value) || min,
                  ),
                );
                change((draft) => {
                  draft.height = value;
                });
              }}
            />
          </label>
          <dl>
            <div>
              <dt>笔迹</dt>
              <dd>{object.strokes.length}</dd>
            </div>
            <div>
              <dt>文字槽</dt>
              <dd>{object.slots.length}</dd>
            </div>
          </dl>
          {object.background && <p className="ink-legacy-note">旧图片底图</p>}
          <button
            type="button"
            className="ink-add-slot"
            onClick={() =>
              addSlot({
                x: 20,
                y: Math.min(object.height - 48, 20 + object.slots.length * 52),
                pressure: 0.5,
              })
            }
          >
            <Plus size={14} />
            添加文字槽
          </button>
          {selectedSlot && (
            <>
              <label>
                名称
                <input
                  aria-label="文字槽名称"
                  value={selectedSlot.label}
                  onChange={(event) =>
                    change((draft) => {
                      const slot = draft.slots.find(
                        (slot) => slot.id === selected,
                      );
                      if (slot) slot.label = event.target.value;
                    })
                  }
                />
              </label>
              <label>
                文字
                <textarea
                  aria-label="所选文字槽内容"
                  value={selectedSlot.text}
                  onChange={(event) => {
                    if (!editBefore.current)
                      editBefore.current = clone(current.current);
                    updateSlotText(selectedSlot.id, event.target.value);
                  }}
                  onBlur={() => {
                    if (editBefore.current) {
                      remember(editBefore.current);
                      editBefore.current = null;
                      tick((value) => value + 1);
                    }
                  }}
                />
              </label>
              <div className="ink-slot-size">
                <label>
                  宽度
                  <input
                    type="number"
                    aria-label="文字槽宽度"
                    min={16}
                    max={object.width - selectedSlot.x}
                    value={Math.round(selectedSlot.width)}
                    onChange={(event) =>
                      change((draft) => {
                        const slot = draft.slots.find(
                          (item) => item.id === selected,
                        );
                        if (!slot) return;
                        slot.width = Math.max(
                          16,
                          Math.min(
                            draft.width - slot.x,
                            Number(event.target.value) || 16,
                          ),
                        );
                        Object.assign(
                          slot,
                          growInkSlot(
                            slot,
                            Math.min(4096, Math.floor(8_000_000 / draft.width)),
                          ),
                        );
                        draft.height = Math.max(
                          draft.height,
                          slot.y + slot.height,
                        );
                      })
                    }
                  />
                </label>
                <label>
                  字号
                  <input
                    type="number"
                    aria-label="文字槽字号"
                    min={8}
                    max={120}
                    value={selectedSlot.fontSize}
                    onChange={(event) =>
                      change((draft) => {
                        const slot = draft.slots.find(
                          (item) => item.id === selected,
                        );
                        if (!slot) return;
                        slot.fontSize = Math.max(
                          8,
                          Math.min(120, Number(event.target.value) || 8),
                        );
                        Object.assign(
                          slot,
                          growInkSlot(
                            slot,
                            Math.min(4096, Math.floor(8_000_000 / draft.width)),
                          ),
                        );
                        draft.height = Math.max(
                          draft.height,
                          slot.y + slot.height,
                        );
                      })
                    }
                  />
                </label>
              </div>
              <button
                type="button"
                className="ink-delete-slot"
                onClick={() => {
                  change((draft) => {
                    draft.slots = draft.slots.filter(
                      (slot) => slot.id !== selected,
                    );
                  });
                  setSelected(null);
                }}
              >
                <Trash2 size={14} />
                删除文字槽
              </button>
            </>
          )}
        </aside>
      </div>
      {error && (
        <p className="ink-editor-error" role="alert">
          {error}
        </p>
      )}
      <div className="ink-editor-footer">
        <span>
          {object.width} × {object.height}
        </span>
        <div>
          <button type="button" onClick={onCancel}>
            <X size={15} />
            取消
          </button>
          <button type="button" className="ink-editor-save" onClick={save}>
            <Check size={15} />
            写入文档
          </button>
        </div>
      </div>
    </section>
  );
}
