import {
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type PointerEvent as ReactPointerEvent,
} from "react";
import {
  ArrowRight,
  Copy,
  FileJson,
  Layers,
  Link2,
  Minus,
  Paintbrush,
  Pencil,
  Plus,
  Redo2,
  Shapes,
  Trash2,
  Type,
  Undo2,
} from "lucide-react";
import {
  clone,
  uid,
  type CanvasNode,
  type ElementData,
} from "../document-core/contracts.js";
import {
  duplicateObject,
  elementText,
  leafOf,
  makeSymbol,
  semanticOf,
} from "../document-core/objects.js";
import { inkOf } from "../document-core/ink-object.js";
import { withoutAnnotationAnchors } from "../document-core/annotation-anchors.js";
import {
  canvasAnchorRange,
  canvasText,
  changeCanvasText,
  isCanvasText,
  type CanvasTextEdit,
} from "../document-core/canvas-text.js";
import type { DocumentEditorPresentation } from "./presentation.js";
import {
  createDocumentEditorInteractionState,
  type DocumentEditorInteractionState,
} from "./interaction-state.js";
import "./canvas-workspace.css";

export interface CanvasSelection {
  nodeId?: string;
  start?: number;
  end?: number;
  quote?: string;
  fingerprint?: string;
  point: { x: number; y: number };
}
export interface CanvasObjectHit {
  element: ElementData;
  nodeId: string;
  point: { x: number; y: number };
  bounds: { left: number; top: number; width: number; height: number };
}
export interface CanvasLocateRequest {
  token: number;
  nodeId: string;
  anchorId?: string;
}

export interface CanvasWorkspaceDraft {
  selected: string | null;
  zoom: number;
  textSelections: Record<
    string,
    { start: number; end: number; direction: "forward" | "backward" | "none" }
  >;
  scrollLeft: number;
  scrollTop: number;
}

export type CanvasWorkspaceInteractionState = DocumentEditorInteractionState;

export function createCanvasWorkspaceInteractionState(): CanvasWorkspaceInteractionState {
  return createDocumentEditorInteractionState();
}

function CanvasTextInput({
  node,
  canEdit,
  onChange,
  onSelect,
  initialSelection,
  interactionState,
}: {
  node: CanvasNode;
  canEdit: boolean;
  onChange: (content: ElementData, height: number) => void;
  onSelect: (input: HTMLTextAreaElement, content?: ElementData) => void;
  initialSelection?: CanvasWorkspaceDraft["textSelections"][string] | undefined;
  interactionState: CanvasWorkspaceInteractionState;
}) {
  const input = useRef<HTMLTextAreaElement>(null),
    edit = useRef<CanvasTextEdit | null>(null),
    composition = useRef<{ start: number; end: number } | null>(null);
  const restoredSelection = useRef(initialSelection);
  const [compositionKey] = useState(() => uid("canvas-input"));
  useEffect(() => {
    const target = input.current;
    if (!target) return;
    const before = (event: InputEvent) => {
      const range =
        event.inputType.includes("Composition") && composition.current
          ? composition.current
          : { start: target.selectionStart, end: target.selectionEnd };
      edit.current = {
        ...range,
        inputType: event.inputType,
        before: target.value,
      };
    };
    target.addEventListener("beforeinput", before);
    return () => {
      target.removeEventListener("beforeinput", before);
      interactionState.setComposing(compositionKey, false);
    };
  }, [compositionKey, interactionState]);
  useLayoutEffect(() => {
    const selection = restoredSelection.current;
    if (selection)
      input.current?.setSelectionRange(
        selection.start,
        selection.end,
        selection.direction,
      );
  }, []);
  return (
    <textarea
      ref={input}
      aria-label="画布文字"
      readOnly={!canEdit}
      value={canvasText(node.content)}
      style={{ height: Math.max(node.height - 22, 64) }}
      onCompositionStart={(event) => {
        composition.current = {
          start: event.currentTarget.selectionStart,
          end: event.currentTarget.selectionEnd,
        };
        interactionState.setComposing(compositionKey, true);
      }}
      onCompositionEnd={() => {
        composition.current = null;
        interactionState.setComposing(compositionKey, false);
      }}
      onSelect={(event) => onSelect(event.currentTarget)}
      onChange={(event) => {
        if (!canEdit) return;
        const delta = edit.current;
        edit.current = null;
        const content = changeCanvasText(
          node.content,
          event.currentTarget.value,
          delta || undefined,
        );
        if (composition.current && delta)
          composition.current.end =
            delta.start +
            event.currentTarget.value.length -
            (delta.before.length - (delta.end - delta.start));
        onChange(
          content,
          Math.max(node.height, event.currentTarget.scrollHeight + 24),
        );
        onSelect(event.currentTarget, content);
      }}
      onBlur={(event) => onSelect(event.currentTarget)}
    />
  );
}

export interface CanvasWorkspaceProps {
  nodes: CanvasNode[];
  canEdit: boolean;
  canUndo: boolean;
  canRedo: boolean;
  annotationIds?: string[];
  presentation?: DocumentEditorPresentation;
  initialDraft?: CanvasWorkspaceDraft;
  onDraftChange?: (draft: CanvasWorkspaceDraft) => void;
  interactionState?: CanvasWorkspaceInteractionState;
  locateRequest?: CanvasLocateRequest | null;
  onChange: (nodes: CanvasNode[], group?: string) => void;
  onSemantic: (node?: CanvasNode) => void;
  onInk: (node?: CanvasNode) => void;
  onSelectionChange: (selection: CanvasSelection) => void;
  onAnnotation: () => void;
  onLeafOpen: (id: string) => void;
  onObjectDoubleClick: (hit: CanvasObjectHit) => void;
  onInspect: () => void;
  onUndo: () => void;
  onRedo: () => void;
}

export function CanvasWorkspace({
  nodes,
  canEdit: permission,
  canUndo,
  canRedo,
  annotationIds = [],
  locateRequest,
  presentation = "full",
  initialDraft,
  onDraftChange,
  interactionState: providedInteractionState,
  onChange: onNodesChange,
  onSemantic,
  onInk,
  onSelectionChange,
  onAnnotation,
  onLeafOpen,
  onObjectDoubleClick,
  onInspect,
  onUndo,
  onRedo,
}: CanvasWorkspaceProps) {
  const canEdit = permission && presentation !== "read",
    canStructure = canEdit && presentation === "full";
  const onChange = (next: CanvasNode[], group?: string) => {
    if (
      canEdit &&
      (presentation === "full" || group?.startsWith("canvas-text:"))
    )
      onNodesChange(next, group);
  };
  const [selected, setSelected] = useState<string | null>(
      initialDraft?.selected || null,
    ),
    [zoom, setZoom] = useState(initialDraft?.zoom ?? 0.85);
  const [textSelections, setTextSelections] = useState<
    CanvasWorkspaceDraft["textSelections"]
  >(() => clone(initialDraft?.textSelections || {}));
  const [scrollPosition, setScrollPosition] = useState(() => ({
    left: initialDraft?.scrollLeft || 0,
    top: initialDraft?.scrollTop || 0,
  }));
  const restoredScrollPosition = useRef(scrollPosition);
  const [interactionState] = useState(
    () => providedInteractionState || createCanvasWorkspaceInteractionState(),
  );
  const draftListener = useRef(onDraftChange);
  draftListener.current = onDraftChange;
  const [moving, setMoving] = useState<{
    id: string;
    x: number;
    y: number;
  } | null>(null);
  const drag = useRef<{
    id: string;
    clientX: number;
    clientY: number;
    x: number;
    y: number;
  } | null>(null);
  const scroll = useRef<HTMLDivElement>(null),
    plane = useRef<HTMLDivElement>(null);
  const locatedToken = useRef<number | null>(null);
  const liveDraft = useRef<CanvasWorkspaceDraft>({
    selected,
    zoom,
    textSelections,
    scrollLeft: scrollPosition.left,
    scrollTop: scrollPosition.top,
  });
  liveDraft.current = {
    selected,
    zoom,
    textSelections,
    scrollLeft: scrollPosition.left,
    scrollTop: scrollPosition.top,
  };
  useLayoutEffect(
    () =>
      interactionState.registerProjectionCapture(() => {
        const snapshot = clone(liveDraft.current);
        for (const node of plane.current?.querySelectorAll<HTMLElement>(
          "[data-canvas-node]",
        ) || []) {
          const input = node.querySelector("textarea"),
            id = node.dataset.canvasNode;
          if (input && id)
            snapshot.textSelections[id] = {
              start: input.selectionStart,
              end: input.selectionEnd,
              direction: input.selectionDirection,
            };
        }
        if (scroll.current) {
          snapshot.scrollLeft = scroll.current.scrollLeft;
          snapshot.scrollTop = scroll.current.scrollTop;
        }
        draftListener.current?.(snapshot);
      }),
    [interactionState],
  );
  useLayoutEffect(() => {
    if (scroll.current) {
      scroll.current.scrollLeft = restoredScrollPosition.current.left;
      scroll.current.scrollTop = restoredScrollPosition.current.top;
    }
  }, []);
  useLayoutEffect(() => {
    draftListener.current?.({
      selected,
      zoom,
      textSelections: clone(textSelections),
      scrollLeft: scrollPosition.left,
      scrollTop: scrollPosition.top,
    });
  }, [selected, zoom, textSelections, scrollPosition]);
  const current = nodes.find((n) => n.id === selected);
  const visible = nodes.map((n) =>
    moving?.id === n.id ? { ...n, x: moving.x, y: moving.y } : n,
  );
  const width = Math.max(1200, ...visible.map((n) => n.x + n.width + 160));
  const height = Math.max(850, ...visible.map((n) => n.y + n.height + 160));
  const update = (patch: Partial<CanvasNode>, group?: string) => {
    if (canEdit && current)
      onChange(
        nodes.map((n) => (n.id === current.id ? { ...n, ...patch } : n)),
        group,
      );
  };
  const select = (node: CanvasNode) => {
    setSelected(node.id);
    onSelectionChange({
      nodeId: node.id,
      point: { x: node.x, y: node.y },
      fingerprint: JSON.stringify(node.content),
    });
  };
  const selectText = (node: CanvasNode, input: HTMLTextAreaElement) => {
    setTextSelections((current) => ({
      ...current,
      [node.id]: {
        start: input.selectionStart,
        end: input.selectionEnd,
        direction: input.selectionDirection,
      },
    }));
    setSelected(node.id);
    onSelectionChange({
      nodeId: node.id,
      start: input.selectionStart,
      end: input.selectionEnd,
      quote: input.value.slice(input.selectionStart, input.selectionEnd),
      fingerprint: JSON.stringify(node.content),
      point: { x: node.x, y: node.y },
    });
  };
  const clear = (event: ReactPointerEvent) => {
    if (event.target !== event.currentTarget) return;
    const rect = plane.current?.getBoundingClientRect();
    setSelected(null);
    onSelectionChange({
      point: {
        x: Math.max(0, (event.clientX - (rect?.left || 0)) / zoom),
        y: Math.max(0, (event.clientY - (rect?.top || 0)) / zoom),
      },
    });
  };
  const add = (content: ElementData, w: number, h: number) => {
    if (!canEdit || nodes.length >= 1000) return;
    const node: CanvasNode = {
      id: uid("canvas-node"),
      x: Math.round((scroll.current?.scrollLeft || 0) / zoom + 70),
      y: Math.round(
        (scroll.current?.scrollTop || 0) / zoom + 70 + (nodes.length % 4) * 30,
      ),
      width: w,
      height: h,
      content,
    };
    onChange([...nodes, node]);
    select(node);
  };
  useEffect(() => {
    if (!locateRequest) {
      locatedToken.current = null;
      return;
    }
    if (locatedToken.current === locateRequest.token) return;
    locatedToken.current = locateRequest.token;
    const node = nodes.find((n) => n.id === locateRequest.nodeId);
    if (!node) return;
    setSelected(node.id);
    const target = Array.from(
      plane.current?.querySelectorAll<HTMLElement>("[data-canvas-node]") || [],
    ).find((el) => el.dataset.canvasNode === node.id);
    target?.scrollIntoView({ block: "center", inline: "center" });
    const input = target?.querySelector("textarea");
    if (input && locateRequest.anchorId) {
      const range = canvasAnchorRange(node.content, locateRequest.anchorId);
      if (range) {
        input.focus({ preventScroll: true });
        input.setSelectionRange(range.start, range.end);
      }
    } else target?.focus({ preventScroll: true });
  }, [locateRequest, nodes]);
  return (
    <section
      className="canvas-workspace"
      aria-label="独立无限画布"
      data-presentation={presentation}
      onKeyDown={(event) => {
        if (
          (event.ctrlKey || event.metaKey) &&
          ["z", "y"].includes(event.key.toLowerCase())
        ) {
          event.preventDefault();
          if (canEdit) {
            if (event.key.toLowerCase() === "y" || event.shiftKey) {
              if (canRedo) onRedo();
            } else if (canUndo) onUndo();
          }
        }
      }}
    >
      {presentation === "full" && (
        <div className="canvas-toolbar">
          <fieldset disabled={!canEdit} aria-label="画布编辑命令">
            <button
              type="button"
              title="撤销"
              aria-label="撤销"
              disabled={!canUndo}
              onClick={onUndo}
            >
              <Undo2 size={16} />
            </button>
            <button
              type="button"
              title="重做"
              aria-label="重做"
              disabled={!canRedo}
              onClick={onRedo}
            >
              <Redo2 size={16} />
            </button>
            <span className="canvas-divider" />
            <button
              type="button"
              onClick={() =>
                add({ id: uid("text"), value: "新的记录" }, 260, 100)
              }
            >
              <Type size={17} />
              文字
            </button>
            <button type="button" onClick={() => onSemantic()}>
              <Shapes size={17} />
              语义块
            </button>
            <button type="button" onClick={() => onInk()}>
              <Paintbrush size={17} />
              手写图
            </button>
            <button type="button" onClick={() => add(makeSymbol("→"), 110, 50)}>
              <ArrowRight size={17} />
              箭头
            </button>
            <button
              type="button"
              onMouseDown={(e) => e.preventDefault()}
              onClick={onAnnotation}
            >
              <Link2 size={17} />
              注释活页本
            </button>
          </fieldset>
          <div className="canvas-toolbar-end">
            <button type="button" onClick={onInspect}>
              <FileJson size={17} />
              真实内容
            </button>
            <button
              type="button"
              title="缩小画布"
              aria-label="缩小画布"
              disabled={zoom <= 0.25}
              onClick={() => setZoom((v) => Math.max(0.25, v - 0.1))}
            >
              <Minus size={16} />
            </button>
            <output>{Math.round(zoom * 100)}%</output>
            <button
              type="button"
              title="放大画布"
              aria-label="放大画布"
              disabled={zoom >= 1.5}
              onClick={() => setZoom((v) => Math.min(1.5, v + 0.1))}
            >
              <Plus size={16} />
            </button>
          </div>
        </div>
      )}
      {presentation === "full" && (
        <div className="canvas-selection-tools">
          {current && (
            <>
              <Layers size={15} />
              <span title={semanticOf(current.content)?.title}>
                {semanticOf(current.content)?.title ||
                  (inkOf(current.content)
                    ? "手写图"
                    : leafOf(current.content)
                      ? "活页本引用"
                      : "画布对象")}
              </span>
              <fieldset disabled={!canEdit}>
                {semanticOf(current.content) && (
                  <button type="button" onClick={() => onSemantic(current)}>
                    <Pencil size={15} />
                    编辑语义块
                  </button>
                )}
                {(inkOf(current.content) ||
                  (current.content.extension as { kind?: string })?.kind ===
                    "yichen.ink-preview") && (
                  <button type="button" onClick={() => onInk(current)}>
                    <Paintbrush size={15} />
                    编辑手写图
                  </button>
                )}
                <label>
                  宽
                  <input
                    aria-label="画布对象宽度"
                    type="number"
                    min="40"
                    max="2000"
                    value={Math.round(current.width)}
                    onChange={(e) =>
                      update({
                        width: Math.max(
                          40,
                          Math.min(2000, Number(e.target.value) || 40),
                        ),
                      })
                    }
                  />
                </label>
                <label>
                  高
                  <input
                    aria-label="画布对象高度"
                    type="number"
                    min="40"
                    max="4000"
                    value={Math.round(current.height)}
                    onChange={(e) =>
                      update({
                        height: Math.max(
                          40,
                          Math.min(4000, Number(e.target.value) || 40),
                        ),
                      })
                    }
                  />
                </label>
                <button
                  type="button"
                  title={
                    leafOf(current.content)
                      ? "请使用引用已有活页本"
                      : "复制画布对象"
                  }
                  aria-label="复制画布对象"
                  disabled={!!leafOf(current.content)}
                  onClick={() => {
                    if (!canStructure) return;
                    const content = withoutAnnotationAnchors(
                      {
                        header: [],
                        main: [duplicateObject(current.content)],
                        footer: [],
                      },
                      annotationIds,
                    ).main[0];
                    if (!content) return;
                    const next = {
                      ...clone(current),
                      id: uid("canvas-node"),
                      x: Math.min(100000, current.x + 30),
                      y: Math.min(100000, current.y + 30),
                      content,
                    };
                    onChange([...nodes, next]);
                    select(next);
                  }}
                >
                  <Copy size={16} />
                </button>
                <button
                  type="button"
                  title="删除画布对象"
                  aria-label="删除画布对象"
                  onClick={() => {
                    onChange(nodes.filter((n) => n.id !== current.id));
                    setSelected(null);
                    onSelectionChange({
                      point: { x: current.x, y: current.y },
                    });
                  }}
                >
                  <Trash2 size={16} />
                </button>
              </fieldset>
            </>
          )}
        </div>
      )}
      <div
        className="canvas-scroll"
        ref={scroll}
        onPointerDown={clear}
        onScroll={(event) =>
          setScrollPosition({
            left: event.currentTarget.scrollLeft,
            top: event.currentTarget.scrollTop,
          })
        }
      >
        <div
          className="canvas-scaled-area"
          style={{ width: width * zoom, height: height * zoom }}
        >
          <div
            className="infinite-plane"
            ref={plane}
            style={{ width, height, transform: `scale(${zoom})` }}
            onPointerDown={clear}
          >
            {visible.map((node) => (
              <div
                key={node.id}
                data-canvas-node={node.id}
                tabIndex={-1}
                className={`canvas-node ${selected === node.id ? "selected" : ""}`}
                style={{
                  left: node.x,
                  top: node.y,
                  width: node.width,
                  minHeight: node.height,
                }}
                onPointerDown={() => select(node)}
              >
                {presentation === "full" && (
                  <button
                    type="button"
                    className="canvas-node-handle"
                    title="移动对象"
                    aria-label="移动对象"
                    disabled={!canStructure}
                    onPointerDown={(e) => {
                      if (!canStructure) return;
                      e.preventDefault();
                      e.currentTarget.setPointerCapture(e.pointerId);
                      select(node);
                      drag.current = {
                        id: node.id,
                        clientX: e.clientX,
                        clientY: e.clientY,
                        x: node.x,
                        y: node.y,
                      };
                    }}
                    onPointerMove={(e) => {
                      const d = drag.current;
                      if (!d || d.id !== node.id) return;
                      setMoving({
                        id: d.id,
                        x: Math.max(
                          0,
                          Math.min(
                            100000,
                            Math.round(d.x + (e.clientX - d.clientX) / zoom),
                          ),
                        ),
                        y: Math.max(
                          0,
                          Math.min(
                            100000,
                            Math.round(d.y + (e.clientY - d.clientY) / zoom),
                          ),
                        ),
                      });
                    }}
                    onPointerUp={() => {
                      if (moving && canEdit)
                        onChange(
                          nodes.map((n) =>
                            n.id === moving.id
                              ? { ...n, x: moving.x, y: moving.y }
                              : n,
                          ),
                        );
                      drag.current = null;
                      setMoving(null);
                    }}
                    onPointerCancel={() => {
                      drag.current = null;
                      setMoving(null);
                    }}
                  >
                    <span />
                  </button>
                )}
                {node.content.type === "image" ? (
                  <button
                    type="button"
                    className="canvas-visual"
                    title="选择图形"
                    onDoubleClick={(event) => {
                      event.preventDefault();
                      event.stopPropagation();
                      if (!canStructure) return;
                      const image = event.currentTarget.querySelector("img");
                      if (!image) return;
                      const box = image.getBoundingClientRect(),
                        w = Number(node.content.width) || image.naturalWidth,
                        h = Number(node.content.height) || image.naturalHeight;
                      const scale = Math.min(box.width / w, box.height / h),
                        bounds = {
                          left: box.left + (box.width - w * scale) / 2,
                          top: box.top + (box.height - h * scale) / 2,
                          width: w * scale,
                          height: h * scale,
                        };
                      onObjectDoubleClick({
                        element: node.content,
                        nodeId: node.id,
                        point: {
                          x: (event.clientX - bounds.left) / scale,
                          y: (event.clientY - bounds.top) / scale,
                        },
                        bounds,
                      });
                    }}
                  >
                    <img
                      draggable={false}
                      src={node.content.value}
                      alt={elementText([node.content]) || "图形"}
                      style={{ height: node.height - 22 }}
                    />
                  </button>
                ) : leafOf(node.content) ? (
                  <button
                    type="button"
                    className="canvas-leaf-pin"
                    onClick={() => {
                      const leaf = leafOf(node.content);
                      if (leaf) onLeafOpen(leaf.leafId);
                    }}
                  >
                    <Link2 size={17} />
                    <span>{elementText([node.content])}</span>
                  </button>
                ) : isCanvasText(node.content) ? (
                  <CanvasTextInput
                    node={node}
                    canEdit={
                      canEdit &&
                      (presentation === "full" || selected === node.id)
                    }
                    interactionState={interactionState}
                    initialSelection={
                      selected === node.id ? textSelections[node.id] : undefined
                    }
                    onSelect={(input, content) =>
                      selectText(content ? { ...node, content } : node, input)
                    }
                    onChange={(content, height) =>
                      onChange(
                        nodes.map((n) =>
                          n.id === node.id ? { ...n, height, content } : n,
                        ),
                        `canvas-text:${node.id}`,
                      )
                    }
                  />
                ) : (
                  <div className="canvas-opaque-text">
                    {elementText([node.content])}
                  </div>
                )}
              </div>
            ))}
          </div>
        </div>
      </div>
      {presentation === "full" && (
        <footer className="canvas-status">
          <span>无限画布</span>
          <span>{nodes.length} 个对象</span>
          <span>
            {Math.round(width)} × {Math.round(height)} px
          </span>
        </footer>
      )}
    </section>
  );
}
