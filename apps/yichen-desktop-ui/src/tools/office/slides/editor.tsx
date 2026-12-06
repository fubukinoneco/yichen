import Konva from "konva";
import {
  AlignCenter,
  AlignLeft,
  AlignRight,
  ArrowDown,
  ArrowDownToLine,
  ArrowUp,
  ArrowUpToLine,
  Bold,
  ChevronLeft,
  ChevronRight,
  Copy,
  Ellipse,
  ImagePlus,
  Italic,
  Layers,
  Minus,
  PanelLeft,
  PanelRight,
  Play,
  Plus,
  Redo2,
  Square,
  Trash2,
  Type,
  Underline,
  Undo2,
  X,
} from "lucide-react";
import type React from "react";
import { useEffect, useId, useInsertionEffect, useRef, useState } from "react";
import { createRoot, type Root } from "react-dom/client";
import { installComponentStyleSheet } from "../../../components/component-style-loader.js";
import type {
  DeckElement,
  DeckPage,
  NativeDeckDocument,
  OfficeEditorFactory,
  OfficeEditorPresentation,
} from "../contracts/index.js";
import { OFFICE_BUDGETS } from "../contracts/models.js";
import { getRasterDimensions } from "./assets.js";
import {
  createDeckDocument,
  DeckController,
  validateDeckDocument,
} from "./controller.js";
import slidesCss from "./slides.css?inline";

const toolNames: Record<string, string> = {
  Undo: "撤销",
  Redo: "重做",
  "Add text": "添加文本",
  "Insert image": "插入图片",
  Rectangle: "矩形",
  Ellipse: "椭圆",
  Line: "线条",
  "Duplicate selected objects": "复制所选对象",
  "Delete selected objects": "删除所选对象",
  "Start presentation": "开始放映",
  "Add slide": "添加幻灯片",
  "Duplicate slide": "复制幻灯片",
  "Delete slide": "删除幻灯片",
  "Move slide up": "幻灯片前移",
  "Move slide down": "幻灯片后移",
  "Align left": "左对齐",
  "Align center": "水平居中",
  "Align right": "右对齐",
  "Align top": "顶端对齐",
  "Align middle": "垂直居中",
  "Align bottom": "底端对齐",
  "Bring to front": "置于顶层",
  "Bring forward": "上移一层",
  "Send backward": "下移一层",
  "Send to back": "置于底层",
  "Edit text": "编辑文本",
  Bold: "加粗",
  Italic: "斜体",
  Underline: "下划线",
  "Previous slide": "上一页",
  "Next slide": "下一页",
  "End presentation": "结束放映",
  "Toggle slides": "幻灯片导航",
  "Toggle properties": "属性与备注",
};
function ToolbarButton({
  name,
  icon: Icon,
  onClick,
  disabled = false,
  active = false,
  toggle = false,
  text = false,
}: {
  name: string;
  icon: React.ElementType;
  onClick: () => void;
  disabled?: boolean;
  active?: boolean;
  toggle?: boolean;
  text?: boolean;
}) {
  return (
    <button
      type="button"
      aria-label={name}
      title={toolNames[name] ?? name}
      disabled={disabled}
      aria-pressed={toggle ? active : active || undefined}
      onClick={onClick}
    >
      <Icon size={17} aria-hidden="true" />
      {text && <span>{toolNames[name] ?? name}</span>}
    </button>
  );
}

function useController(controller: DeckController) {
  const [, refresh] = useState(0);
  useEffect(
    () => controller.subscribe(() => refresh((value) => value + 1)),
    [controller],
  );
  return controller.getState();
}

function ElementPreview({
  el,
  document,
}: {
  el: DeckElement;
  document: NativeDeckDocument;
}) {
  const style: React.CSSProperties = {
    position: "absolute",
    left: `${(el.x / document.model.width) * 100}%`,
    top: `${(el.y / document.model.height) * 100}%`,
    width: `${(el.width / document.model.width) * 100}%`,
    height: `${(el.height / document.model.height) * 100}%`,
    transformOrigin: "center",
    transform: `rotate(${el.rotation}deg)`,
    opacity: el.opacity,
    overflow: "hidden",
  };
  if (el.type === "image") {
    const asset = document.assets.find((a) => a.id === el.assetId);
    return asset ? (
      <img
        alt=""
        style={{ ...style, objectFit: el.fit }}
        src={`data:${asset.mime};base64,${asset.dataBase64}`}
      />
    ) : null;
  }
  if (el.type === "shape")
    return (
      <div
        style={{
          ...style,
          background: el.shape === "line" ? el.stroke : el.fill,
          border:
            el.shape === "line"
              ? undefined
              : `${Math.max(0.5, el.strokeWidth * 0.2)}px solid ${el.stroke}`,
          borderRadius: el.shape === "ellipse" ? "50%" : 0,
        }}
      />
    );
  return (
    <div
      style={{
        ...style,
        color: el.color,
        fontFamily: el.fontFamily,
        fontSize: `${(el.fontSize / document.model.width) * 130}px`,
        lineHeight: 1.1,
        fontWeight: el.bold ? 700 : 400,
        fontStyle: el.italic ? "italic" : "normal",
        textAlign: el.align,
        whiteSpace: "pre-wrap",
      }}
    >
      {el.text}
    </div>
  );
}

function PagePreview({
  page,
  document,
}: {
  page: DeckPage;
  document: NativeDeckDocument;
}) {
  return (
    <div
      className="deck-thumbnail"
      style={{
        aspectRatio: `${document.model.width}/${document.model.height}`,
        background: page.background,
      }}
    >
      {page.elements.map((el) => (
        <ElementPreview key={el.id} el={el} document={document} />
      ))}
    </div>
  );
}

function CanvasSurface({
  controller,
  playing = false,
}: {
  controller: DeckController;
  playing?: boolean;
}) {
  const state = useController(controller),
    document = controller.read(),
    page = controller.page();
  const shell = useRef<HTMLDivElement>(null),
    host = useRef<HTMLDivElement>(null),
    stageRef = useRef<Konva.Stage | null>(null),
    [scale, setScale] = useState(1);
  const activeText = controller.activeText(),
    editingElement = activeText
      ? page.elements.find((el) => el.id === activeText.elementId)
      : null;
  useEffect(() => {
    if (!host.current || !shell.current) return;
    const stage = new Konva.Stage({
      container: host.current,
      width: document.model.width,
      height: document.model.height,
    });
    stageRef.current = stage;
    const resize = () => {
      if (!shell.current) return;
      const next = Math.min(
        (shell.current.clientWidth - 32) / document.model.width,
        (shell.current.clientHeight - 32) / document.model.height,
        playing ? 3 : 1.5,
      );
      const safe = Math.max(0.08, next);
      stage.size({
        width: document.model.width * safe,
        height: document.model.height * safe,
      });
      stage.scale({ x: safe, y: safe });
      setScale(safe);
    };
    const observer = new ResizeObserver(resize);
    observer.observe(shell.current);
    resize();
    return () => {
      observer.disconnect();
      stage.destroy();
      stageRef.current = null;
    };
  }, [document.model.width, document.model.height, playing]);
  useEffect(() => {
    const stage = stageRef.current;
    if (!stage) return;
    stage.destroyChildren();
    const layer = new Konva.Layer();
    stage.add(layer);
    layer.add(
      new Konva.Rect({
        x: 0,
        y: 0,
        width: document.model.width,
        height: document.model.height,
        fill: page.background,
        listening: false,
      }),
    );
    const nodes: Konva.Node[] = [],
      token = { alive: true };
    for (const el of page.elements) {
      const common = { x: 0, y: 0, width: el.width, height: el.height };
      const node = new Konva.Group({
        id: el.id,
        x: el.x + el.width / 2,
        y: el.y + el.height / 2,
        offsetX: el.width / 2,
        offsetY: el.height / 2,
        width: el.width,
        height: el.height,
        rotation: el.rotation,
        opacity: editingElement?.id === el.id ? 0.12 : el.opacity,
        draggable: !state.readOnly && !playing && !state.composing,
      });
      node.add(new Konva.Rect({ ...common, fill: "rgba(0,0,0,0)" }));
      if (el.type === "text")
        node.add(
          new Konva.Text({
            ...common,
            text: el.text,
            fontFamily: el.fontFamily,
            fontSize: el.fontSize,
            fill: el.color,
            fontStyle:
              `${el.bold ? "bold" : ""} ${el.italic ? "italic" : ""}`.trim() ||
              "normal",
            textDecoration: el.underline ? "underline" : "",
            align: el.align,
            verticalAlign: el.verticalAlign,
            wrap: "word",
            lineHeight: 1.15,
            padding: 0,
          }),
        );
      else if (el.type === "shape") {
        const options = {
          ...common,
          ...(el.fill === "transparent" ? {} : { fill: el.fill }),
          ...(el.stroke === "transparent" ? {} : { stroke: el.stroke }),
          strokeWidth: el.strokeWidth,
        };
        node.add(
          el.shape === "ellipse"
            ? new Konva.Ellipse({
                ...options,
                x: el.width / 2,
                y: el.height / 2,
                radiusX: el.width / 2,
                radiusY: el.height / 2,
              })
            : el.shape === "line"
              ? new Konva.Line({
                  ...common,
                  points: [0, 0, el.width, el.height],
                  stroke: el.stroke,
                  strokeWidth: Math.max(1, el.strokeWidth),
                })
              : new Konva.Rect(options),
        );
      } else {
        const shape = new Konva.Image({ ...common, image: undefined });
        node.add(shape);
        const asset = document.assets.find((a) => a.id === el.assetId);
        if (asset) {
          const image = new Image();
          image.onload = () => {
            if (!token.alive) return;
            shape.image(image);
            const ratio =
              el.fit === "cover"
                ? Math.max(el.width / image.width, el.height / image.height)
                : Math.min(el.width / image.width, el.height / image.height);
            if (el.fit === "contain") {
              const width = image.width * ratio,
                height = image.height * ratio;
              shape.size({ width, height });
              shape.position({
                x: (el.width - width) / 2,
                y: (el.height - height) / 2,
              });
            } else {
              const cropW = el.width / ratio,
                cropH = el.height / ratio;
              shape.crop({
                x: (image.width - cropW) / 2,
                y: (image.height - cropH) / 2,
                width: cropW,
                height: cropH,
              });
            }
            layer.batchDraw();
          };
          image.src = `data:${asset.mime};base64,${asset.dataBase64}`;
        }
      }
      layer.add(node);
      if (controller.selectedIds.includes(el.id)) nodes.push(node);
      node.on("click tap", (event) => {
        if (playing) return;
        if (state.composing) return;
        controller.finishText();
        const shift = (event.evt as MouseEvent).shiftKey;
        controller.select(
          shift
            ? controller.selectedIds.includes(el.id)
              ? controller.selectedIds.filter((id) => id !== el.id)
              : [...controller.selectedIds, el.id]
            : [el.id],
        );
        if (
          (event.evt as MouseEvent).detail >= 2 &&
          el.type === "text" &&
          !state.readOnly
        )
          controller.beginText(el.id);
      });
      node.on("dblclick dbltap", () => {
        if (el.type === "text" && !state.readOnly && !playing) {
          controller.select([el.id]);
          controller.beginText(el.id);
        }
      });
      node.on("dragend", () => {
        controller.updatePage((p) => ({
          ...p,
          elements: p.elements.map((current) =>
            current.id === el.id
              ? {
                  ...current,
                  x: node.x() - el.width / 2,
                  y: node.y() - el.height / 2,
                }
              : current,
          ),
        }));
      });
    }
    if (!state.readOnly && !playing && !editingElement && nodes.length) {
      const transformer = new Konva.Transformer({
        nodes,
        rotateEnabled: true,
        flipEnabled: false,
        keepRatio: false,
        boundBoxFunc: (old, next) =>
          next.width < 2 || next.height < 2 ? old : next,
        borderStroke: "#247c74",
        anchorStroke: "#247c74",
        anchorSize: 9,
        padding: 3,
      });
      transformer.on("transformend", () => {
        const geometry = new Map(
          nodes.map((node) => {
            const source = page.elements.find((el) => el.id === node.id())!,
              width = Math.max(1, source.width * Math.abs(node.scaleX())),
              height = Math.max(1, source.height * Math.abs(node.scaleY()));
            return [
              source.id,
              {
                x: node.x() - width / 2,
                y: node.y() - height / 2,
                width,
                height,
                rotation: node.rotation(),
              },
            ] as const;
          }),
        );
        controller.updatePage((p) => ({
          ...p,
          elements: p.elements.map((el) =>
            geometry.has(el.id) ? { ...el, ...geometry.get(el.id)! } : el,
          ),
        }));
      });
      layer.add(transformer);
    }
    stage.off("click tap");
    stage.on("click tap", (event) => {
      if (event.target === stage && !playing && !state.composing) {
        controller.finishText();
        controller.select([]);
      }
    });
    layer.draw();
    return () => {
      token.alive = false;
    };
  });
  const textRef = useRef<HTMLTextAreaElement>(null);
  useEffect(() => {
    if (!activeText || !textRef.current) return;
    const input = textRef.current;
    const selection = activeText.buffer.getSelection();
    input.focus();
    input.setSelectionRange(
      selection.start,
      selection.end,
      selection.direction,
    );
  }, [activeText]);
  return (
    <div
      ref={shell}
      className="deck-canvas-shell"
      data-testid="deck-canvas-shell"
    >
      <div
        className="deck-page-frame"
        style={{
          width: document.model.width * scale,
          height: document.model.height * scale,
        }}
      >
        <div ref={host} />
        {editingElement?.type === "text" && activeText && !playing && (
          <textarea
            ref={textRef}
            data-testid="deck-text-input"
            aria-label="Slide text"
            className="deck-text-input"
            value={activeText.buffer.getSnapshot().content.text}
            style={{
              left: editingElement.x * scale,
              top: editingElement.y * scale,
              width: editingElement.width * scale,
              height: editingElement.height * scale,
              fontFamily: editingElement.fontFamily,
              fontSize: editingElement.fontSize * scale,
              color: editingElement.color,
              textAlign: editingElement.align,
              fontWeight: editingElement.bold ? 700 : 400,
              fontStyle: editingElement.italic ? "italic" : "normal",
              textDecoration: editingElement.underline ? "underline" : "none",
              transform: `rotate(${editingElement.rotation}deg)`,
            }}
            onCompositionStart={() => controller.setComposing(true)}
            onCompositionEnd={(event) => {
              activeText.buffer.replaceText(event.currentTarget.value);
              controller.setComposing(false);
            }}
            onChange={(event) =>
              activeText.buffer.replaceText(event.target.value, {
                start: event.target.selectionStart,
                end: event.target.selectionEnd,
                direction: event.target.selectionDirection,
              })
            }
            onSelect={(event) =>
              activeText.buffer.setSelection({
                start: event.currentTarget.selectionStart,
                end: event.currentTarget.selectionEnd,
                direction: event.currentTarget.selectionDirection,
              })
            }
            onBlur={() => {
              if (!activeText.buffer.isComposing()) controller.finishText();
            }}
            onKeyDown={(event) => {
              if (event.key === "Escape" && !event.nativeEvent.isComposing) {
                event.stopPropagation();
                controller.finishText();
              }
              if (
                (event.ctrlKey || event.metaKey) &&
                event.key.toLowerCase() === "z"
              ) {
                event.preventDefault();
                event.stopPropagation();
                event.shiftKey ? controller.redo() : controller.undo();
              }
            }}
          />
        )}
      </div>
    </div>
  );
}

function DeckView({
  controller,
  presentation,
}: {
  controller: DeckController;
  presentation: OfficeEditorPresentation;
}) {
  useInsertionEffect(
    () =>
      installComponentStyleSheet(
        "yichen.text_editor.office.deck.v1",
        slidesCss,
      ),
    [],
  );
  const state = useController(controller),
    doc = controller.read(),
    page = controller.page(),
    selected = page.elements.find((el) =>
      controller.selectedIds.includes(el.id),
    );
  if (!doc.model.pages[0]) throw new Error("deck.page_not_found");
  const [error, setError] = useState(""),
    [playing, setPlaying] = useState(false),
    file = useRef<HTMLInputElement>(null);
  const [ribbon, setRibbon] = useState<"start" | "insert" | "view">("start");
  const [slidesVisible, setSlidesVisible] = useState(true);
  const [propertiesVisible, setPropertiesVisible] = useState(false);
  const [narrow, setNarrow] = useState(false);
  const root = useRef<HTMLElement>(null);
  const ribbonId = useId();
  useEffect(() => {
    const element = root.current;
    if (!element) return;
    let wasNarrow = false;
    const update = () => {
      const next = element.clientWidth <= 900;
      setNarrow(next);
      if (next && !wasNarrow) { setSlidesVisible(false); setPropertiesVisible(false); }
      wasNarrow = next;
    };
    const observer = new ResizeObserver(update);
    observer.observe(element); update();
    return () => observer.disconnect();
  }, []);
  const toggleSlides = () => { setSlidesVisible((value) => !value); if (narrow) setPropertiesVisible(false); };
  const toggleProperties = () => { setPropertiesVisible((value) => !value); if (narrow) setSlidesVisible(false); };
  const run = (action: () => void) => {
    try {
      action();
      setError("");
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    }
  };
  const disabled = state.readOnly || state.composing;
  const addImage = async (picked: File | undefined) => {
    if (!picked || disabled) return;
    try {
      if (
        !["image/png", "image/jpeg", "image/webp"].includes(picked.type) ||
        picked.size > OFFICE_BUDGETS.maxAssetBytes
      )
        throw new Error("请选择不超过 8 MiB 的 PNG、JPEG 或 WebP 图片。");
      const bytes = new Uint8Array(await picked.arrayBuffer());
      getRasterDimensions(
        bytes,
        picked.type as "image/png" | "image/jpeg" | "image/webp",
      );
      const bitmap = await createImageBitmap(picked);
      const ratio = Math.min(1, 480 / bitmap.width, 320 / bitmap.height),
        width = bitmap.width * ratio,
        height = bitmap.height * ratio;
      bitmap.close();
      let binary = "";
      for (let at = 0; at < bytes.length; at += 16384)
        binary += String.fromCharCode(...bytes.subarray(at, at + 16384));
      const assetId = `image-${crypto.randomUUID()}`,
        id = `image-${crypto.randomUUID()}`;
      controller.change((value) => ({
        ...value,
        assets: [
          ...value.assets,
          {
            id: assetId,
            mime: picked.type as "image/png" | "image/jpeg" | "image/webp",
            dataBase64: btoa(binary),
            byteLength: bytes.length,
          },
        ],
        model: {
          ...value.model,
          pages: value.model.pages.map((p) =>
            p.id !== controller.pageId
              ? p
              : {
                  ...p,
                  elements: [
                    ...p.elements,
                    {
                      id,
                      type: "image",
                      assetId,
                      x: 80,
                      y: 80,
                      width,
                      height,
                      rotation: 0,
                      opacity: 1,
                      fit: "contain",
                    },
                  ],
                },
          ),
        },
      }));
      controller.select([id]);
      setError("");
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      if (file.current) file.current.value = "";
    }
  };
  const previous = () => {
      const at = doc.model.pages.findIndex((p) => p.id === page.id),
        target = at > 0 ? doc.model.pages[at - 1] : undefined;
      if (target) controller.selectPage(target.id);
    },
    next = () => {
      const at = doc.model.pages.findIndex((p) => p.id === page.id),
        target = at >= 0 ? doc.model.pages[at + 1] : undefined;
      if (target) controller.selectPage(target.id);
    };
  // biome-ignore-start lint/a11y/noNoninteractiveTabindex: The spatial editor owns canvas keyboard commands and needs one focus entry.
  return (
    <section
      ref={root}
      className={`deck-editor ${playing ? "deck-playing" : ""}`}
      aria-label="Presentation editor"
      role="application"
      data-presentation={presentation}
      tabIndex={0}
      onKeyDown={(event) => {
        if (
          event.target instanceof HTMLInputElement ||
          event.target instanceof HTMLTextAreaElement ||
          event.target instanceof HTMLSelectElement ||
          event.nativeEvent.isComposing
        )
          return;
        if (playing) {
          if (event.key === "Escape") setPlaying(false);
          if (["ArrowRight", "PageDown", " "].includes(event.key)) {
            event.preventDefault();
            next();
          }
          if (["ArrowLeft", "PageUp"].includes(event.key)) {
            event.preventDefault();
            previous();
          }
          return;
        }
        if (disabled) return;
        if (
          (event.ctrlKey || event.metaKey) &&
          event.key.toLowerCase() === "z"
        ) {
          event.preventDefault();
          run(() => (event.shiftKey ? controller.redo() : controller.undo()));
        }
        if (
          (event.ctrlKey || event.metaKey) &&
          event.key.toLowerCase() === "d"
        ) {
          event.preventDefault();
          run(() => controller.duplicateElements());
        }
        if (["Delete", "Backspace"].includes(event.key)) {
          event.preventDefault();
          run(() => controller.deleteElements());
        }
        if (
          ["ArrowLeft", "ArrowRight", "ArrowUp", "ArrowDown"].includes(
            event.key,
          ) &&
          selected
        ) {
          event.preventDefault();
          const distance = event.shiftKey ? 10 : 1;
          run(() =>
            controller.patchElements({
              x:
                selected.x +
                (event.key === "ArrowLeft"
                  ? -distance
                  : event.key === "ArrowRight"
                    ? distance
                    : 0),
              y:
                selected.y +
                (event.key === "ArrowUp"
                  ? -distance
                  : event.key === "ArrowDown"
                    ? distance
                    : 0),
            }),
          );
        }
      }}
    >
      {!playing && (
        <>
          <header className="deck-title">
            <span>{doc.title}</span>
            <span className="deck-state">
              {state.readOnly ? "只读" : state.dirty ? "未保存" : "已保存"}
            </span>
          </header>
          <div className="deck-ribbon-tabs-row">
            <div role="tablist" aria-label="演示功能区" className="deck-ribbon-tabs">
              {(["start", "insert", "view"] as const).map((item, index, tabs) => (
                <button type="button" role="tab" key={item} id={`${ribbonId}-${item}`} aria-controls={`${ribbonId}-panel`}
                  aria-selected={ribbon === item} tabIndex={ribbon === item ? 0 : -1} onClick={() => setRibbon(item)}
                  onKeyDown={(event) => {
                    const next = event.key === "ArrowRight" ? (index + 1) % tabs.length : event.key === "ArrowLeft" ? (index + tabs.length - 1) % tabs.length
                      : event.key === "Home" ? 0 : event.key === "End" ? tabs.length - 1 : -1;
                    if (next < 0) return;
                    event.preventDefault(); event.stopPropagation(); setRibbon(tabs[next]!);
                    event.currentTarget.parentElement?.querySelectorAll<HTMLButtonElement>("[role=tab]")[next]?.focus();
                  }}>{item === "start" ? "开始" : item === "insert" ? "插入" : "视图"}</button>
              ))}
            </div>
            <div className="deck-ribbon-actions">
              <ToolbarButton name="Toggle slides" icon={PanelLeft} toggle active={slidesVisible} onClick={toggleSlides} />
              <ToolbarButton name="Toggle properties" icon={PanelRight} toggle active={propertiesVisible} onClick={toggleProperties} />
              <ToolbarButton name="Start presentation" icon={Play} disabled={state.composing} onClick={() => run(() => { controller.finishText(); setPlaying(true); })} />
            </div>
          </div>
          <div id={`${ribbonId}-panel`} role="tabpanel" aria-labelledby={`${ribbonId}-${ribbon}`} className="deck-ribbon-panel">
          <div role="toolbar" aria-label="Slide tools" className="deck-toolbar">
            {ribbon === "start" && <>
            <div className="deck-ribbon-group"><div>
            <ToolbarButton
              name="Undo"
              icon={Undo2}
              onClick={() => run(() => controller.undo())}
              disabled={disabled || !state.canUndo}
            />
            <ToolbarButton
              name="Redo"
              icon={Redo2}
              onClick={() => run(() => controller.redo())}
              disabled={disabled || !state.canRedo}
            />
            </div><small>历史</small></div>
            <div className="deck-ribbon-group"><div>
              <ToolbarButton name="Add slide" icon={Plus} disabled={disabled || doc.model.pages.length >= OFFICE_BUDGETS.maxPages} onClick={() => run(() => controller.addPage())} />
              <ToolbarButton name="Duplicate slide" icon={Copy} disabled={disabled || doc.model.pages.length >= OFFICE_BUDGETS.maxPages} onClick={() => run(() => controller.duplicatePage())} />
              <ToolbarButton name="Delete slide" icon={Trash2} disabled={disabled || doc.model.pages.length <= 1} onClick={() => run(() => controller.deletePage())} />
              <ToolbarButton name="Move slide up" icon={ArrowUp} disabled={disabled || doc.model.pages[0].id === page.id} onClick={() => run(() => controller.movePage(-1))} />
              <ToolbarButton name="Move slide down" icon={ArrowDown} disabled={disabled || doc.model.pages.at(-1)?.id === page.id} onClick={() => run(() => controller.movePage(1))} />
            </div><small>幻灯片</small></div>
            <div className="deck-ribbon-group"><div>
              <ToolbarButton name="Duplicate selected objects" icon={Copy} disabled={disabled || !selected} onClick={() => run(() => controller.duplicateElements())} />
              <ToolbarButton name="Delete selected objects" icon={Trash2} disabled={disabled || !selected} onClick={() => run(() => controller.deleteElements())} />
            </div><small>所选对象</small></div>
            </>}
            {ribbon === "insert" && <div className="deck-ribbon-group"><div>
            <ToolbarButton
              name="Add text"
              icon={Type}
              onClick={() => run(() => controller.addElement("text"))}
              disabled={disabled}
            />
            <ToolbarButton
              name="Insert image"
              icon={ImagePlus}
              onClick={() => file.current?.click()}
              disabled={disabled}
            />
            <ToolbarButton
              name="Rectangle"
              icon={Square}
              onClick={() => run(() => controller.addElement("rectangle"))}
              disabled={disabled}
            />
            <ToolbarButton
              name="Ellipse"
              icon={Ellipse}
              onClick={() => run(() => controller.addElement("ellipse"))}
              disabled={disabled}
            />
            <ToolbarButton
              name="Line"
              icon={Minus}
              onClick={() => run(() => controller.addElement("line"))}
              disabled={disabled}
            />
            </div><small>内容</small></div>}
            {ribbon === "view" && <div className="deck-ribbon-group"><div>
              <ToolbarButton name="Toggle slides" icon={PanelLeft} text toggle active={slidesVisible} onClick={toggleSlides} />
              <ToolbarButton name="Toggle properties" icon={PanelRight} text toggle active={propertiesVisible} onClick={toggleProperties} />
            </div><small>窗格</small></div>}
            <input
              ref={file}
              type="file"
              accept="image/png,image/jpeg,image/webp"
              className="deck-file-input"
              onChange={(event) => {
                void addImage(event.target.files?.[0]);
              }}
            />
          </div>
          </div>
        </>
      )}
      <div className="deck-workspace">
        {!playing && slidesVisible && (
          <nav className="deck-pages" aria-label="Slides">
            <header className="deck-panel-heading"><strong>幻灯片</strong><ToolbarButton name="关闭幻灯片导航" icon={X} onClick={() => setSlidesVisible(false)} /></header>
            {doc.model.pages.map((item, index) => (
              <button
                key={item.id}
                type="button"
                className="deck-page-select"
                aria-label={`Slide ${index + 1}: ${item.name}`}
                aria-current={item.id === page.id ? "page" : undefined}
                onClick={() => { run(() => controller.selectPage(item.id)); if (narrow) setSlidesVisible(false); }}
              >
                <PagePreview page={item} document={doc} />
                <span>
                  {index + 1}. {item.name}
                </span>
              </button>
            ))}
          </nav>
        )}
        <CanvasSurface controller={controller} playing={playing} />
        {!playing && propertiesVisible && (
          <aside className="deck-inspector" aria-label="Object properties">
            <header className="deck-panel-heading"><strong>属性与备注</strong><ToolbarButton name="关闭演示属性" icon={X} onClick={() => setPropertiesVisible(false)} /></header>
            <label>
              幻灯片名称
              <input
                aria-label="Slide name"
                disabled={disabled}
                value={page.name}
                onChange={(event) =>
                  run(() =>
                    controller.updatePage((p) => ({
                      ...p,
                      name: event.target.value,
                    })),
                  )
                }
              />
            </label>
            <label>
              背景
              <input
                type="color"
                aria-label="Slide background"
                disabled={disabled}
                value={
                  page.background === "transparent"
                    ? "#ffffff"
                    : page.background
                }
                onChange={(event) =>
                  run(() =>
                    controller.updatePage((p) => ({
                      ...p,
                      background: event.target.value,
                    })),
                  )
                }
              />
            </label>
            {selected && (
              <>
                <h3>位置与尺寸</h3>
                <div className="deck-properties-grid">
                  {(["x", "y", "width", "height", "rotation"] as const).map(
                    (key) => (
                      <label key={key}>
                        {
                          {
                            x: "X",
                            y: "Y",
                            width: "宽度",
                            height: "高度",
                            rotation: "旋转",
                          }[key]
                        }
                        <input
                          type="number"
                          aria-label={`Object ${key}`}
                          disabled={disabled}
                          value={Math.round(selected[key] * 10) / 10}
                          step={1}
                          min={
                            key === "width" || key === "height" ? 1 : undefined
                          }
                          onChange={(event) => {
                            const value = event.currentTarget.valueAsNumber;
                            if (Number.isFinite(value))
                              run(() =>
                                controller.patchElements({ [key]: value }),
                              );
                          }}
                        />
                      </label>
                    ),
                  )}
                </div>
                <label>
                  不透明度
                  <input
                    type="range"
                    min={0}
                    max={1}
                    step={0.05}
                    disabled={disabled}
                    aria-label="Object opacity"
                    value={selected.opacity}
                    onChange={(event) =>
                      run(() =>
                        controller.patchElements({
                          opacity: Number(event.target.value),
                        }),
                      )
                    }
                  />
                </label>
                <div className="deck-property-tools">
                  <ToolbarButton
                    name="Align left"
                    icon={AlignLeft}
                    disabled={disabled}
                    onClick={() => run(() => controller.align("left"))}
                  />
                  <ToolbarButton
                    name="Align center"
                    icon={AlignCenter}
                    disabled={disabled}
                    onClick={() => run(() => controller.align("center"))}
                  />
                  <ToolbarButton
                    name="Align right"
                    icon={AlignRight}
                    disabled={disabled}
                    onClick={() => run(() => controller.align("right"))}
                  />
                  <ToolbarButton
                    name="Align top"
                    icon={ArrowUpToLine}
                    disabled={disabled}
                    onClick={() => run(() => controller.align("top"))}
                  />
                  <ToolbarButton
                    name="Align middle"
                    icon={Layers}
                    disabled={disabled}
                    onClick={() => run(() => controller.align("middle"))}
                  />
                  <ToolbarButton
                    name="Align bottom"
                    icon={ArrowDownToLine}
                    disabled={disabled}
                    onClick={() => run(() => controller.align("bottom"))}
                  />
                </div>
                <div className="deck-property-tools">
                  <ToolbarButton
                    name="Bring to front"
                    icon={ArrowUpToLine}
                    disabled={disabled}
                    onClick={() => run(() => controller.layer("front"))}
                  />
                  <ToolbarButton
                    name="Bring forward"
                    icon={ArrowUp}
                    disabled={disabled}
                    onClick={() => run(() => controller.layer("forward"))}
                  />
                  <ToolbarButton
                    name="Send backward"
                    icon={ArrowDown}
                    disabled={disabled}
                    onClick={() => run(() => controller.layer("backward"))}
                  />
                  <ToolbarButton
                    name="Send to back"
                    icon={ArrowDownToLine}
                    disabled={disabled}
                    onClick={() => run(() => controller.layer("back"))}
                  />
                </div>
                {selected.type === "text" && (
                  <>
                    <h3>文本</h3>
                    <div className="deck-property-tools">
                      <ToolbarButton
                        name="Edit text"
                        icon={Type}
                        disabled={disabled}
                        onClick={() =>
                          run(() => {
                            controller.beginText(selected.id);
                          })
                        }
                      />
                      <ToolbarButton
                        name="Bold"
                        icon={Bold}
                        active={selected.bold}
                        disabled={disabled}
                        onClick={() =>
                          run(() =>
                            controller.patchElements({ bold: !selected.bold }),
                          )
                        }
                      />
                      <ToolbarButton
                        name="Italic"
                        icon={Italic}
                        active={selected.italic}
                        disabled={disabled}
                        onClick={() =>
                          run(() =>
                            controller.patchElements({
                              italic: !selected.italic,
                            }),
                          )
                        }
                      />
                      <ToolbarButton
                        name="Underline"
                        icon={Underline}
                        active={selected.underline}
                        disabled={disabled}
                        onClick={() =>
                          run(() =>
                            controller.patchElements({
                              underline: !selected.underline,
                            }),
                          )
                        }
                      />
                    </div>
                    <label>
                      字体
                      <select
                        aria-label="Font family"
                        value={selected.fontFamily}
                        disabled={disabled}
                        onChange={(event) =>
                          run(() =>
                            controller.patchElements({
                              fontFamily: event.target.value,
                            }),
                          )
                        }
                      >
                        {[
                          ...new Set([
                            selected.fontFamily,
                            "Arial",
                            "Microsoft YaHei",
                            "SimSun",
                            "Georgia",
                            "Courier New",
                          ]),
                        ].map((font) => (
                          <option key={font}>{font}</option>
                        ))}
                      </select>
                    </label>
                    <label>
                      字号
                      <input
                        aria-label="Font size"
                        type="number"
                        min={1}
                        max={400}
                        value={selected.fontSize}
                        disabled={disabled}
                        onChange={(event) => {
                          if (
                            Number.isFinite(event.currentTarget.valueAsNumber)
                          )
                            run(() =>
                              controller.patchElements({
                                fontSize: event.currentTarget.valueAsNumber,
                              }),
                            );
                        }}
                      />
                    </label>
                    <label>
                      文字颜色
                      <input
                        aria-label="Text color"
                        type="color"
                        value={selected.color}
                        disabled={disabled}
                        onChange={(event) =>
                          run(() =>
                            controller.patchElements({
                              color: event.target.value,
                            }),
                          )
                        }
                      />
                    </label>
                    <label>
                      水平对齐
                      <select
                        aria-label="Text alignment"
                        disabled={disabled}
                        value={selected.align}
                        onChange={(event) =>
                          run(() =>
                            controller.patchElements({
                              align: event.target.value as
                                | "left"
                                | "center"
                                | "right",
                            }),
                          )
                        }
                      >
                        <option value="left">左对齐</option>
                        <option value="center">居中</option>
                        <option value="right">右对齐</option>
                      </select>
                    </label>
                    <label>
                      垂直对齐
                      <select
                        aria-label="Vertical text alignment"
                        disabled={disabled}
                        value={selected.verticalAlign}
                        onChange={(event) =>
                          run(() =>
                            controller.patchElements({
                              verticalAlign: event.target.value as
                                | "top"
                                | "middle"
                                | "bottom",
                            }),
                          )
                        }
                      >
                        <option value="top">顶端</option>
                        <option value="middle">居中</option>
                        <option value="bottom">底端</option>
                      </select>
                    </label>
                  </>
                )}
                {selected.type === "shape" && (
                  <>
                    <h3>形状</h3>
                    <label>
                      填充
                      <input
                        aria-label="Shape fill"
                        type="color"
                        disabled={disabled}
                        value={
                          selected.fill === "transparent"
                            ? "#ffffff"
                            : selected.fill
                        }
                        onChange={(event) =>
                          run(() =>
                            controller.patchElements({
                              fill: event.target.value,
                            }),
                          )
                        }
                      />
                    </label>
                    <label>
                      轮廓
                      <input
                        aria-label="Shape stroke"
                        type="color"
                        disabled={disabled}
                        value={
                          selected.stroke === "transparent"
                            ? "#ffffff"
                            : selected.stroke
                        }
                        onChange={(event) =>
                          run(() =>
                            controller.patchElements({
                              stroke: event.target.value,
                            }),
                          )
                        }
                      />
                    </label>
                    <label>
                      轮廓宽度
                      <input
                        type="number"
                        min={0}
                        max={100}
                        value={selected.strokeWidth}
                        disabled={disabled}
                        aria-label="Stroke width"
                        onChange={(event) =>
                          run(() =>
                            controller.patchElements({
                              strokeWidth: event.currentTarget.valueAsNumber,
                            }),
                          )
                        }
                      />
                    </label>
                  </>
                )}
                {selected.type === "image" && (
                  <label>
                    图片适应
                    <select
                      aria-label="Image fit"
                      disabled={disabled}
                      value={selected.fit}
                      onChange={(event) =>
                        run(() =>
                          controller.patchElements({
                            fit: event.target.value as "contain" | "cover",
                          }),
                        )
                      }
                    >
                      <option value="contain">完整显示</option>
                      <option value="cover">填满裁切</option>
                    </select>
                  </label>
                )}
              </>
            )}
            <label className="deck-notes-label">
              演讲者备注
              <textarea
                aria-label="Speaker notes"
                disabled={state.readOnly}
                value={page.notes}
                onFocus={() =>
                  run(() => {
                    controller.beginNotes();
                  })
                }
                onCompositionStart={() => controller.setComposing(true)}
                onCompositionEnd={() => controller.setComposing(false)}
                onChange={(event) =>
                  run(() => {
                    const buffer =
                      controller.activeText()?.elementId === null
                        ? controller.activeText()!.buffer
                        : controller.beginNotes();
                    buffer.replaceText(event.target.value, {
                      start: event.target.selectionStart,
                      end: event.target.selectionEnd,
                      direction: event.target.selectionDirection,
                    });
                  })
                }
                onBlur={() =>
                  run(() => {
                    if (!controller.getState().composing)
                      controller.finishText();
                  })
                }
              />
            </label>
          </aside>
        )}
      </div>
      {playing ? (
        <footer className="deck-play-controls">
          <ToolbarButton
            name="Previous slide"
            icon={ChevronLeft}
            onClick={previous}
            disabled={doc.model.pages[0].id === page.id}
          />
          <span>
            {doc.model.pages.findIndex((p) => p.id === page.id) + 1} /{" "}
            {doc.model.pages.length}
          </span>
          <ToolbarButton
            name="Next slide"
            icon={ChevronRight}
            onClick={next}
            disabled={doc.model.pages.at(-1)?.id === page.id}
          />
          <ToolbarButton
            name="End presentation"
            icon={X}
            onClick={() => setPlaying(false)}
          />
        </footer>
      ) : (
        <footer className="deck-status">
          <span>
            {doc.model.pages.findIndex((p) => p.id === page.id) + 1} /{" "}
            {doc.model.pages.length}
          </span>
          <span>{page.elements.length} 个对象</span>
          <span>
            {doc.model.width} × {doc.model.height}
          </span>
          {error && <span role="alert">{error}</span>}
        </footer>
      )}
    </section>
  );
  // biome-ignore-end lint/a11y/noNoninteractiveTabindex: End the spatial editor focus boundary.
}

export const createDeckEditor: OfficeEditorFactory<"deck"> = async (
  options,
) => {
  const controller = new DeckController(
    options.document,
    options.readOnly || options.presentation === "read",
    options.initialGeneration ?? 0,
    options.initialDirty ?? false,
  );
  let explicitReadOnly = options.readOnly ?? false,
    presentation = options.presentation ?? "full",
    root: Root | null = null,
    element: HTMLDivElement | null = null,
    mounted: HTMLElement | null = null;
  const render = () => {
    if (root)
      root.render(
        <DeckView controller={controller} presentation={presentation} />,
      );
  };
  return {
    kind: "deck",
    mount(container) {
      if (controller.getState().disposed) throw new Error("deck.disposed");
      if (mounted === container) return;
      if (mounted && controller.getState().composing)
        throw new Error("deck.composition_in_progress");
      if (!element) {
        element = document.createElement("div");
        element.className = "deck-editor-root";
        root = createRoot(element);
      }
      element.remove();
      container.append(element);
      mounted = container;
      render();
    },
    unmount() {
      if (controller.getState().composing)
        throw new Error("deck.composition_in_progress");
      element?.remove();
      mounted = null;
    },
    read: () => controller.read(),
    rename: (title) => controller.rename(title),
    flush: () => controller.flush(),
    getState: () => controller.getState(),
    subscribe: (listener) =>
      controller.subscribe(() => listener(controller.getState())),
    setReadOnly(value) {
      controller.setReadOnly(value || presentation === "read");
      explicitReadOnly = value;
    },
    setPresentation(value) {
      controller.setReadOnly(explicitReadOnly || value === "read");
      presentation = value;
      render();
    },
    undo: () => controller.undo(),
    redo: () => controller.redo(),
    acknowledgeSaved: (generation) => controller.acknowledgeSaved(generation),
    dispose() {
      controller.dispose();
      root?.unmount();
      element?.remove();
      root = null;
      element = null;
      mounted = null;
    },
  };
};

export { createDeckDocument, DeckController, validateDeckDocument };
