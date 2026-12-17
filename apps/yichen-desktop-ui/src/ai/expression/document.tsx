import { ArrowLeft, Minimize2 } from "lucide-react";
import { Component, memo, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { useTargetMenu } from "../conversation-targets.js";
import type { ContextMenuCommand } from "../../ui/context-menu-layer.js";
import { ExpressionMenu, type ExpressionMenuEvent } from "./expression-menu.js";
import { appEntry } from "./app.js";
import { htmlEntry } from "./html.js";
import type { ExpressionEntry } from "./entry.js";
import { visualEntries } from "./visual.js";
import { widgetEntries } from "./widgets.js";
import "./document.css";

export type ExpressionScope = Readonly<{
  identity: string;
  streaming: boolean;
  shared?: boolean;
  onFollowUp?: ((text: string) => void) | undefined;
  media?: ReadonlyMap<string, ReactNode> | undefined;
}>;

export const expressionEntries = [...visualEntries, ...widgetEntries, appEntry, htmlEntry];
const catalog = new Map(expressionEntries.map(entry => [entry.type, entry]));
const record = (input: unknown): input is Record<string, unknown> =>
  input !== null && typeof input === "object" && !Array.isArray(input);

function parseView(input: unknown) {
  if (!record(input) || typeof input.type !== "string" || (input.version !== undefined && input.version !== 1)) return null;
  return catalog.get(input.type)?.parse(input) ?? null;
}

type View = NonNullable<ReturnType<ExpressionEntry["parse"]>>;
export function parseExpression(source: string) {
  if (source.length > 16_384) return null;
  try {
    const input: unknown = JSON.parse(source);
    if (!record(input) || (input.version !== undefined && input.version !== 1)) return null;
    const title = input.title ?? "";
    if (typeof title !== "string" || title.length > 128) return null;
    const views: View[] = [];
    if (input.type === "group") {
      if (!Array.isArray(input.views) || !input.views.length || input.views.length > 4 || !record(input.values)) return null;
      for (const item of input.views) {
        if (!record(item) || "values" in item || !["bar", "line", "pie", "table"].includes(String(item.type))) return null;
        const view = parseView({ ...item, values: input.values });
        if (!view) return null;
        views.push(view);
      }
    } else {
      const view = parseView(input);
      if (!view) return null;
      views.push(view);
    }
    return { title, views, sharedRun: input.type === "app", summary: [title, ...views.map(view => view.summary)].filter(Boolean).join(" · ") };
  } catch { return null; }
}

class IsolatedView extends Component<{ children: ReactNode; fallback: ReactNode }> {
  override state = { failed: false };
  static getDerivedStateFromError() { return { failed: true }; }
  override render() { return this.state.failed ? this.props.fallback : this.props.children; }
}

export function ConversationExpression({ source, scope, index, fallback }: Readonly<{
  source: string; scope: ExpressionScope; index: number; fallback: ReactNode;
}>) {
  const parsed = useMemo(() => parseExpression(source), [source]);
  const [expanded, expand] = useState(false);
  const [showCode, setShowCode] = useState(false);
  const [copied, setCopied] = useState(false);
  const target = useTargetMenu("图表与互动", JSON.stringify([scope.identity, index, source, scope.streaming, !!scope.shared, !!scope.onFollowUp]));
  const frame = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!expanded) return;
    const root = frame.current;
    if (!root) return;
    const doc = root.ownerDocument;
    const listener = (event: KeyboardEvent) => {
      const ElementType = doc.defaultView?.Element;
      if (event.key === "Escape" && !event.defaultPrevented &&
          !(ElementType && event.target instanceof ElementType && event.target.closest('[role="menu"]'))) {
        event.preventDefault();
        expand(false);
        root.focus({ preventScroll: true });
      }
    };
    doc.addEventListener("keydown", listener);
    return () => doc.removeEventListener("keydown", listener);
  }, [expanded]);
  useEffect(() => {
    if (!copied) return;
    const timer = window.setTimeout(() => setCopied(false), 1800);
    return () => window.clearTimeout(timer);
  }, [copied]);
  if (!parsed) return fallback;
  const visibleCode = showCode && !scope.streaming;
  const label = parsed.title || "图表与互动 " + index;
  function openMenu(event: ExpressionMenuEvent, extra: readonly ContextMenuCommand[] = []) {
    const root = frame.current;
    const ElementType = root?.ownerDocument.defaultView?.Element;
    if (!root || !ElementType || event.defaultPrevented || !(event.target instanceof ElementType) || !root.contains(event.target)) return;
    if (event.target.closest("input, textarea, select, [contenteditable=true], a, audio, video")) return;
    const selection = root.ownerDocument.getSelection?.();
    if (selection && !selection.isCollapsed && root.contains(selection.anchorNode)) return;

    const commands: ContextMenuCommand[] = [...extra];
    if (!scope.streaming) {
      const view = event.target.closest(".yc-expression__view") ?? root;
      const plots = view.querySelectorAll<SVGSVGElement>("svg[data-expression-plot]");
      const svg = event.target.closest<SVGSVGElement>("svg[data-expression-plot]") ?? (plots.length === 1 ? plots[0] : null);
      if (!scope.shared && !visibleCode && svg) commands.push({ commandId: "save-chart", label: "图片另存为…", run: () => {
        target.run(async () => {
          const { savePlot } = await import("./save-plot.js");
          if (!frame.current?.contains(svg)) throw new Error("图表已更新");
          await savePlot(svg);
        }, "未能确认图片已保存。");
      }});
      const followUp = scope.shared ? undefined : scope.onFollowUp;
      if (followUp) commands.push({ commandId: "ask", label: "针对这项追问",
        run: () => followUp("关于上文第 " + index + " 项（" + summary.slice(0, 384) + "）：") });
      commands.push(
        { commandId: "copy", label: "复制可读内容", run: () => target.run(async () => {
          await navigator.clipboard.writeText(summary);
          setCopied(true);
        }, "未能复制") },
        { commandId: "source", label: visibleCode ? "返回预览" : "查看源码", run: () => setShowCode(!visibleCode) },
      );
    }
    commands.push({ commandId: "expand", label: expanded ? "缩小" : "放大", run: () => expand(!expanded) });
    if ("key" in event) target.onKeyDown(event, commands);
    else target.onContextMenu(event, commands);
  }
  const { summary } = parsed;
  // The app is a bounded local-state interpreter. Shared HTML only gets its static preview.
  const allowRun = !scope.streaming && !visibleCode && (!scope.shared || parsed.sharedRun);
  return <IsolatedView fallback={fallback}>
    <div ref={frame} className="yc-expression" data-expanded={expanded} role="group" aria-label={label}
      tabIndex={0} aria-haspopup="menu" onContextMenu={event => openMenu(event)}
      onKeyDown={event => {
        if (event.key === "ContextMenu" || (event.shiftKey && event.key === "F10")) openMenu(event);
      }}>
      {(expanded || visibleCode) && <div className="yc-expression__exit">
        {visibleCode && <button type="button" title="返回预览" aria-label="返回预览" onClick={() => setShowCode(false)}>
          <ArrowLeft size={16} /></button>}
        {expanded && <button type="button" title="缩小" aria-label="缩小" onClick={() => {
          expand(false);
          frame.current?.focus({ preventScroll: true });
        }}><Minimize2 size={16} /></button>}
      </div>}
      {parsed.title.trim() && <strong className="yc-expression__title">{parsed.title}</strong>}
      {copied && <span className="yc-expression__notice" role="status">已复制</span>}
      {/* Keep the context stable as prose streams past an already rendered plot. */}
      <ExpressionMenu.Provider value={scope.streaming ? null : openMenu}>
        <div hidden={visibleCode}><StableViews views={parsed.views} allowRun={allowRun} /></div>
      </ExpressionMenu.Provider>
      {visibleCode && fallback}
      {target.overlay}
    </div>
  </IsolatedView>;
}

// A later snapshot can append prose without re-mounting or resetting prior controls.
const StableViews = memo(function StableViews({ views, allowRun }: { views: readonly View[]; allowRun: boolean }) {
  return <>{views.map((view, i) => <div key={i} className="yc-expression__view">{view.render({ allowRun })}</div>)}</>;
});

export const ConversationMath = memo(function ConversationMath({ tex, display, raw }: {
  tex: string; display: boolean; raw: string;
}) {
  const node = useRef<HTMLSpanElement>(null);
  useEffect(() => {
    const target = node.current;
    if (!target || !tex.trim() || tex.length > 1024) return;
    let current = true;
    void import("katex").then(({ render }) => {
      if (!current) return;
      render(tex, target, { displayMode: display, output: "mathml", trust: false, strict: "error",
        throwOnError: true, maxSize: 12, maxExpand: 100 });
    }).catch(() => { if (current) target.textContent = raw; });
    return () => { current = false; };
  }, [tex, display, raw]);
  return <span className={display ? "yc-math yc-math--display" : "yc-math"} ref={node}>{raw}</span>;
});
