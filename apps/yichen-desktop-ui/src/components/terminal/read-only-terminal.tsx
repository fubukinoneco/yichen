import {
  Bot,
  ExternalLink,
  Maximize2,
  Minimize2,
  MoveDiagonal2,
  SquareTerminal,
  X,
} from "lucide-react";
import {
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import { createPortal } from "react-dom";
import { effectAttributes } from "../../design/effects.js";
import { resizeDirections } from "../../windows/window-interaction.js";
import {
  createTerminalCoordinator,
  type TerminalViewSnapshot,
} from "./terminal-coordinator.js";
import type { TerminalSourceId } from "./terminal-source-port.js";
import { useTerminalWindow } from "./terminal-window.js";
import { WorkbenchAgentsPanel } from "./workbench-agents-panel.js";

const sourceOptions: ReadonlyArray<
  Readonly<{ id: TerminalSourceId; label: string }>
> = [
  { id: "llm_workbench", label: "LLM 工作台" },
  { id: "yichen_architecture", label: "易辰架构" },
  { id: "beichen_hub", label: "北辰中枢" },
];

export function FullPageTerminal({
  trigger = "full_page",
}: Readonly<{
  trigger?: "full_page" | "status_summary";
}>) {
  const [open, setOpen] = useState(false);

  if (open) {
    const panel = <ReadOnlyTerminalPanel onClose={() => setOpen(false)} />;
    const portalRoot = typeof document === "undefined" ? null : document.body;
    return portalRoot === null ? panel : createPortal(panel, portalRoot);
  }

  return (
    <button
      className={
        trigger === "status_summary"
          ? "system-job-status__terminal-trigger"
          : "full-page-terminal-trigger"
      }
      type="button"
      aria-label="打开运行终端"
      title="打开运行终端"
      onClick={() => setOpen(true)}
      {...effectAttributes("press_feedback")}
    >
      <SquareTerminal size={17} aria-hidden="true" />
      {trigger === "status_summary" ? <span>终端</span> : null}
    </button>
  );
}

function ReadOnlyTerminalPanel({ onClose }: Readonly<{ onClose: () => void }>) {
  const { coordinator, snapshot } = useTerminalProjection();

  return (
    <ReadOnlyTerminalView
      snapshot={snapshot}
      onSelectSource={coordinator.selectSource}
      onSetPaused={coordinator.setPaused}
      onClose={onClose}
    />
  );
}

export function SystemTerminalView({
  active,
  presentation,
  onOpenFullPage,
}: Readonly<{
  active: boolean;
  presentation: "sidebar" | "full";
  onOpenFullPage?: (() => void) | undefined;
}>) {
  if (!active) return null;
  return (
    <ActiveSystemTerminalView
      presentation={presentation}
      onOpenFullPage={onOpenFullPage}
    />
  );
}

function ActiveSystemTerminalView({
  presentation,
  onOpenFullPage,
}: Readonly<{
  presentation: "sidebar" | "full";
  onOpenFullPage?: (() => void) | undefined;
}>) {
  const { coordinator, snapshot } = useTerminalProjection();

  return (
    <ReadOnlyTerminalView
      presentation={presentation}
      snapshot={snapshot}
      onSelectSource={coordinator.selectSource}
      onSetPaused={coordinator.setPaused}
      onOpenFullPage={onOpenFullPage}
    />
  );
}

function useTerminalProjection() {
  const coordinator = useMemo(() => createTerminalCoordinator(), []);
  const snapshot = useSyncExternalStore(
    coordinator.subscribe,
    coordinator.getSnapshot,
    coordinator.getSnapshot,
  );

  useEffect(() => () => coordinator.dispose(), [coordinator]);
  return { coordinator, snapshot };
}

export function ReadOnlyTerminalView({
  snapshot,
  onSelectSource,
  onSetPaused,
  onClose,
  onOpenFullPage,
  presentation = "floating",
}: Readonly<{
  snapshot: TerminalViewSnapshot;
  onSelectSource: (sourceId: TerminalSourceId) => void;
  onSetPaused?: ((paused: boolean) => void) | undefined;
  onClose?: (() => void) | undefined;
  onOpenFullPage?: (() => void) | undefined;
  presentation?: "floating" | "sidebar" | "full" | undefined;
}>) {
  const instanceId = `terminal-${useId().replace(/[^A-Za-z0-9_-]/gu, "")}`;
  const outputPanelId = `${instanceId}-output`;
  const outputRef = useRef<HTMLOListElement>(null);
  const closeButtonRef = useRef<HTMLButtonElement>(null);
  const [stickToBottom, setStickToBottom] = useState(true);
  const [agentPane, setAgentPane] = useState(false);
  const floating = presentation === "floating";
  const windowFrame = useTerminalWindow(floating);
  const activeSource =
    sourceOptions.find((source) => source.id === snapshot.sourceId) ??
    sourceOptions[0];
  const outputLines = keyedLines(snapshot.lines);

  useEffect(() => {
    closeButtonRef.current?.focus();
  }, []);

  useEffect(() => {
    onSetPaused?.(agentPane);
    return () => onSetPaused?.(false);
  }, [agentPane, onSetPaused]);

  useEffect(() => {
    const output = outputRef.current;
    if (output === null || !stickToBottom) return;
    output.scrollTop = output.scrollHeight;
  });

  const handleScroll = () => {
    const output = outputRef.current;
    if (output === null) return;
    const distanceFromBottom =
      output.scrollHeight - output.scrollTop - output.clientHeight;
    setStickToBottom(distanceFromBottom < 8);
  };

  return (
    <section
      className={`read-only-terminal read-only-terminal--${presentation}`}
      aria-label="运行终端"
      style={windowFrame.style}
      onKeyDown={(event) => {
        if (event.key !== "Escape" || onClose === undefined) return;
        event.preventDefault();
        event.stopPropagation();
        onClose();
      }}
      {...effectAttributes("fade_in")}
    >
      <header
        role="toolbar"
        aria-label="终端窗口控制"
        className="read-only-terminal-header"
        data-draggable={floating && !windowFrame.maximized}
        onPointerDown={(event) => windowFrame.start(event, null)}
        onDoubleClick={(event) => {
          if (floating && !(event.target as HTMLElement).closest("button"))
            windowFrame.toggleMaximized();
        }}
        {...windowFrame.pointerEvents}
      >
        <div>
          <SquareTerminal size={16} aria-hidden="true" />
          <strong>
            运行终端 · {agentPane ? "智能体" : activeSource?.label}
          </strong>
          <span
            className="read-only-terminal-status"
            data-status={agentPane ? "ready" : snapshot.status}
          >
            <span aria-hidden="true" />
            {agentPane ? "只读" : statusLabel(snapshot.status)}
          </span>
        </div>
        <div className="read-only-terminal-window-actions">
          {floating ? (
            <button
              type="button"
              aria-label={
                windowFrame.maximized ? "还原终端大小" : "最大化运行终端"
              }
              title={windowFrame.maximized ? "还原大小" : "最大化"}
              onClick={windowFrame.toggleMaximized}
            >
              {windowFrame.maximized ? (
                <Minimize2 size={15} />
              ) : (
                <Maximize2 size={15} />
              )}
            </button>
          ) : null}
          {onClose !== undefined ? (
            <button
              ref={closeButtonRef}
              type="button"
              aria-label="关闭运行终端"
              title="关闭运行终端"
              onClick={onClose}
              {...effectAttributes("press_feedback")}
            >
              <X size={16} aria-hidden="true" />
            </button>
          ) : onOpenFullPage !== undefined ? (
            <button
              type="button"
              data-action="open"
              aria-label="打开完整系统运行终端页面"
              title="打开完整页面"
              onClick={onOpenFullPage}
              {...effectAttributes("press_feedback")}
            >
              <ExternalLink size={15} aria-hidden="true" />
            </button>
          ) : null}
        </div>
      </header>
      <div
        className="read-only-terminal-sources"
        role="tablist"
        aria-label="运行终端来源"
        aria-orientation="vertical"
      >
        <div className="read-only-terminal-brand" aria-hidden="true">
          <SquareTerminal size={16} />
          <span>TERMINAL</span>
        </div>
        <button
          key="llm_workbench_agents"
          id={`${instanceId}-tab-llm_workbench_agents`}
          data-terminal-source="llm_workbench_agents"
          type="button"
          role="tab"
          aria-selected={agentPane}
          aria-controls={outputPanelId}
          tabIndex={agentPane ? 0 : -1}
          onClick={() => setAgentPane(true)}
          {...effectAttributes("press_feedback")}
        >
          <Bot size={14} aria-hidden="true" />
          <span className="read-only-terminal-source-label">智能体</span>
        </button>
        {sourceOptions.map((source) => {
          const selected = !agentPane && source.id === snapshot.sourceId;
          return (
            <button
              key={source.id}
              id={`${instanceId}-tab-${source.id}`}
              data-terminal-source={source.id}
              type="button"
              role="tab"
              aria-selected={selected}
              aria-controls={outputPanelId}
              tabIndex={selected ? 0 : -1}
              onClick={() => {
                setAgentPane(false);
                onSelectSource(source.id);
              }}
              {...effectAttributes("press_feedback")}
            >
              <span
                className="read-only-terminal-source-dot"
                aria-hidden="true"
              />
              <span className="read-only-terminal-source-label">
                {source.label}
              </span>
            </button>
          );
        })}
      </div>

      <div
        id={outputPanelId}
        className="read-only-terminal-main"
        role="tabpanel"
        aria-labelledby={`${instanceId}-tab-${
          agentPane ? "llm_workbench_agents" : snapshot.sourceId
        }`}
      >
        {agentPane ? (
          <WorkbenchAgentsPanel />
        ) : (
          <ol
            ref={outputRef}
            className="read-only-terminal-output"
            aria-label={`${activeSource?.label ?? "运行"}终端输出`}
            aria-live="polite"
            aria-busy={snapshot.status === "loading"}
            onScroll={handleScroll}
          >
            {snapshot.lines.length === 0 ? (
              <li className="read-only-terminal-empty">
                <code>{emptyOutput(snapshot.status)}</code>
              </li>
            ) : (
              outputLines.map(({ key, line, lineNumber }) => (
                <li key={key}>
                  <span aria-hidden="true">
                    {String(lineNumber).padStart(3, "0")}
                  </span>
                  <code>{line}</code>
                </li>
              ))
            )}
          </ol>
        )}
      </div>
      {floating && !windowFrame.maximized
        ? resizeDirections.map((direction) => (
            <button
              key={direction}
              type="button"
              className={`window-resize-handle terminal-resize-handle resize-${direction}`}
              aria-label={`调整终端大小 ${direction}`}
              title="调整终端大小"
              onPointerDown={(event) => windowFrame.start(event, direction)}
              {...windowFrame.pointerEvents}
              onKeyDown={(event) => {
                const delta = event.shiftKey ? 40 : 10;
                const dx =
                  event.key === "ArrowRight"
                    ? delta
                    : event.key === "ArrowLeft"
                      ? -delta
                      : 0;
                const dy =
                  event.key === "ArrowDown"
                    ? delta
                    : event.key === "ArrowUp"
                      ? -delta
                      : 0;
                if (dx || dy) {
                  event.preventDefault();
                  windowFrame.resizeBy(direction, dx, dy);
                }
              }}
            >
              {direction === "se" ? (
                <MoveDiagonal2 size={12} aria-hidden="true" />
              ) : null}
            </button>
          ))
        : null}
    </section>
  );
}

function keyedLines(
  lines: ReadonlyArray<string>,
): ReadonlyArray<Readonly<{ key: string; line: string; lineNumber: number }>> {
  const occurrences = new Map<string, number>();
  let lineNumber = 0;
  return lines.map((line) => {
    lineNumber += 1;
    const occurrence = (occurrences.get(line) ?? 0) + 1;
    occurrences.set(line, occurrence);
    return { key: `${line}:${occurrence}`, line, lineNumber };
  });
}

function statusLabel(status: TerminalViewSnapshot["status"]): string {
  switch (status) {
    case "idle":
      return "待连接";
    case "loading":
      return "读取中";
    case "ready":
      return "只读";
    case "error":
      return "暂不可用";
  }
}

function emptyOutput(status: TerminalViewSnapshot["status"]): string {
  if (status === "error") return "terminal.source_unavailable";
  if (status === "loading") return "terminal.source_connecting";
  return "terminal.awaiting_source";
}
