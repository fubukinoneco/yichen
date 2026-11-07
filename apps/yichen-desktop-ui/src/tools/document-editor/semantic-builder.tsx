import {
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type PointerEvent as ReactPointerEvent,
} from "react";
import {
  AlignLeft,
  ArrowRight,
  Braces,
  Check,
  ChevronLeft,
  Circle,
  Copy,
  FileImage,
  Group,
  ImagePlus,
  Layers,
  LayoutTemplate,
  Minus,
  MoveDown,
  MoveUp,
  Plus,
  Redo2,
  RotateCcw,
  Scan,
  Square,
  Trash2,
  Type,
  Ungroup,
  Undo2,
  X,
} from "lucide-react";
import { clone, type ElementData } from "../document-core/contracts.js";
import {
  duplicateObject,
  makeSemantic,
  makeSymbol,
  semanticOf,
  symbolOf,
  walkElements,
  type SemanticObject,
} from "../document-core/objects.js";
import {
  applySemanticLayout,
  compileSemanticConstruction,
  constructionFromLegacy,
  createSemanticNode,
  fitConstruction,
  mechanicalRule,
  resizeSemanticSelection,
  ruleFromText,
  ruleToText,
  semanticNodeSvg,
  semanticNodeUnderlineSvg,
  type SemanticAssist,
  type SemanticConstruction,
  type SemanticNode,
  type SemanticNodeKind,
} from "../document-core/semantic-construction.js";
import {
  nearestObjectField,
  updateObjectField,
  type EditableObjectField,
} from "../document-core/object-fields.js";
import "./semantic-builder.css";
import {
  useDocumentEditorComposition,
  type DocumentEditorInteractionState,
} from "./interaction-state.js";

export interface SemanticBuilderProps {
  initial: SemanticObject;
  width: number;
  block: boolean;
  maxWidth: number;
  onSave: (data: SemanticObject, width: number, block: boolean) => void;
  onCancel: () => void;
  initialDraft?: SemanticBuilderDraft;
  onDraftChange?: (draft: SemanticBuilderDraft) => void;
  interactionState?: DocumentEditorInteractionState;
}
type Draft = {
  data: SemanticObject & { construction: SemanticConstruction };
  width: number;
  block: boolean;
};
export interface SemanticBuilderDraft {
  objectId: string;
  draft: Draft;
  selection: string[];
  tab: "object" | "output";
  layout: SemanticAssist;
  inlineField: EditableObjectField | null;
  inlineText: string;
  error: string;
  history: { past: Draft[]; future: Draft[] };
  inlineSelection?: {
    start: number;
    end: number;
    direction: "forward" | "backward" | "none";
  };
  nested: { source: ElementData; draft?: SemanticBuilderDraft } | null;
}
const labels: Record<SemanticNodeKind, string> = {
  text: "文字",
  slot: "文字槽位",
  arrow: "箭头",
  line: "直线",
  brace: "大括号",
  bracket: "中括号",
  rect: "矩形",
  ellipse: "圆形",
  image: "图片槽位",
  source: "原内容",
};
const tools: { kind: SemanticNodeKind; icon: typeof Type; label: string }[] = [
  { kind: "text", icon: Type, label: "文字" },
  { kind: "slot", icon: AlignLeft, label: "文字槽位" },
  { kind: "arrow", icon: ArrowRight, label: "箭头" },
  { kind: "line", icon: Minus, label: "直线" },
  { kind: "brace", icon: Braces, label: "大括号" },
  { kind: "bracket", icon: Scan, label: "中括号" },
  { kind: "rect", icon: Square, label: "矩形" },
  { kind: "ellipse", icon: Circle, label: "圆形" },
  { kind: "image", icon: ImagePlus, label: "图片槽位" },
];
const numeric = (value: string, min: number, max: number) =>
  Math.min(max, Math.max(min, Number(value) || min));

function sourceElements(
  node: SemanticNode,
  children: ElementData[],
): ElementData[] {
  if (!node.sourceIndices)
    throw new Error("text_editor.semantic_source_missing");
  return node.sourceIndices.map((index) => {
    const child = children[index];
    if (!child) throw new Error("text_editor.semantic_source_missing");
    return child;
  });
}
// biome-ignore-start lint/suspicious/noArrayIndexKey: Source runs and table coordinates have no required IDs; this read-only preview has no per-item state.
function SourcePreview({ elements }: { elements: ElementData[] }) {
  return (
    <>
      {elements.map((element, index) => {
        const control = element.control as
          | { value?: ElementData[] }
          | undefined;
        if (Array.isArray(control?.value))
          return <SourcePreview key={index} elements={control.value} />;
        if (control?.value === null) return null;
        if (element.type === "image")
          return (
            <img
              key={index}
              src={element.value}
              alt={String(element.hint || "原始图像")}
            />
          );
        if (Array.isArray(element.trList))
          return (
            <table key={index}>
              <tbody>
                {(
                  element.trList as {
                    tdList: {
                      value: ElementData[];
                      colspan?: number;
                      rowspan?: number;
                    }[];
                  }[]
                ).map((row, r) => (
                  <tr key={r}>
                    {row.tdList.map((cell, c) => (
                      <td key={c} colSpan={cell.colspan} rowSpan={cell.rowspan}>
                        <SourcePreview elements={cell.value} />
                      </td>
                    ))}
                  </tr>
                ))}
              </tbody>
            </table>
          );
        if (Array.isArray(element.valueList))
          return (
            <SourcePreview
              key={index}
              elements={element.valueList as ElementData[]}
            />
          );
        return (
          <span
            key={index}
            style={{
              fontWeight: element.bold ? "700" : undefined,
              fontStyle: element.italic ? "italic" : undefined,
              fontFamily:
                typeof element.font === "string" ? element.font : undefined,
              fontSize: Number(element.size) || undefined,
              color:
                typeof element.color === "string" ? element.color : undefined,
              textDecoration: [
                element.underline ? "underline" : "",
                element.strikeout ? "line-through" : "",
              ]
                .filter(Boolean)
                .join(" "),
            }}
          >
            {element.value.replace(/\u200b/g, "")}
          </span>
        );
      })}
    </>
  );
}
// biome-ignore-end lint/suspicious/noArrayIndexKey: End of the fixed-order source preview.

// biome-ignore-start lint/suspicious/noArrayIndexKey: This editor only updates fixed source runs and table cells in place; positional identity preserves textarea focus while typing.
function SourceFields({
  elements,
  onChange,
  onNested,
}: {
  elements: ElementData[];
  onChange: (next: ElementData[]) => void;
  onNested: (element: ElementData, apply: (next: ElementData) => void) => void;
}) {
  const update = (index: number, next: ElementData) =>
    onChange(elements.map((element, i) => (i === index ? next : element)));
  return (
    <div className="semantic-source-fields">
      {elements.map((element, index) => {
        const semantic = semanticOf(element),
          symbol = symbolOf(element);
        const control = element.control as
          | { value?: ElementData[] }
          | undefined;
        if (semantic)
          return (
            <div key={index} className="semantic-source-nested">
              <span>{semantic.title}</span>
              <button
                type="button"
                onClick={() => onNested(element, (next) => update(index, next))}
              >
                <Braces size={14} />
                编辑子语义块
              </button>
              <pre>
                {semantic.construction
                  ? compileSemanticConstruction(
                      semantic.construction,
                      semantic.children,
                    ).output
                  : semantic.output}
              </pre>
            </div>
          );
        if (symbol)
          return (
            <label key={index}>
              符号 {symbol.symbol}
              <textarea
                aria-label={`符号 ${symbol.symbol} 的私人定义`}
                rows={2}
                value={symbol.definition}
                onChange={(event) =>
                  update(index, {
                    ...element,
                    ...makeSymbol(
                      symbol.symbol,
                      event.target.value,
                      element.id,
                    ),
                  })
                }
              />
            </label>
          );
        if (Array.isArray(control?.value))
          return (
            <SourceFields
              key={index}
              elements={control.value}
              onChange={(value) =>
                update(index, { ...element, control: { ...control, value } })
              }
              onNested={onNested}
            />
          );
        if (Array.isArray(element.valueList))
          return (
            <SourceFields
              key={index}
              elements={element.valueList as ElementData[]}
              onChange={(valueList) => update(index, { ...element, valueList })}
              onNested={onNested}
            />
          );
        if (Array.isArray(element.trList))
          return (
            <div key={index} className="semantic-source-table">
              {(element.trList as { tdList: { value: ElementData[] }[] }[]).map(
                (row, r) =>
                  row.tdList.map((cell, c) => (
                    <fieldset key={`${r}-${c}`}>
                      <legend>
                        {r + 1} 行 {c + 1} 列
                      </legend>
                      <SourceFields
                        elements={cell.value}
                        onChange={(value) => {
                          const trList = clone(element.trList) as {
                            tdList: { value: ElementData[] }[];
                          }[];
                          const target = trList[r]?.tdList[c];
                          if (!target) return;
                          target.value = value;
                          update(index, { ...element, trList });
                        }}
                        onNested={onNested}
                      />
                    </fieldset>
                  )),
              )}
            </div>
          );
        if (element.type === "image")
          return (
            <div key={index} className="semantic-source-image">
              <img
                src={element.value}
                alt={String(element.hint || "原始图像")}
              />
              <label>
                替代文字
                <input
                  value={String(element.hint || "")}
                  onChange={(event) =>
                    update(index, { ...element, hint: event.target.value })
                  }
                />
              </label>
            </div>
          );
        return (
          <label key={index}>
            原文字 {elements.length > 1 ? index + 1 : ""}
            <textarea
              aria-label={`原文字 ${index + 1}`}
              rows={Math.min(5, Math.max(2, element.value.split("\n").length))}
              value={element.value.replace(/\u200b/g, "")}
              onChange={(event) =>
                update(index, { ...element, value: event.target.value })
              }
            />
          </label>
        );
      })}
    </div>
  );
}
// biome-ignore-end lint/suspicious/noArrayIndexKey: End of the fixed-order source field editor.

function SemanticNodePreview({
  node,
  sourceChildren,
  zoom,
}: {
  node: SemanticNode;
  sourceChildren: ElementData[];
  zoom: number;
}) {
  const source = node.kind === "source";
  const markup = source
    ? semanticNodeUnderlineSvg(node, sourceChildren)
    : semanticNodeSvg(node, sourceChildren);
  return (
    <>
      {source && (
        <div
          className="semantic-node-source"
          style={{
            transform: `scale(${zoom})`,
            width: node.width,
            height: node.height,
          }}
        >
          <SourcePreview elements={sourceElements(node, sourceChildren)} />
        </div>
      )}
      <svg
        className={source ? "semantic-source-underlines" : undefined}
        viewBox={`0 0 ${node.width} ${node.height}`}
        width="100%"
        height="100%"
        aria-hidden="true"
        // biome-ignore lint/security/noDangerouslySetInnerHtml: Only the document-core SVG serializers supply markup; text and attributes are XML-escaped and geometry is numeric.
        dangerouslySetInnerHTML={{ __html: markup }}
      />
    </>
  );
}

export function SemanticBuilder(props: SemanticBuilderProps) {
  if (
    props.initial.construction &&
    (props.initial.construction as { version: unknown }).version !== 1
  )
    return (
      <div className="semantic-builder">
        <p className="semantic-rule-errors" role="status">
          此语义块使用较新的构造版本，当前仅保留原始内容，不改写其定义。
        </p>
        <pre className="semantic-actual-output">
          {props.initial.fallbackText}
        </pre>
        <div className="semantic-builder-footer">
          <button type="button" onClick={props.onCancel}>
            <X size={15} />
            关闭
          </button>
        </div>
      </div>
    );
  return <SemanticBuilderEditor {...props} />;
}

function SemanticBuilderEditor({
  initial,
  width,
  block,
  maxWidth,
  onSave,
  onCancel,
  initialDraft,
  onDraftChange,
  interactionState,
}: SemanticBuilderProps) {
  const compositionHandlers = useDocumentEditorComposition(interactionState);
  const saved =
    initialDraft?.objectId === initial.objectId ? initialDraft : undefined;
  const [draft, setDraft] = useState<Draft>(() =>
    saved
      ? clone(saved.draft)
      : {
          data: {
            ...clone(initial),
            construction: initial.construction
              ? clone(initial.construction)
              : constructionFromLegacy(
                  initial,
                  Math.min(Math.max(160, width), maxWidth),
                ),
          },
          width,
          block,
        },
  );
  const current = useRef(draft);
  current.current = draft;
  const [selection, setSelection] = useState<string[]>(() =>
    clone(saved?.selection || []),
  );
  const [tab, setTab] = useState<"object" | "output">(saved?.tab || "object");
  const [layout, setLayout] = useState<SemanticAssist>(
    () => saved?.layout || draft.data.construction.assist || "free",
  );
  const [nested, setNested] = useState<{
    source: ElementData;
    apply?: (next: ElementData) => void;
    draft?: SemanticBuilderDraft;
  } | null>(() => clone(saved?.nested || null));
  const [localError, setLocalError] = useState(saved?.error || "");
  const [inlineField, setInlineField] = useState<EditableObjectField | null>(
      () => clone(saved?.inlineField || null),
    ),
    [inlineText, setInlineText] = useState(saved?.inlineText || "");
  const inlineInput = useRef<HTMLTextAreaElement>(null);
  const [inlineSelection, setInlineSelection] = useState(
    saved?.inlineSelection,
  );
  const inlineSelectionToRestore = useRef(inlineSelection);
  inlineSelectionToRestore.current = inlineSelection;
  const inlineFieldId = inlineField?.id;
  const [, tick] = useState(0);
  const [initialHistory] = useState(() =>
    clone(saved?.history || { past: [], future: [] }),
  );
  const history = useRef<{ past: Draft[]; future: Draft[] }>(initialHistory);
  const draftListener = useRef(onDraftChange);
  draftListener.current = onDraftChange;
  const viewport = useRef<HTMLDivElement>(null),
    stage = useRef<HTMLDivElement>(null);
  const [availableWidth, setAvailableWidth] = useState(500);
  const [rectangle, setRectangle] = useState<{
    x: number;
    y: number;
    width: number;
    height: number;
  } | null>(null);
  const drag = useRef<{
    kind: "move" | "resize" | "select";
    startX: number;
    startY: number;
    before: Draft;
    ids: string[];
    shift: boolean;
    moved: boolean;
  } | null>(null);
  const imageInput = useRef<HTMLInputElement>(null);
  const ruleInput = useRef<HTMLTextAreaElement>(null);
  const construction = draft.data.construction;
  const zoom = Math.min(
    1,
    Math.max(140, availableWidth - 28) / construction.width,
  );
  const compiled = useMemo(
    () => compileSemanticConstruction(construction, draft.data.children),
    [construction, draft.data.children],
  );
  const selected = construction.nodes.find((node) => node.id === selection[0]);
  const nestedOpen = Boolean(nested);
  useEffect(() => {
    if (nestedOpen) return;
    const target = viewport.current;
    if (!target) return;
    const observer = new ResizeObserver((entries) => {
      const entry = entries[0];
      if (entry && entry.contentRect.width > 0)
        setAvailableWidth(entry.contentRect.width);
    });
    observer.observe(target);
    return () => observer.disconnect();
  }, [nestedOpen]);
  useLayoutEffect(() => {
    if (!draftListener.current) return;
    const nestedState = nested
      ? {
          source: clone(nested.source),
          ...(nested.draft ? { draft: nested.draft } : {}),
        }
      : null;
    // Draft entries are copy-on-write; cloning every historical tree per pointer
    // movement would multiply the cost of a large semantic object.
    const savedHistory = {
      past: [...history.current.past],
      future: [...history.current.future],
    };
    draftListener.current({
      objectId: initial.objectId,
      draft: clone(draft),
      selection: clone(selection),
      tab,
      layout,
      inlineField: clone(inlineField),
      inlineText,
      error: localError,
      history: savedHistory,
      nested: nestedState,
      ...(inlineSelection ? { inlineSelection } : {}),
    });
  }, [
    draft,
    selection,
    tab,
    layout,
    inlineField,
    inlineText,
    localError,
    nested,
    initial.objectId,
    inlineSelection,
  ]);
  useEffect(() => {
    if (!inlineFieldId) return;
    const input = inlineInput.current;
    if (!input) return;
    const selection = inlineSelectionToRestore.current;
    input.focus();
    input.setSelectionRange(
      selection?.start ?? input.value.length,
      selection?.end ?? input.value.length,
      selection?.direction,
    );
  }, [inlineFieldId]);
  const commit = (next: Draft, remember = true) => {
    if (remember) {
      history.current.past.push(clone(current.current));
      history.current.past = history.current.past.slice(-60);
      history.current.future = [];
    }
    current.current = next;
    setDraft(next);
    setLocalError("");
  };
  const change = (update: (before: Draft) => Draft) =>
    commit(update(clone(current.current)));
  const changeConstruction = (
    update: (before: SemanticConstruction) => SemanticConstruction,
    reflow = true,
  ) =>
    change((before) => {
      let next = fitConstruction(
        update(before.data.construction),
        before.data.children,
      );
      if (reflow && next.assist && next.assist !== "free")
        next = applySemanticLayout(next, next.assist, before.data.children);
      return { ...before, data: { ...before.data, construction: next } };
    });
  const patchNode = (id: string, patch: Partial<SemanticNode>) => {
    const manual = patch.x !== undefined || patch.y !== undefined;
    if (manual) setLayout("free");
    changeConstruction(
      (before) =>
        fitConstruction({
          ...before,
          ...(manual ? { assist: "free" as const } : {}),
          nodes: before.nodes.map((node) =>
            node.id === id ? { ...node, ...patch } : node,
          ),
        }),
      !manual,
    );
  };
  const undo = () => {
    const previous = history.current.past.pop();
    if (!previous) return;
    history.current.future.push(clone(current.current));
    commit(previous, false);
    setSelection([]);
  };
  const redo = () => {
    const next = history.current.future.pop();
    if (!next) return;
    history.current.past.push(clone(current.current));
    commit(next, false);
    setSelection([]);
  };
  const selectedIds = (id: string, shift: boolean) => {
    const node = current.current.data.construction.nodes.find(
      (item) => item.id === id,
    );
    const group = node?.groupId
      ? current.current.data.construction.nodes
          .filter((item) => item.groupId === node.groupId)
          .map((item) => item.id)
      : [id];
    if (shift)
      return group.every((item) => selection.includes(item))
        ? selection.filter((item) => !group.includes(item))
        : [...new Set([...selection, ...group])];
    return selection.includes(id) ? selection : group;
  };
  const point = (event: { clientX: number; clientY: number }) => {
    const target = stage.current;
    if (!target) throw new Error("text_editor.semantic_stage_unavailable");
    const rect = target.getBoundingClientRect();
    return {
      x: (event.clientX - rect.left) / zoom,
      y: (event.clientY - rect.top) / zoom,
    };
  };
  const objectForFields = (): ElementData => ({
    id: current.current.data.objectId,
    type: "image",
    value: "",
    width: current.current.data.construction.width,
    height: current.current.data.construction.height,
    extension: current.current.data,
  });
  const finishInline = (cancel = false): boolean => {
    if (!inlineField) return true;
    if (!cancel && inlineText !== inlineField.text) {
      try {
        const next = semanticOf(
          updateObjectField(objectForFields(), inlineField.id, inlineText),
        );
        if (!next?.construction) throw new Error("输入框不可编辑。");
        change((before) => ({ ...before, data: next as Draft["data"] }));
      } catch (reason) {
        setLocalError(
          reason instanceof Error ? reason.message : String(reason),
        );
        return false;
      }
    }
    setInlineField(null);
    return true;
  };
  const startDrag = (event: ReactPointerEvent, id?: string, resize = false) => {
    if (event.button !== 0) return;
    event.stopPropagation();
    event.preventDefault();
    const origin = point(event);
    const ids = id
      ? resize
        ? selection.includes(id)
          ? selection
          : [id]
        : selectedIds(id, event.shiftKey)
      : event.shiftKey
        ? selection
        : [];
    setSelection(ids);
    drag.current = {
      kind: id ? (resize ? "resize" : "move") : "select",
      startX: origin.x,
      startY: origin.y,
      before: clone(current.current),
      ids,
      shift: event.shiftKey,
      moved: false,
    };
    (event.currentTarget as HTMLElement).setPointerCapture(event.pointerId);
    if (!id) setRectangle({ x: origin.x, y: origin.y, width: 0, height: 0 });
  };
  const moveDrag = (event: ReactPointerEvent) => {
    const active = drag.current;
    if (!active) return;
    const at = point(event),
      dx = at.x - active.startX,
      dy = at.y - active.startY;
    if (Math.abs(dx) + Math.abs(dy) > 2) active.moved = true;
    if (active.kind === "select") {
      const box = {
        x: Math.min(at.x, active.startX),
        y: Math.min(at.y, active.startY),
        width: Math.abs(dx),
        height: Math.abs(dy),
      };
      setRectangle(box);
      const nodes = active.before.data.construction.nodes;
      const hits = nodes
        .filter(
          (node) =>
            node.x < box.x + box.width &&
            node.x + node.width > box.x &&
            node.y < box.y + box.height &&
            node.y + node.height > box.y,
        )
        .flatMap((node) =>
          node.groupId
            ? nodes
                .filter((item) => item.groupId === node.groupId)
                .map((item) => item.id)
            : [node.id],
        );
      setSelection([
        ...new Set([...(active.shift ? active.ids : []), ...hits]),
      ]);
      return;
    }
    const next = clone(active.before),
      nodes = next.data.construction.nodes;
    next.data.construction.assist = "free";
    setLayout("free");
    const chosen = nodes.filter((node) => active.ids.includes(node.id));
    if (!chosen.length) return;
    const minX = Math.min(...chosen.map((node) => node.x)),
      minY = Math.min(...chosen.map((node) => node.y));
    const maxX = Math.max(...chosen.map((node) => node.x + node.width)),
      maxY = Math.max(...chosen.map((node) => node.y + node.height));
    if (active.kind === "resize")
      next.data.construction = resizeSemanticSelection(
        next.data.construction,
        active.ids,
        dx,
        dy,
        event.shiftKey,
      );
    else
      for (const node of chosen) {
        node.x += Math.max(-minX, Math.min(4096 - maxX - 12, dx));
        node.y += Math.max(-minY, Math.min(8192 - maxY - 12, dy));
      }
    next.data.construction = fitConstruction(
      next.data.construction,
      next.data.children,
    );
    commit(next, false);
  };
  const endDrag = (event: ReactPointerEvent) => {
    const active = drag.current;
    if (!active) return;
    if (active.kind !== "select" && active.moved) {
      history.current.past.push(active.before);
      history.current.past = history.current.past.slice(-60);
      history.current.future = [];
      tick((value) => value + 1);
    }
    drag.current = null;
    setRectangle(null);
    if (stage.current?.hasPointerCapture(event.pointerId))
      stage.current.releasePointerCapture(event.pointerId);
  };
  const addNode = (kind: SemanticNodeKind) => {
    const node = createSemanticNode(kind, construction.nodes.length);
    node.width = Math.min(node.width, construction.width - 24);
    node.x = Math.min(node.x, construction.width - node.width - 12);
    changeConstruction((before) =>
      fitConstruction({ ...before, nodes: [...before.nodes, node] }),
    );
    setSelection([node.id]);
    setTab("object");
  };
  const deleteSelection = () => {
    change((before) => {
      const remove = new Set(
        before.data.construction.nodes
          .filter((node) => selection.includes(node.id))
          .flatMap((node) => node.sourceIndices || []),
      );
      const oldToNew = new Map<number, number>();
      const children = before.data.children.filter((_, index) => {
        if (remove.has(index)) return false;
        oldToNew.set(index, oldToNew.size);
        return true;
      });
      const nodes = before.data.construction.nodes
        .filter((node) => !selection.includes(node.id))
        .map((node) =>
          node.sourceIndices
            ? {
                ...node,
                sourceIndices: node.sourceIndices.map((index) => {
                  const next = oldToNew.get(index);
                  if (next === undefined)
                    throw new Error("text_editor.semantic_source_missing");
                  return next;
                }),
              }
            : node,
        );
      return {
        ...before,
        data: {
          ...before.data,
          children,
          construction: fitConstruction({ ...before.data.construction, nodes }),
        },
      };
    });
    setSelection([]);
  };
  const duplicateSelection = () => {
    const ids: string[] = [];
    change((before) => {
      const extra = before.data.construction.nodes
        .filter((node) => selection.includes(node.id))
        .map((node) => {
          const copy = {
            ...clone(node),
            id: createSemanticNode(node.kind).id,
            x: Math.min(4096 - node.width - 12, node.x + 16),
            y: Math.min(8192 - node.height - 12, node.y + 16),
            z:
              Math.max(
                0,
                ...before.data.construction.nodes.map((item) => item.z),
              ) + 1,
          };
          delete copy.groupId;
          if (node.sourceIndices)
            copy.sourceIndices = node.sourceIndices.map((index) => {
              const source = before.data.children[index];
              if (!source)
                throw new Error("text_editor.semantic_source_missing");
              before.data.children.push(duplicateObject(source));
              return before.data.children.length - 1;
            });
          ids.push(copy.id);
          return copy;
        });
      return {
        ...before,
        data: {
          ...before.data,
          construction: fitConstruction({
            ...before.data.construction,
            nodes: [...before.data.construction.nodes, ...extra],
          }),
        },
      };
    });
    setSelection(ids);
  };
  const setGroup = (group: boolean) => {
    const id = group ? createSemanticNode("text").id : "";
    changeConstruction((before) => ({
      ...before,
      nodes: before.nodes.map((node) => {
        if (!selection.includes(node.id)) return node;
        const next = { ...node };
        if (group) next.groupId = id;
        else delete next.groupId;
        return next;
      }),
    }));
  };
  const changeSource = (node: SemanticNode, elements: ElementData[]) =>
    change((before) => {
      if (!node.sourceIndices)
        throw new Error("text_editor.semantic_source_missing");
      node.sourceIndices.forEach((index, offset) => {
        const source = elements[offset];
        if (!source) throw new Error("text_editor.semantic_source_missing");
        before.data.children[index] = source;
      });
      before.data.construction =
        before.data.construction.assist &&
        before.data.construction.assist !== "free"
          ? applySemanticLayout(
              before.data.construction,
              before.data.construction.assist,
              before.data.children,
            )
          : fitConstruction(before.data.construction, before.data.children);
      return before;
    });
  const insertReference = (id: string) => {
    const text = ruleToText(construction.rule),
      input = ruleInput.current,
      start = input?.selectionStart ?? text.length,
      end = input?.selectionEnd ?? text.length;
    changeConstruction((before) => ({
      ...before,
      rule: ruleFromText(`${text.slice(0, start)}{{${id}}}${text.slice(end)}`),
    }));
    setTab("output");
    requestAnimationFrame(() => ruleInput.current?.focus());
  };
  const save = () => {
    if (!finishInline()) return;
    const active = current.current,
      result = compileSemanticConstruction(
        active.data.construction,
        active.data.children,
      );
    if (result.diagnostics.length) {
      setTab("output");
      return;
    }
    const data = {
      ...clone(active.data),
      output: result.output,
      fallbackText: result.output,
    };
    onSave(data, Math.min(maxWidth, Math.max(80, active.width)), active.block);
  };
  const nestedSource = nested?.source;
  const nestedData = semanticOf(nestedSource || undefined);
  const saveNested = (
    data: SemanticObject,
    nextWidth: number,
    nextBlock: boolean,
  ) => {
    if (!nested || !nestedSource) return;
    const next = {
      ...nestedSource,
      ...makeSemantic({
        title: data.title,
        layout: data.layout,
        labels: data.labels,
        output: data.output,
        children: data.children,
        width: nextWidth,
        block: nextBlock,
        ...(data.construction ? { construction: data.construction } : {}),
        ...(nestedSource.id ? { id: nestedSource.id } : {}),
        ...(data.sourceTemplate ? { sourceTemplate: data.sourceTemplate } : {}),
      }),
    };
    if (nested.apply) nested.apply(next);
    else
      change((before) => {
        let matches = 0;
        walkElements(
          before.data.children,
          (element) => {
            if (semanticOf(element)?.objectId === nestedData?.objectId) {
              Object.assign(element, clone(next));
              matches++;
            }
          },
          { includeSemanticChildren: true },
        );
        if (matches !== 1)
          throw new Error("text_editor.semantic_source_changed");
        before.data.construction = fitConstruction(
          before.data.construction,
          before.data.children,
        );
        return before;
      });
    setNested(null);
  };
  if (nested && nestedSource && nestedData)
    return (
      <div className="semantic-nested-editor" {...compositionHandlers}>
        <div className="semantic-nested-heading">
          <button type="button" onClick={() => setNested(null)}>
            <ChevronLeft size={16} />
            返回 {draft.data.title}
          </button>
          <span>{nestedData.title}</span>
        </div>
        <SemanticBuilder
          key={nestedData.objectId}
          initial={nestedData}
          width={Number(nestedSource.width) || 320}
          block={nestedSource.imgDisplay === "block"}
          maxWidth={construction.width}
          {...(nested.draft ? { initialDraft: nested.draft } : {})}
          {...(interactionState ? { interactionState } : {})}
          onDraftChange={(next) =>
            setNested((current) =>
              current ? { ...current, draft: next } : null,
            )
          }
          onCancel={() => setNested(null)}
          onSave={saveNested}
        />
      </div>
    );

  return (
    <section
      className="semantic-builder"
      aria-label="语义块编辑器"
      {...compositionHandlers}
      onSelectCapture={(event) => {
        const input = inlineInput.current;
        if (input && event.target === input)
          setInlineSelection({
            start: input.selectionStart,
            end: input.selectionEnd,
            direction: input.selectionDirection,
          });
      }}
      onKeyDown={(event) => {
        const target = event.target as HTMLElement;
        if (["INPUT", "TEXTAREA", "SELECT"].includes(target.tagName)) return;
        if (event.key === "Delete" || event.key === "Backspace") {
          event.preventDefault();
          if (selection.length) deleteSelection();
        }
        if (event.key === "Escape") setSelection([]);
        if (
          (event.ctrlKey || event.metaKey) &&
          event.key.toLowerCase() === "z"
        ) {
          event.preventDefault();
          event.shiftKey ? redo() : undo();
        }
      }}
    >
      <div className="semantic-builder-heading">
        <label>
          名称
          <input
            aria-label="语义块名称"
            value={draft.data.title}
            onChange={(event) =>
              change((before) => ({
                ...before,
                data: { ...before.data, title: event.target.value },
              }))
            }
          />
        </label>
        <div className="semantic-history">
          <button
            type="button"
            title="撤销构造修改"
            aria-label="撤销构造修改"
            disabled={!history.current.past.length}
            onClick={undo}
          >
            <Undo2 size={16} />
          </button>
          <button
            type="button"
            title="重做构造修改"
            aria-label="重做构造修改"
            disabled={!history.current.future.length}
            onClick={redo}
          >
            <Redo2 size={16} />
          </button>
        </div>
      </div>
      <div className="semantic-builder-tools">
        <div className="semantic-constituent-tools">
          {tools.map((tool) => (
            <button
              type="button"
              key={tool.kind}
              title={`插入${tool.label}`}
              aria-label={`插入${tool.label}`}
              onClick={() => addNode(tool.kind)}
            >
              <tool.icon size={16} />
              <span>{tool.label}</span>
            </button>
          ))}
        </div>
        <label className="semantic-layout">
          <LayoutTemplate size={15} />
          <select
            aria-label="辅助布局"
            value={layout}
            onChange={(event) => {
              const next = event.target.value as SemanticAssist;
              setLayout(next);
              changeConstruction((before) =>
                applySemanticLayout(
                  before,
                  next,
                  current.current.data.children,
                ),
              );
            }}
          >
            <option value="free">自由布局</option>
            <option value="stack">逐行排布</option>
            <option value="branch">大括号分支</option>
            <option value="tree">层级树</option>
            <option value="timeline">时间轴</option>
            <option value="compare">左右对照</option>
          </select>
        </label>
      </div>
      <div className="semantic-builder-body">
        <section className="semantic-work-area" aria-label="语义块局部画布">
          <div className="semantic-local-actions">
            <span>
              {construction.nodes.length} 个构件
              {selection.length ? ` / 已选 ${selection.length}` : ""}
            </span>
            <div>
              <button
                type="button"
                aria-label="组合所选构件"
                title="组合所选构件（只影响移动和缩放）"
                disabled={selection.length < 2}
                onClick={() => setGroup(true)}
              >
                <Group size={15} />
              </button>
              <button
                type="button"
                aria-label="取消局部组合"
                title="取消局部组合"
                disabled={
                  !selection.some(
                    (id) =>
                      construction.nodes.find((node) => node.id === id)
                        ?.groupId,
                  )
                }
                onClick={() => setGroup(false)}
              >
                <Ungroup size={15} />
              </button>
              <button
                type="button"
                aria-label="复制所选构件"
                title="复制所选构件"
                disabled={!selection.length}
                onClick={duplicateSelection}
              >
                <Copy size={15} />
              </button>
              <button
                type="button"
                aria-label="删除所选构件"
                title="删除所选构件"
                disabled={!selection.length}
                onClick={deleteSelection}
              >
                <Trash2 size={15} />
              </button>
            </div>
          </div>
          <div className="semantic-stage-viewport" ref={viewport}>
            <div
              className="semantic-stage"
              ref={stage}
              // biome-ignore lint/a11y/noNoninteractiveTabindex: This freeform canvas needs a keyboard focus target for selection, Delete, Escape, and undo commands.
              tabIndex={0}
              role="application"
              aria-label="局部构件画布"
              style={{
                width: construction.width * zoom,
                height: construction.height * zoom,
                minHeight: 240,
              }}
              onPointerDown={(event) => startDrag(event)}
              onPointerMove={moveDrag}
              onPointerUp={endDrag}
              onPointerCancel={endDrag}
            >
              {[...construction.nodes]
                .sort((a, b) => a.z - b.z)
                .map((node) => (
                  // biome-ignore lint/a11y/useSemanticElements: Movable nodes contain rich tables and a resize button, which cannot be nested inside a native button; Enter and Space select the node.
                  <div
                    key={node.id}
                    role="button"
                    tabIndex={0}
                    aria-label={`${node.name}，${labels[node.kind]}`}
                    aria-pressed={selection.includes(node.id)}
                    className={`semantic-node${selection.includes(node.id) ? " is-selected" : ""}${node.groupId ? " is-grouped" : ""}`}
                    style={{
                      left: node.x * zoom,
                      top: node.y * zoom,
                      width: node.width * zoom,
                      height: node.height * zoom,
                      zIndex: Math.round(node.z) + 1000,
                    }}
                    onPointerDown={(event) => startDrag(event, node.id)}
                    onClick={(event) => event.stopPropagation()}
                    onKeyDown={(event) => {
                      if (event.key === "Enter" || event.key === " ") {
                        event.preventDefault();
                        setSelection(selectedIds(node.id, event.shiftKey));
                        setTab("object");
                      }
                    }}
                    onDoubleClick={(event) => {
                      event.stopPropagation();
                      setSelection([node.id]);
                      setTab("object");
                      const field = nearestObjectField(
                        objectForFields(),
                        point(event),
                      );
                      if (field) {
                        setInlineField(field);
                        setInlineText(field.text);
                      }
                    }}
                  >
                    <SemanticNodePreview
                      node={node}
                      sourceChildren={draft.data.children}
                      zoom={zoom}
                    />
                    {selection.includes(node.id) && (
                      <>
                        <span className="semantic-node-label">{node.name}</span>
                        <button
                          type="button"
                          className="semantic-resize"
                          title="缩放构件"
                          aria-label={`缩放 ${node.name}`}
                          onPointerDown={(event) =>
                            startDrag(event, node.id, true)
                          }
                        />
                      </>
                    )}
                  </div>
                ))}
              {rectangle && (
                <div
                  className="semantic-selection-box"
                  style={{
                    left: rectangle.x * zoom,
                    top: rectangle.y * zoom,
                    width: rectangle.width * zoom,
                    height: rectangle.height * zoom,
                  }}
                />
              )}
              {inlineField && (
                <textarea
                  ref={inlineInput}
                  className="semantic-inline-input"
                  aria-label={`就地编辑 ${inlineField.label}`}
                  value={inlineText}
                  style={{
                    left: inlineField.x * zoom,
                    top: inlineField.y * zoom,
                    width: Math.max(24, inlineField.width * zoom),
                    height: Math.max(26, inlineField.height * zoom),
                    fontSize: 16 * zoom,
                  }}
                  onChange={(event) => setInlineText(event.target.value)}
                  onPointerDown={(event) => event.stopPropagation()}
                  onClick={(event) => event.stopPropagation()}
                  onDoubleClick={(event) => event.stopPropagation()}
                  onBlur={() => finishInline()}
                  onKeyDown={(event) => {
                    event.stopPropagation();
                    if (event.key === "Escape") {
                      event.preventDefault();
                      finishInline(true);
                    }
                    if (
                      (event.ctrlKey || event.metaKey) &&
                      event.key === "Enter"
                    ) {
                      event.preventDefault();
                      finishInline();
                    }
                  }}
                />
              )}
            </div>
          </div>
          <div className="semantic-placement">
            <label>
              <input
                type="checkbox"
                checked={draft.block}
                onChange={(event) =>
                  change((before) => ({
                    ...before,
                    block: event.target.checked,
                  }))
                }
              />
              独占一行
            </label>
            <label>
              排版宽度
              <input
                type="number"
                aria-label="语义块排版宽度"
                min={80}
                max={Math.floor(maxWidth)}
                value={Math.round(draft.width)}
                onChange={(event) =>
                  change((before) => ({
                    ...before,
                    width: numeric(event.target.value, 80, maxWidth),
                  }))
                }
              />
              <span>px</span>
            </label>
          </div>
          <details className="semantic-layer-list">
            <summary>
              <Layers size={14} />
              局部图层
            </summary>
            <ol>
              {[...construction.nodes]
                .sort((a, b) => b.z - a.z)
                .map((node) => (
                  <li key={node.id}>
                    <button
                      type="button"
                      className={
                        selection.includes(node.id) ? "is-selected" : ""
                      }
                      onClick={(event) =>
                        setSelection(selectedIds(node.id, event.shiftKey))
                      }
                    >
                      {node.name}
                      <small>{labels[node.kind]}</small>
                    </button>
                    <button
                      type="button"
                      aria-label={`上移 ${node.name}`}
                      title="上移一层"
                      onClick={() => patchNode(node.id, { z: node.z + 1 })}
                    >
                      <MoveUp size={13} />
                    </button>
                    <button
                      type="button"
                      aria-label={`下移 ${node.name}`}
                      title="下移一层"
                      onClick={() => patchNode(node.id, { z: node.z - 1 })}
                    >
                      <MoveDown size={13} />
                    </button>
                  </li>
                ))}
            </ol>
          </details>
        </section>
        <section className="semantic-builder-inspector">
          <div className="semantic-inspector-tabs">
            <button
              type="button"
              className={tab === "object" ? "is-active" : ""}
              onClick={() => setTab("object")}
            >
              构件属性
            </button>
            <button
              type="button"
              className={tab === "output" ? "is-active" : ""}
              onClick={() => setTab("output")}
            >
              输出规则
              {compiled.diagnostics.length
                ? ` (${compiled.diagnostics.length})`
                : ""}
            </button>
          </div>
          {tab === "object" ? (
            selected ? (
              <div className="semantic-node-properties">
                <label>
                  构件名称
                  <input
                    value={selected.name}
                    onChange={(event) =>
                      patchNode(selected.id, { name: event.target.value })
                    }
                  />
                </label>
                <div className="semantic-geometry">
                  {(["x", "y", "width", "height"] as const).map((key) => (
                    <label key={key}>
                      {
                        {
                          x: "横坐标",
                          y: "纵坐标",
                          width: "宽度",
                          height: "高度",
                        }[key]
                      }
                      <input
                        type="number"
                        value={Math.round(selected[key])}
                        min={key === "x" || key === "y" ? 0 : 1}
                        max={key === "x" || key === "width" ? 4096 : 8192}
                        onChange={(event) =>
                          patchNode(selected.id, {
                            [key]: numeric(
                              event.target.value,
                              key === "x" || key === "y" ? 0 : 1,
                              key === "x"
                                ? 4096 - selected.width - 12
                                : key === "y"
                                  ? 8192 - selected.height - 12
                                  : key === "width"
                                    ? 4096 - selected.x - 12
                                    : 8192 - selected.y - 12,
                            ),
                          })
                        }
                      />
                    </label>
                  ))}
                </div>
                {selected.kind === "source" ? (
                  <SourceFields
                    elements={sourceElements(selected, draft.data.children)}
                    onChange={(elements) => changeSource(selected, elements)}
                    onNested={(source, apply) => setNested({ source, apply })}
                  />
                ) : (
                  <>
                    {["text", "slot", "rect", "ellipse", "image"].includes(
                      selected.kind,
                    ) && (
                      <label>
                        {selected.kind === "slot" ? "槽位内容" : "文字"}
                        <textarea
                          aria-label="构件文字"
                          rows={4}
                          value={selected.text || ""}
                          onChange={(event) =>
                            patchNode(selected.id, { text: event.target.value })
                          }
                        />
                      </label>
                    )}
                    {selected.kind === "arrow" && (
                      <label>
                        方向
                        <select
                          value={selected.direction || "right"}
                          onChange={(event) =>
                            patchNode(selected.id, {
                              direction: event.target.value as NonNullable<
                                SemanticNode["direction"]
                              >,
                            })
                          }
                        >
                          <option value="right">向右</option>
                          <option value="down">向下</option>
                          <option value="left">向左</option>
                          <option value="up">向上</option>
                        </select>
                      </label>
                    )}
                    {(selected.kind === "brace" ||
                      selected.kind === "bracket") && (
                      <label>
                        方向
                        <select
                          value={selected.side || "left"}
                          onChange={(event) =>
                            patchNode(selected.id, {
                              side: event.target.value as NonNullable<
                                SemanticNode["side"]
                              >,
                            })
                          }
                        >
                          <option value="left">左括号</option>
                          <option value="right">右括号</option>
                        </select>
                      </label>
                    )}
                    {selected.kind === "image" && (
                      <>
                        <button
                          type="button"
                          className="semantic-secondary"
                          onClick={() => imageInput.current?.click()}
                        >
                          <FileImage size={15} />
                          {selected.imageUrl ? "替换图片" : "选择图片"}
                        </button>
                        <input
                          ref={imageInput}
                          hidden
                          type="file"
                          accept="image/png,image/jpeg,image/webp"
                          onChange={async (event) => {
                            const file = event.target.files?.[0];
                            event.target.value = "";
                            if (!file) return;
                            if (file.size > 8 * 1024 * 1024) {
                              setLocalError("图片超过 8 MiB，请缩小后重试。");
                              return;
                            }
                            if (
                              ![
                                "image/png",
                                "image/jpeg",
                                "image/webp",
                              ].includes(file.type)
                            ) {
                              setLocalError("请选择 PNG、JPEG 或 WebP 图片。");
                              return;
                            }
                            try {
                              const imageUrl = await new Promise<string>(
                                (resolve, reject) => {
                                  const reader = new FileReader();
                                  reader.onload = () =>
                                    resolve(String(reader.result));
                                  reader.onerror = () => reject(reader.error);
                                  reader.readAsDataURL(file);
                                },
                              );
                              patchNode(selected.id, { imageUrl });
                            } catch {
                              setLocalError("图片读取失败，请重新选择。");
                            }
                          }}
                        />
                      </>
                    )}
                    {!["text", "slot"].includes(selected.kind) && (
                      <label>
                        私人定义
                        <textarea
                          aria-label="构件私人定义"
                          rows={3}
                          value={selected.definition || ""}
                          onChange={(event) =>
                            patchNode(selected.id, {
                              definition: event.target.value,
                            })
                          }
                        />
                      </label>
                    )}
                    <div className="semantic-style-fields">
                      <label>
                        文字颜色
                        <input
                          type="color"
                          value={selected.style?.color || "#253b33"}
                          onChange={(event) =>
                            patchNode(selected.id, {
                              style: {
                                ...selected.style,
                                color: event.target.value,
                              },
                            })
                          }
                        />
                      </label>
                      <label>
                        线条颜色
                        <input
                          type="color"
                          value={selected.style?.stroke || "#467969"}
                          onChange={(event) =>
                            patchNode(selected.id, {
                              style: {
                                ...selected.style,
                                stroke: event.target.value,
                              },
                            })
                          }
                        />
                      </label>
                      <label>
                        字号
                        <input
                          type="number"
                          min={8}
                          max={120}
                          value={selected.style?.fontSize || 16}
                          onChange={(event) =>
                            patchNode(selected.id, {
                              style: {
                                ...selected.style,
                                fontSize: numeric(event.target.value, 8, 120),
                              },
                            })
                          }
                        />
                      </label>
                    </div>
                  </>
                )}
                <button
                  type="button"
                  className="semantic-secondary"
                  onClick={() => insertReference(selected.id)}
                >
                  <Plus size={14} />
                  加入输出规则
                </button>
                <small className="semantic-node-id">{selected.id}</small>
              </div>
            ) : (
              <div className="semantic-nothing-selected">
                <Scan size={25} />
                <span>未选择构件</span>
              </div>
            )
          ) : (
            <div className="semantic-output-editor">
              <label>
                输出模板
                <textarea
                  ref={ruleInput}
                  aria-label="语义输出模板"
                  rows={7}
                  value={ruleToText(construction.rule)}
                  onChange={(event) =>
                    changeConstruction((before) => ({
                      ...before,
                      rule: ruleFromText(event.target.value),
                    }))
                  }
                />
              </label>
              <div className="semantic-reference-list">
                {construction.nodes.map((node) => (
                  <button
                    type="button"
                    key={node.id}
                    title={`引用 ${node.name}`}
                    onClick={() => insertReference(node.id)}
                  >
                    <Plus size={12} />
                    {node.name}
                  </button>
                ))}
              </div>
              <button
                type="button"
                className="semantic-secondary"
                onClick={() =>
                  changeConstruction((before) => ({
                    ...before,
                    rule: mechanicalRule(before.nodes),
                  }))
                }
              >
                <RotateCcw size={14} />
                按原内容逐行机械拼接
              </button>
              <h4>实际输出</h4>
              <section aria-label="语义块实际输出">
                <pre className="semantic-actual-output">{compiled.output}</pre>
              </section>
              {compiled.diagnostics.length > 0 && (
                <ul className="semantic-rule-errors" role="alert">
                  {compiled.diagnostics.map((issue, index) => (
                    // biome-ignore lint/suspicious/noArrayIndexKey: Compiler diagnostics can repeat verbatim and contain no editable or retained item state.
                    <li key={index}>{issue.message}</li>
                  ))}
                </ul>
              )}
            </div>
          )}
        </section>
      </div>
      {localError && (
        <p role="alert" className="semantic-rule-errors">
          {localError}
        </p>
      )}
      <div className="semantic-builder-footer">
        <span>
          {compiled.diagnostics.length
            ? "请修正输出规则后保存"
            : "透明背景 · 完整外接框参与排版"}
        </span>
        <div>
          <button type="button" onClick={onCancel}>
            <X size={15} />
            取消
          </button>
          <button
            type="button"
            className="semantic-save"
            onClick={save}
            disabled={compiled.diagnostics.length > 0}
          >
            <Check size={15} />
            写入文档
          </button>
        </div>
      </div>
    </section>
  );
}
