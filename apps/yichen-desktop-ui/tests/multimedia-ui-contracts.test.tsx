import assert from "node:assert/strict";
import test from "node:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { renderToStaticMarkup } from "react-dom/server";
import { type DisplayMode, type InstanceSnapshot, type ModulePort, type ModuleSnapshot, type PlaylistEntry } from "../src/modules/multimedia/contracts.js";
import { App } from "../src/modules/multimedia/ui/app.js";
import { formatTime } from "../src/modules/multimedia/ui/common.js";
import { BrowserPage, MediaEntryRow } from "../src/modules/multimedia/ui/library.js";
import { CommentsPanel, NoteEditor } from "../src/modules/multimedia/ui/panels.js";
import { ResourceDetails } from "../src/modules/multimedia/ui/resource-details.js";
import { ResourceSidebar } from "../src/modules/multimedia/ui/shell.js";
import { inspectionResource } from "../src/modules/multimedia/ui/use-resource-details.js";

const preview: PlaylistEntry = {
  id: "preview-only", ref: { kind: "preview", id: "preview-only" }, title: "隔离预览素材",
  availability: "unchecked",
};

function fixture(mode: DisplayMode = "page", count = 1) {
  const instance: InstanceSnapshot = {
    id: "instance-1", name: "播放器 1", mode, current: null, queue: [],
    currentEntryId: null, context: null, repeat: "sequence", note: "共同草稿",
    loading: false, message: null,
    media: { status: "idle", currentTime: 0, duration: null, volume: .65,
      muted: false, rate: 1, picture: "unknown", width: 0, height: 0, error: null },
  };
  const snapshot: ModuleSnapshot = {
    instances: Array.from({ length: count }, (_, index) => ({ ...instance, id: `instance-${index + 1}`, name: `播放器 ${index + 1}` })),
    activeInstanceId: instance.id,
    playlists: [{ id: "playlist-1", name: "试听歌单", entries: [preview] }], recent: [], notice: null,
  };
  const module = { snapshot: () => snapshot } as ModulePort;
  return { instance, snapshot, module };
}

test("all four displays project one media mount and never create a media owner", () => {
  for (const mode of ["page", "compact", "audio", "study"] as const) {
    const { module } = fixture(mode);
    const markup = renderToStaticMarkup(<App module={module} previewEntries={[preview]} onOpenFiles={() => {}} />);
    assert.equal((markup.match(/data-testid="media-mount"/g) ?? []).length, 1, mode);
    assert.equal((markup.match(/aria-label="(?:整页|小窗|音频|学习)显示"/g) ?? []).length, 4, mode);
    assert.doesNotMatch(markup, /<(?:video|audio)(?:\s|>)/, mode);
    assert.match(markup, new RegExp(`data-display-mode="${mode}"`));
    if (mode === "audio") {
      assert.match(markup, /aria-label="媒体画面" hidden=""/);
      assert.doesNotMatch(markup, /<textarea|aria-label="资源导航"|aria-label="日志、评论与播放器控制"/);
    }
    if (mode === "study" || mode === "compact") assert.match(markup, /共同草稿/);
    if (mode === "compact") assert.match(markup, /<textarea[^>]*rows="2"/);
  }
});

test("separate projections have unique tab and panel IDs with local label references", () => {
  const { module } = fixture("page", 2);
  const markup = renderToStaticMarkup(<><App module={module} instanceId="instance-1" showModuleRail={false} />
    <App module={module} instanceId="instance-2" showModuleRail={false} /></>);
  const ids = [...markup.matchAll(/\sid="([^"]+)"/gu)].map(match => match[1]!);
  assert.equal(new Set(ids).size, ids.length);
  const panels = [...markup.matchAll(/role="tabpanel" id="([^"]+)" aria-labelledby="([^"]+)"/gu)];
  assert.equal(panels.length, 4);
  for (const panel of panels) assert.ok(ids.includes(panel[2]!));
  assert.ok(!ids.includes("mm-tab-queue") && !ids.includes("mm-panel-controls"));
});

test("real resource directory stays empty even when module playlists contain previews", () => {
  const { instance, snapshot, module } = fixture();
  const markup = renderToStaticMarkup(<BrowserPage browser="resources" playlistId={null}
    instance={instance} snapshot={snapshot} module={module} perform={() => {}}
    onBack={() => {}} onPlaylist={() => {}} onAddCurrent={() => {}} onInspect={() => {}} />);
  assert.match(markup, /0 项资源/);
  assert.match(markup, /资源服务尚未接入/);
  assert.doesNotMatch(markup, /隔离预览素材|mm-entry-row/);
});

test("paged media catalogs keep empty-page navigation enabled and distinguish read failures", () => {
  const { instance, snapshot, module } = fixture();
  const props = { browser: "resources" as const, playlistId: null, instance, snapshot, module,
    perform: () => {}, onBack: () => {}, onPlaylist: () => {}, onAddCurrent: () => {}, onInspect: () => {} };
  const catalog = { entries: [], loading: false, message: null,
    filters: { source: "external" as const, query: "", moduleId: "netmusic", providerId: null,
      modules: [{ id: "netmusic", label: "Network music" }], providers: [],
      selectSource() {}, selectModule() {}, selectProvider() {}, search() {} },
    pagination: { page: 2, totalCount: null, hasPrevious: true, hasNext: true, previous() {}, next() {} },
  };
  const empty = renderToStaticMarkup(<BrowserPage {...props} catalog={catalog} />);
  assert.match(empty, /本页暂无媒体资源/u);
  assert.match(empty, /aria-label="返回播放器"/u);
  assert.doesNotMatch(empty, /aria-label="下一页资源"[^>]*disabled/u);
  const failed = renderToStaticMarkup(<BrowserPage {...props} catalog={{ ...catalog, error: "目录读取失败" }} />);
  assert.match(failed, /role="alert">目录读取失败/u);
  assert.doesNotMatch(failed, /本页暂无媒体资源|暂无媒体资源/u);
});

test("production initial player does not import or expose preview fixtures", () => {
  const { module } = fixture();
  const markup = renderToStaticMarkup(<App module={module} />);
  assert.match(markup, /播放队列/);
  assert.doesNotMatch(markup, /预览素材|独立预览来源|隔离预览素材|打开文件/);
  assert.doesNotMatch(markup, /播放中/);
});

test("the module rail disables new instance creation at five independent instances", () => {
  const { module } = fixture("page", 5);
  const markup = renderToStaticMarkup(<App module={module} previewEntries={[]} onOpenFiles={() => {}} />);
  assert.match(markup, /5\/5/);
  assert.match(markup, /aria-label="新建多媒体实例"[^>]*disabled=""/);
  assert.equal((markup.match(/aria-label="关闭实例 播放器 /g) ?? []).length, 5);
});

test("notes are a draft textarea without save, import or export actions", () => {
  const { instance } = fixture();
  const markup = renderToStaticMarkup(<NoteEditor instance={instance} value="尚未接受的草稿" onChange={() => {}} />);
  assert.match(markup, /aria-label="日志内容"/);
  assert.match(markup, /尚未接受的草稿/);
  assert.doesNotMatch(markup, /保存|导入|导出|<button/);
});

test("comments remain a read-only empty projection", () => {
  const { module, instance } = fixture();
  const markup = renderToStaticMarkup(<CommentsPanel module={module} instance={instance} perform={() => {}} />);
  assert.match(markup, /只读/);
  assert.match(markup, /评论材料尚未接入/);
  assert.doesNotMatch(markup, /textarea|<input|发布|发送/);
});

test("invalid references are visibly distinct without silently dropping their messages", () => {
  const markup = renderToStaticMarkup(<MediaEntryRow entry={{ ...preview, availability: "invalid", message: "找不到资源 ID" }}
    index={0} onPlay={() => {}} />);
  assert.match(markup, /is-invalid/);
  assert.match(markup, /找不到资源 ID/);
});

test("resource, playlist and recent rows expose selection and separate native info/play actions", () => {
  const { instance, snapshot, module } = fixture();
  const entry: PlaylistEntry = { id: "selected", ref: { kind: "local", resourceId: "package", itemId: "b" },
    title: "Selected B", availability: "unchecked" };
  snapshot.playlists = [{ id: "list", name: "Library", entries: [entry] }];
  snapshot.recent = [{ ref: entry.ref, title: entry.title, playedAt: 1 }];
  for (const browser of ["resources", "playlists", "recent"] as const) {
    const markup = renderToStaticMarkup(<BrowserPage browser={browser} playlistId={browser === "playlists" ? "list" : null}
      instance={instance} snapshot={snapshot} module={module} perform={() => {}} onBack={() => {}}
      onPlaylist={() => {}} onAddCurrent={() => {}} onInspect={() => {}} selectedRef={entry.ref}
      onUseResource={() => {}} catalog={{ entries: [entry], loading: false, message: null }} />);
    assert.match(markup, /is-selected/u, browser);
    assert.match(markup, /<button type="button"[^>]*aria-label="查看 Selected B"[^>]*aria-pressed="true"/u, browser);
    assert.match(markup, /<button type="button"[^>]*aria-label="查看 Selected B 信息"/u, browser);
    assert.match(markup, /<button type="button"[^>]*aria-label="播放 Selected B"/u, browser);
  }
});

test("inspecting an unresolved row never borrows another source's metadata, revision or reveal authority", () => {
  const { instance, snapshot, module } = fixture();
  instance.current = { ref: { kind: "local", resourceId: "package", itemId: "a" }, title: "Playing A",
    revision: "accepted-source-a", mimeType: "audio/accepted-a", location: "accepted-location-a" };
  instance.context = { kind: "playlist", id: "active", name: "Accepted queue A" };
  const inspection: PlaylistEntry = { id: "b", ref: { kind: "local", resourceId: "package", itemId: "b" },
    title: "Selected B", subtitle: "Catalog description", resourceRevision: "catalog-record-b", availability: "unchecked" };
  const port = { load: async () => { throw new Error("an unresolved row must not request details"); }, reveal: async () => {} };
  assert.equal(inspectionResource(instance, inspection), null);
  assert.equal(inspectionResource(instance, { ...inspection, ref: instance.current.ref }), instance.current);
  const sidebar = renderToStaticMarkup(<ResourceSidebar instance={instance} snapshot={snapshot} browser="resources"
    module={module} perform={() => {}} onBrowse={() => {}} inspection={inspection} hasResourceDetails />);
  assert.match(sidebar, /选中资源|Selected B/u);
  assert.match(sidebar, /aria-label="查看选中资源信息"/u);
  assert.match(sidebar, /aria-label="资源凭证"[^>]*disabled/u);
  assert.match(sidebar, /aria-label="打开所在位置"[^>]*disabled/u);
  const details = renderToStaticMarkup(<ResourceDetails instance={instance} inspection={inspection} port={port} onBack={() => {}} />);
  assert.match(details, /aria-label="选中资源信息"/u);
  assert.match(details, /Catalog description|列表记录版本|catalog-record-b/u);
  assert.match(details, /正式资料暂不可用/u);
  assert.doesNotMatch(details, /刷新资源资料|正式资源资料|打开资源目录/u);
  for (const markup of [sidebar, details]) {
    assert.doesNotMatch(markup, /Playing A|accepted-source-a|audio\/accepted-a|accepted-location-a|Accepted queue A/u);
  }
});

test("time formatting contains unavailable and non-finite media durations", () => {
  assert.equal(formatTime(null), "--:--");
  assert.equal(formatTime(Infinity), "--:--");
  assert.equal(formatTime(-2), "0:00");
  assert.equal(formatTime(125.7), "2:05");
});

test("audio fallback hides only the video and keeps timed overlays above artwork", () => {
  const css = readFileSync(resolve(process.cwd(), "apps/yichen-desktop-ui/src/modules/multimedia/ui/app.css"), "utf8");
  assert.doesNotMatch(css, /\.mm-stage\.is-audio-source\s+\.mm-media-mount\s*\{[^}]*visibility:\s*hidden/s);
  assert.match(css, /\.mm-stage\.is-audio-source\s+\.mm-media-mount video[^{}]*\{[^}]*visibility:\s*hidden/);
  assert.match(css, /\.mm-media-mount\s*\{[^}]*z-index:\s*1/);
  assert.match(css, /\.mm-media-mount > canvas\s*\{[^}]*z-index:\s*1/);
  assert.match(css, /\.mm-stage-art\s*\{[^}]*z-index:\s*0/);
  assert.match(css, /\.mm-app\.mm-mode-compact\s+\.mm-stage-play\s*\{[^}]*display:\s*none/u,
    "the compact transport already owns play; a second centered play overlay must not obscure captions in its short viewport");
});

test("the app is parent-sized and responds to its host instead of fixing itself to the viewport", () => {
  const css = readFileSync(resolve(process.cwd(), "apps/yichen-desktop-ui/src/modules/multimedia/ui/app.css"), "utf8");
  const app = css.match(/\.mm-app\s*\{([^}]+)\}/s)?.[1] ?? "";
  assert.match(app, /position:\s*relative/);
  assert.match(app, /width:\s*100%/);
  assert.match(app, /height:\s*100%/);
  assert.match(app, /container:\s*multimedia\s*\/\s*size/);
  assert.doesNotMatch(app, /position:\s*fixed|inset:\s*0|100(?:d?vh|vw)/);
  assert.match(css, /@container multimedia \(max-width: 620px\)/);
  assert.match(css, /\.mm-media-mount video\s*\{[^}]*position:\s*absolute[^}]*object-fit:\s*contain/);
});
