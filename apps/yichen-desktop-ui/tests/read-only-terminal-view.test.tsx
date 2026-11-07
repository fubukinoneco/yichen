import assert from "node:assert/strict";
import test from "node:test";

import { renderToStaticMarkup } from "react-dom/server";

import {
  FullPageTerminal,
  ReadOnlyTerminalView,
  SystemTerminalView,
} from "../src/components/terminal/read-only-terminal.js";
import {
  constrainTerminalRect,
  resizeTerminalRect,
} from "../src/components/terminal/terminal-window.js";

test("closed full-page terminal renders only its compact lower-left trigger", () => {
  const html = renderToStaticMarkup(<FullPageTerminal />);

  assert.match(html, /class="full-page-terminal-trigger"/u);
  assert.match(html, /aria-label="打开运行终端"/u);
  assert.doesNotMatch(html, /role="tablist"/u);
});

test("status summary reuses the terminal launcher with a visible label", () => {
  const html = renderToStaticMarkup(
    <FullPageTerminal trigger="status_summary" />,
  );

  assert.match(html, /class="system-job-status__terminal-trigger"/u);
  assert.match(html, /aria-label="打开运行终端"/u);
  assert.match(html, />终端</u);
  assert.doesNotMatch(html, /role="tablist"/u);
});

test("read-only terminal exposes three source tabs and no input or refresh", () => {
  const html = renderToStaticMarkup(
    <ReadOnlyTerminalView
      snapshot={{
        sourceId: "yichen_architecture",
        lines: ["[12:00:00] info component.discovery_completed"],
        status: "ready",
        observedAtUnixMs: 100,
      }}
      onSelectSource={() => undefined}
      onClose={() => undefined}
    />,
  );

  assert.match(html, /role="tablist"/u);
  assert.match(html, /LLM 工作台/u);
  assert.match(html, /易辰架构/u);
  assert.match(html, /北辰中枢/u);
  assert.match(html, /aria-selected="true"/u);
  assert.match(html, /关闭运行终端/u);
  assert.match(html, /component\.discovery_completed/u);
  assert.doesNotMatch(html, /<input|<textarea|刷新/u);
});

test("embedded system terminal defaults to LLM and keeps sidebar controls minimal", () => {
  const sidebarHtml = renderToStaticMarkup(
    <SystemTerminalView
      active
      presentation="sidebar"
      onOpenFullPage={() => undefined}
    />,
  );
  const fullHtml = renderToStaticMarkup(
    <SystemTerminalView active presentation="full" />,
  );

  assert.match(sidebarHtml, /read-only-terminal--sidebar/u);
  assert.match(sidebarHtml, /data-terminal-source="llm_workbench"/u);
  assert.match(sidebarHtml, /aria-selected="true"/u);
  assert.match(sidebarHtml, /打开完整系统运行终端页面/u);
  assert.doesNotMatch(sidebarHtml, /关闭运行终端|<input|<textarea|刷新/u);
  assert.match(fullHtml, /read-only-terminal--full/u);
  assert.doesNotMatch(fullHtml, /关闭运行终端|打开完整系统运行终端页面/u);
});

test("inactive system terminal unmounts its active projection", () => {
  const html = renderToStaticMarkup(
    <SystemTerminalView active={false} presentation="sidebar" />,
  );

  assert.equal(html, "");
});

test("floating terminal owns one full-width header and eight resize handles", () => {
  const html = renderToStaticMarkup(
    <ReadOnlyTerminalView
      snapshot={{
        sourceId: "llm_workbench",
        lines: [],
        status: "ready",
        observedAtUnixMs: 1,
      }}
      onSelectSource={() => {}}
      onClose={() => {}}
    />,
  );
  assert.equal((html.match(/aria-label="关闭运行终端"/gu) ?? []).length, 1);
  assert.equal(
    (html.match(/class="window-resize-handle terminal-resize-handle/gu) ?? [])
      .length,
    8,
  );
  assert.ok(
    html.indexOf("read-only-terminal-header") <
      html.indexOf("read-only-terminal-sources"),
  );
  assert.match(html, /最大化运行终端/u);
});

test("terminal resizing and movement stay within desktop and narrow viewports", () => {
  for (const bounds of [
    { width: 1626, height: 937 },
    { width: 390, height: 700 },
  ]) {
    const initial = constrainTerminalRect(
      { x: -99, y: 2000, width: 960, height: 620 },
      bounds,
    );
    for (const direction of [
      "n",
      "ne",
      "e",
      "se",
      "s",
      "sw",
      "w",
      "nw",
    ] as const) {
      for (const delta of [-4000, 4000]) {
        const result = resizeTerminalRect(
          initial,
          direction,
          delta,
          delta,
          bounds,
        );
        assert.ok(result.x >= 8 && result.y >= 8);
        assert.ok(result.x + result.width <= bounds.width - 8);
        assert.ok(result.y + result.height <= bounds.height - 8);
        assert.ok(result.width >= Math.min(320, bounds.width - 16));
        assert.ok(result.height >= Math.min(240, bounds.height - 16));
      }
    }
  }
});
