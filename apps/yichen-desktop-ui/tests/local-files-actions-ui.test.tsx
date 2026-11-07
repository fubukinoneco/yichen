import assert from "node:assert/strict";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";
import type { LocalFileEntryView, LocalFileRootView, ServerAuthorizationManagementRequest, ServerAuthorizationManagementSnapshot, WorkspacePageDeclaration } from "../../../.tmp/yichen-contracts/index.js";
import { ServerAuthorizationPanel, authorizationRuleMatchesDirectory } from "../src/components/server/server-authorization-panel.js";
import { scopedFolderAuthorizationRuntime } from "../src/modules/local-files/local-files-directory-authorization.js";
import { fileCommands, fileListShortcut, nativeFileTransferReadiness } from "../src/modules/local-files/local-files-presentation.js";
import { LocalFileNameEditor, LocalFilesToolbar } from "../src/modules/local-files/local-files-toolbar.js";
import { LocalFilesView } from "../src/modules/local-files/local-files-view.js";
import { authorizationFailure } from "../src/components/server/server-authorization-model.js";
import type { ServerAuthorizationRuntimePort } from "../src/platform/server-authorization-runtime.js";
import type { LocalFileMediaSeed } from "../src/components/component-authoring-api.js";
import { captureLocalFileMediaSeed, componentLocalFileInputKey, consumeComponentLocalFileInput, retainComponentLocalFileInputs } from "../src/components/component-local-file-input.js";
import { localFileMediaCandidates, localFileMediaSeed } from "../src/modules/local-files/local-file-media-launch.js";
import { downloadReplacementConfirmation, fileDownloadMenu } from "../src/modules/local-files/local-files-download.js";
import { ContextMenuLayer } from "../src/ui/context-menu-layer.js";
import { LocalConfirmationLayer } from "../src/ui/confirmation-layer.js";
import { createNativeLocalFilesRuntime } from "../src/platform/local-files-runtime.js";
import type { LocalFilesBrowsePort } from "../src/platform/local-files-runtime.js";
import { LocalFilesWindowSession } from "../src/modules/local-files/local-files-window-sessions.js";

const folder: LocalFileEntryView = { entry_ref: "a".repeat(64), display_name: "资料", kind: "directory", revision: "v1",
  byte_length: null, allowed_actions: ["list", "mkdir", "create_file", "move_rename"], mutation_actions: ["mkdir", "create_file"] };
const file: LocalFileEntryView = { ...folder, kind: "file", display_name: "长文件名称.txt", byte_length: 10,
  allowed_actions: ["delete", "move_rename", "download"], mutation_actions: ["delete", "move_rename"] };
const target = { root_id: "root", root_security_generation: 1, definition_version: 1,
  directory_anchor: `loc:${"b".repeat(64)}:0000000000000001`, display_name: "资料", location: "本地卷 / 资料" };
const management: ServerAuthorizationManagementSnapshot = { schema_version: 1, workspace_id: "host", initialized: true, active: true,
  local_owner: true, groups: [{ group_id: "member", display_name: "普通成员", revision: 1, template_revision: 1,
    template: { schema_version: 1, grants: [], file_rules: [] } }], members: [], permissions: [] };
const runtime: ServerAuthorizationRuntimePort = { source: "local", contextKey: "local-test", manage: async () => ({ kind: "snapshot", snapshot: management }) };

test("toolbar controls come from both actual grants and available implementation; files never get folder authorization", async () => {
  const commands = fileCommands(folder, file, "native_owner", true);
  assert.deepEqual(commands, ["mkdir", "create_file", "rename", "delete"]);
  const html = renderToStaticMarkup(<LocalFilesToolbar commands={commands} disabled={false} onCommand={() => {}} />);
  for (const label of ["新建文件夹", "新建空文件", "重命名", "移入应用回收区"]) assert.match(html, new RegExp(`aria-label="${label}"`));
  for (const label of ["文件夹授权", "上传文件", "下载文件", "永久清理", "移动到"]) assert.equal(html.includes(label), false);
  assert.deepEqual(fileCommands({ ...folder, mutation_actions: [] }, null, "native_owner", true), ["authorization"]);
  const { mutation_actions: _parentMask, ...legacyParent } = folder;
  const { mutation_actions: _entryMask, ...legacyEntry } = file;
  assert.deepEqual(fileCommands(legacyParent, legacyEntry, "native_owner", true), []);
  assert.deepEqual(fileCommands({ ...folder, mutation_actions: [] }, { ...file, mutation_actions: [] }, "native_owner", true), []);
  // Null is malformed transport input, never a legal optional DTO field.
  const rawParent: unknown = { ...folder, mutation_actions: null };
  const rawPage: unknown = { directory_ref: folder.entry_ref, revision: "page-v1", next_cursor: null,
    entries: [{ ...file, mutation_actions: null }] };
  const browseRuntime = createNativeLocalFilesRuntime(async function rawInvoke<T>(command: string): Promise<T> {
    const response: unknown = command === "local_files_enter_root" ? rawParent :
      command === "local_files_list" ? rawPage : assert.fail(`unexpected command: ${command}`);
    return response as T;
  });
  const view = { view_ref: "c".repeat(64), page_generation: 1 };
  const parsedParent = await browseRuntime.enter(view, { key: "root-choice", displayName: "卷", availability: "available", selector: "root-choice" });
  const parsedPage = await browseRuntime.list(view, { directory_ref: folder.entry_ref, cursor: null, page_size: 64 });
  assert.deepEqual(fileCommands(parsedParent, parsedPage.entries[0]!, "native_owner", true), []);
  assert.deepEqual(fileCommands({ ...folder, allowed_actions: ["list", "mkdir", "create_file"] }, file,
    "native_owner", true), ["mkdir", "create_file", "delete"]);
  assert.deepEqual(fileCommands(folder, file, "remote", false), ["upload", "download"]);
  assert.deepEqual(fileCommands(folder, file, "remote", true), ["mkdir", "create_file", "rename", "delete", "upload", "download"]);
  assert.deepEqual(fileCommands(folder, { ...folder, mutation_actions: ["move_rename"] }, "remote", true), ["mkdir", "create_file", "upload"]);
  assert.deepEqual(fileCommands(null, null, "native_owner", true), []);
});

test("name editing exposes the exact logical target and uses a single name field", () => {
  const html = renderToStaticMarkup(<LocalFileNameEditor kind="rename" initialName="中文 <name>.txt" location="本地卷 / 资料"
    busy={false} onCancel={() => {}} onSubmit={() => {}} />);
  assert.match(html, /title="本地卷 \/ 资料"/);
  assert.match(html, /aria-label="名称"/);
  assert.match(html, /value="中文 &lt;name&gt;\.txt"/);
  assert.match(html, /aria-label="取消命名"/);
});

test("personal upload and download use the existing controls only with a current qualified local view", () => {
  const root: LocalFileRootView = { root_id: "native-volume", label: "Local", kind: "local_volume", security_generation: 1,
    availability: "available", entry_ref: folder.entry_ref, supported_actions: ["create_file", "download"] };
  const commands = (value: LocalFileRootView | null, live = true, parent = folder, entry: LocalFileEntryView | null = file) =>
    fileCommands(parent, entry, "native_owner", false, undefined, nativeFileTransferReadiness(value, live));
  assert.deepEqual(commands(root), ["upload", "download"]);
  assert.deepEqual(commands(root, true, folder, null), ["upload", "authorization"]);
  assert.deepEqual(commands(root, true, { ...folder, mutation_actions: [] }), ["download"]);
  assert.deepEqual(commands(root, true, folder, { ...file, allowed_actions: [] }), ["upload"]);
  for (const value of [null, { ...root, kind: "connected_network" as const }, { ...root, kind: "logical_drive" as const },
    { ...root, availability: "unchecked" as const }, { ...root, availability: "unavailable" as const },
    { ...root, supported_actions: [] }, { ...root, security_generation: 0 }]) {
    assert.deepEqual(commands(value), []);
  }
  assert.deepEqual(commands(root, false), []);
  // Sharing grants/remote control are independent of this native readiness.
  assert.deepEqual(fileCommands(folder, file, "remote", false, undefined, { upload: false, download: false }), ["upload", "download"]);
  const html = renderToStaticMarkup(<LocalFilesToolbar commands={commands(root)} disabled={false} onCommand={() => {}}
    onDownloadOptions={() => {}} />);
  for (const label of ["上传文件", "下载文件", "下载选项"]) assert.match(html, new RegExp(`aria-label="${label}"`));
});

test("download options preserve the primary command and make replacement an explicit dangerous local decision", () => {
  const primary = renderToStaticMarkup(<LocalFilesToolbar commands={["download"]} disabled={false} onCommand={() => {}} />);
  assert.match(primary, /aria-label="下载文件"/);
  assert.equal(primary.includes("下载选项"), false);
  const toolbar = renderToStaticMarkup(<LocalFilesToolbar commands={["download"]} disabled={false} onCommand={() => {}}
    onDownloadOptions={() => {}} />);
  assert.match(toolbar, /aria-label="下载文件"/);
  assert.match(toolbar, /aria-label="下载选项" aria-haspopup="menu"/);
  const choices: string[] = [];
  const commands = fileDownloadMenu(choice => choices.push(choice));
  const menu = renderToStaticMarkup(<ContextMenuLayer state={{ x: 8, y: 8, label: "下载来源.txt", commands }} onClose={() => {}} />);
  assert.match(menu, /下载到本机文件夹/);
  assert.match(menu, /data-tone="danger"[^>]*>下载并替换本机文件/);
  assert.equal(commands[1]?.tone, "danger");
  commands[0]!.run(); commands[1]!.run();
  assert.deepEqual(choices, ["create_new", "overwrite_existing"]);
  const model = downloadReplacementConfirmation("远端 <source>.txt", "本机 <target>.txt");
  const dialog = renderToStaticMarkup(<LocalConfirmationLayer model={model} busy={false} error={null} onCancel={() => {}} onConfirm={() => {}} />);
  assert.match(dialog, /data-risk="destructive"/);
  assert.match(dialog, /下载来源：远端 &lt;source&gt;\.txt/);
  assert.match(dialog, /本机目标：本机 &lt;target&gt;\.txt/);
  assert.match(dialog, /本机目标的现有内容将被替换/);
  assert.equal(dialog.includes("data-target-id="), false, "local confirmation is not a native authority binding");
  const noDownload = renderToStaticMarkup(<LocalFilesToolbar commands={[]} disabled={false} onCommand={() => {}} onDownloadOptions={() => {}} />);
  assert.equal(noDownload.includes("下载选项"), false);
});

test("file keyboard actions exclude text editing and modifier combinations", () => {
  assert.equal(fileListShortcut("F2", false, false), "rename");
  assert.equal(fileListShortcut("Delete", false, false), "delete");
  assert.equal(fileListShortcut("Delete", true, false), null);
  assert.equal(fileListShortcut("Delete", false, true), null);
  assert.equal(fileListShortcut("F2", true, false), null);
  assert.equal(fileListShortcut("Backspace", false, false), null);
  assert.equal(fileListShortcut("x", false, false, true), "cut");
  assert.equal(fileListShortcut("V", false, false, true), "paste");
  assert.equal(fileListShortcut("v", true, false, true), null);
  assert.equal(fileListShortcut("v", false, true, true), null);
  assert.equal(fileListShortcut("F2", false, false, true), null);
  assert.equal(fileListShortcut("Escape", false, false), "cancel_cut");
});

test("cut and paste controls require original lease readiness for owner and member; cancellation never stops effects", () => {
  for (const source of ["native_owner", "remote"] as const) {
    const moves = (ready: boolean) => fileCommands(folder, file, source, ready,
      { cut: true, paste: true, cancel: true }).filter(command =>
        command === "cut" || command === "paste" || command === "cancel_cut");
    assert.deepEqual(moves(true), ["cut", "paste", "cancel_cut"]);
    assert.deepEqual(moves(false), ["cancel_cut"]);
    assert.deepEqual(fileCommands(null, null, source, false,
      { cut: false, paste: false, cancel: true }), ["cancel_cut"]);
    assert.equal(fileCommands(folder, file, source, true,
      { cut: false, paste: false, cancel: false }).some(command =>
        command === "cut" || command === "paste" || command === "cancel_cut"), false);
  }
  const html = renderToStaticMarkup(<LocalFilesToolbar commands={["cut", "paste", "cancel_cut"]} disabled onCommand={() => {}} />);
  assert.match(html, /aria-label="剪切" disabled=""/);
  assert.match(html, /aria-label="粘贴" disabled=""/);
  assert.equal(/aria-label="取消剪切" disabled/.test(html), false);
});

test("local media candidates use real personal slots and exact browse inputs; remote and unsupported entries have no local launch", () => {
  const workspace: WorkspacePageDeclaration = { schema_version: 1, workspace_id: "personal", display_name: "个人工作区", kind: "local_personal",
    fixed_modules: [{ module_id: "system.multimedia", display_name: "多媒体", kind: "multimedia", availability: "available", service_mode: "local_only" }],
    missing_components: [], components: [] };
  const entry = { ...file, display_name: "clip.mp4" };
  const candidates = localFileMediaCandidates(entry, workspace, true);
  assert.deepEqual(candidates.map(candidate => [candidate.moduleId, candidate.kind]), [["system.multimedia", "video"]]);
  assert.deepEqual(localFileMediaCandidates({ ...entry, display_name: "sound.wav" }, workspace, true).map(candidate => candidate.kind), ["audio"]);
  for (const [selected, source, available] of [
    [folder, workspace, true], [entry, { ...workspace, kind: "server" as const }, true], [entry, workspace, false],
    [{ ...entry, allowed_actions: [] }, workspace, true], [{ ...entry, byte_length: 0 }, workspace, true],
    [{ ...entry, display_name: "unsupported.bin" }, workspace, true],
  ] satisfies ReadonlyArray<readonly [LocalFileEntryView, WorkspacePageDeclaration, boolean]>) assert.deepEqual(localFileMediaCandidates(selected, source, available), []);
  assert.deepEqual(localFileMediaCandidates(entry, { ...workspace, fixed_modules: [] }, true), []);
  const view = { view_ref: "actual-native-view", page_generation: 7 };
  const seed = localFileMediaSeed({ view, entry }, candidates[0]!);
  assert.deepEqual(seed, { view, entry_ref: entry.entry_ref, expected_revision: entry.revision, kind: "video" });
  assert.notEqual(seed.view, view);
  assert.deepEqual(Object.keys(seed).sort(), ["entry_ref", "expected_revision", "kind", "view"]);
  const html = renderToStaticMarkup(<LocalFilesToolbar commands={[]} disabled={false} onCommand={() => {}}
    onOpenFile={() => {}} openFileLabel="用多媒体打开" />);
  assert.match(html, /aria-label="用多媒体打开"/);
});

test("temporary component file inputs are actual instance keyed and stale completion cannot clear a newer input", () => {
  const first: LocalFileMediaSeed = { view: { view_ref: "native-view", page_generation: 3 }, entry_ref: "entry", expected_revision: "revision", kind: "audio" };
  const second = captureLocalFileMediaSeed({ ...first, extra_path: "not forwarded", component_id: "not forwarded" } as LocalFileMediaSeed);
  assert.deepEqual(second, first);
  assert.notEqual(second.view, first.view);
  const key = componentLocalFileInputKey("yichen.music_player", "actual-instance");
  const otherKey = componentLocalFileInputKey("yichen.music_player", "other-instance");
  const inputs = { [key]: second, [otherKey]: first };
  assert.equal(consumeComponentLocalFileInput(inputs, key, first), inputs);
  assert.deepEqual(consumeComponentLocalFileInput(inputs, key, second), { [otherKey]: first });
  assert.deepEqual(retainComponentLocalFileInputs(inputs, [{ componentId: "yichen.music_player", instanceId: "actual-instance" }]), { [key]: second });
  assert.deepEqual(retainComponentLocalFileInputs(inputs, []), {});
  assert.deepEqual(retainComponentLocalFileInputs(inputs, [{ componentId: "yichen.video_player", instanceId: "actual-instance" }]), {});
});

test("an explicitly closed framework file window mounts no display source; ordinary visibility is unchanged", () => {
  const workspace: WorkspacePageDeclaration = { schema_version: 1, workspace_id: "personal", display_name: "个人工作区",
    kind: "local_personal", fixed_modules: [], components: [], missing_components: [] };
  assert.equal(renderToStaticMarkup(<LocalFilesView workspace={workspace} personId="person" runtimeScope="scope" displayClosed />), "");
  const visible = renderToStaticMarkup(<LocalFilesView workspace={workspace} personId={null} runtimeScope="scope" displayClosed={false} />);
  assert.match(visible, /本机文件/);
  assert.match(visible, /请先完成本机身份认证/);
});

test("the compact file surface has one toolbar and bounds both list and grid markup for 20k entries", async () => {
  const root = { key: "root", selector: "root", displayName: "Disk", availability: "available" };
  let reads = 0;
  const runtime: LocalFilesBrowsePort = { source: "native_owner", open: async () => ({ view_ref: "view", page_generation: 1 }),
    close: async () => {}, replace: async view => ({ ...view, page_generation: view.page_generation + 1 }),
    roots: async () => ({ roots: [root], after: null }), enter: async () => folder,
    list: async (_view, request) => {
      reads += 1;
      const offset = request.cursor === null ? 0 : Number(request.cursor);
      const count = Math.min(request.page_size, 20_000 - offset);
      const entries = Array.from({ length: count }, (_, index) => ({ ...file, entry_ref: `display-${offset + index}`,
        display_selector: `selector-${offset + index}`, display_name: `file-${offset + index}.txt`, allowed_actions: [], mutation_actions: [] }));
      return { directory_ref: request.directory_ref, revision: "page", entries,
        next_cursor: offset + count < 20_000 ? String(offset + count) : null };
    },
    navigate: async view => ({ view: { ...view, page_generation: view.page_generation + 1 }, directory: folder }),
    parent: async view => ({ view: { ...view, page_generation: view.page_generation + 1 }, directory: folder }),
    refresh: async view => ({ view: { ...view, page_generation: view.page_generation + 1 }, directory: folder }),
  };
  const workspace: WorkspacePageDeclaration = { schema_version: 1, workspace_id: "markup-20k", display_name: "个人工作区",
    kind: "local_personal", fixed_modules: [], components: [], missing_components: [] };
  const session = new LocalFilesWindowSession(runtime, "markup-window");
  try {
    await session.start();
    await session.controller.enter(root);
    await new Promise<void>((resolve, reject) => {
      const timeout = setTimeout(() => { unsubscribe(); reject(new Error("20k browse did not settle")); }, 10_000);
      const unsubscribe = session.controller.subscribe(() => {
        if (!session.controller.snapshot().enumerating) { clearTimeout(timeout); unsubscribe(); resolve(); }
      });
    });
    const render = () => renderToStaticMarkup(<LocalFilesView workspace={workspace} personId="markup-person" runtimeScope="markup-scope" windowSession={session} />);
    const list = render();
    assert.equal(reads, Math.ceil(20_000 / 64));
    assert.equal(list.match(/role="toolbar"/g)?.length, 1);
    assert.equal(list.match(/type="checkbox"/g)?.length ?? 0, 0);
    assert.equal(list.match(/data-file-ref=/g)?.length, 64);
    assert.match(list, /aria-rowcount="20001"/);
    assert.match(list, /<header><svg\b[^>]*>.*?<\/svg><h1>本机文件<\/h1><span title="个人工作区">/);
    assert.doesNotMatch(list, /每页|加载更多|local-files__page-size/);
    assert.match(list, /data-presentation="list"/);
    assert.match(list, /aria-label="网格视图"/);
    session.controller.setPresentation("grid");
    const grid = render();
    assert.match(grid, /data-presentation="grid"/);
    assert.match(grid, /aria-label="列表视图"/);
    assert.match(grid, /aria-setsize="20000"/);
    assert.ok((grid.match(/role="listitem"/g)?.length ?? 0) <= 192);
    assert.ok((grid.match(/role="listitem"/g)?.length ?? 0) > 0);
    session.controller.setScrollTop(693_368);
    assert.match(render(), /file-19999\.txt/);
    assert.equal(reads, Math.ceil(20_000 / 64), "view changes never enumerate a new source or read file bodies");
  } finally { session.dispose(); }
});

test("denied directory rows keep their display but expose no navigation or authorization command", async () => {
  const root = { key: "root", selector: "root", displayName: "Disk", availability: "available" };
  const entries = ["Healthy", "Denied"].map(name => ({ ...folder, entry_ref: `display-${name}`,
    display_name: name, display_selector: `selector-${name}` }));
  const runtime: LocalFilesBrowsePort = { source: "native_owner", open: async () => ({ view_ref: "view", page_generation: 1 }),
    close: async () => {}, replace: async view => ({ ...view, page_generation: view.page_generation + 1 }),
    roots: async () => ({ roots: [root], after: null }), enter: async () => folder,
    list: async (_view, request) => ({ directory_ref: request.directory_ref, revision: "page", entries, next_cursor: null }),
    qualify: async (_view, selectors) => selectors.map(selector => selector === entries[1]!.display_selector
      ? { status: "denied" as const, display_selector: selector }
      : { status: "qualified" as const, observed_revision: entries[0]!.revision,
        entry: { ...entries[0]!, entry_ref: "healthy-authority" } }),
    navigate: async view => ({ view: { ...view, page_generation: view.page_generation + 1 }, directory: folder }),
    parent: async view => ({ view: { ...view, page_generation: view.page_generation + 1 }, directory: folder }),
    refresh: async view => ({ view: { ...view, page_generation: view.page_generation + 1 }, directory: folder }),
  };
  const workspace: WorkspacePageDeclaration = { schema_version: 1, workspace_id: "denied-markup", display_name: "Owned",
    kind: "local_personal", fixed_modules: [], components: [], missing_components: [] };
  const session = new LocalFilesWindowSession(runtime, "denied-markup-window");
  try {
    await session.start(); await session.controller.enter(root);
    await session.controller.qualifyVisible(entries.map(entry => entry.entry_ref));
    const render = () => renderToStaticMarkup(<LocalFilesView workspace={workspace} personId="person" runtimeScope="scope" windowSession={session} />);
    session.controller.select(entries[1]!.entry_ref);
    for (const mode of ["list", "grid"] as const) {
      session.controller.setPresentation(mode);
      const html = render();
      assert.match(html, /title="Healthy"/);
      assert.match(html, /disabled="" title="Denied"/);
      assert.doesNotMatch(html, /aria-label="文件夹授权"/);
    }
    session.controller.select(entries[0]!.entry_ref);
    assert.match(render(), /aria-label="文件夹授权"/);
  } finally { session.dispose(); }
});

test("folder context reuses the original panel but removes unrelated group and global administration", () => {
  const html = renderToStaticMarkup(<ServerAuthorizationPanel runtime={runtime} initialSnapshot={management} folderContext={target}
    directoryPicker={{ pick: async () => target }} />);
  assert.match(html, /aria-label="文件夹授权"/);
  assert.match(html, /本地卷 \/ 资料/);
  for (const label of ["新分组中文名称", "创建分组", "成员状态与设备", "既有服务器迁移", "初始化分组"]) assert.equal(html.includes(label), false, label);
  assert.match(html, /普通成员/);
  const uninitialized = renderToStaticMarkup(<ServerAuthorizationPanel runtime={runtime} initialSnapshot={{ ...management, initialized: false, active: false }}
    folderContext={target} directoryPicker={{ pick: async () => target }} />);
  assert.match(uninitialized, /共享分组尚未初始化/);
  assert.equal(uninitialized.includes("初始化分组</button>"), false);
});

test("folder rule identity comparison is exact and never fabricates effective inheritance", () => {
  assert.equal(authorizationRuleMatchesDirectory(target, target), true);
  assert.equal(authorizationRuleMatchesDirectory({ ...target, root_security_generation: 2 }, target), false);
  assert.equal(authorizationRuleMatchesDirectory({ ...target, directory_anchor: "another" }, target), false);
  assert.equal(authorizationRuleMatchesDirectory({ ...target, definition_version: 2 }, target), false);
});

test("folder writes re-prove the selected target and preserve the original entire snapshot and CAS request", async () => {
  const calls: ServerAuthorizationManagementRequest[] = [];
  let proofs = 0;
  const original: ServerAuthorizationRuntimePort = { source: "local", contextKey: "folder", manage: async request => {
    calls.push(request);
    return { kind: "receipt", receipt: { operation_id: "op", changed: true, members: [], group: null } };
  } };
  const scoped = scopedFolderAuthorizationRuntime(original, async () => { proofs++; });
  const request: ServerAuthorizationManagementRequest = { kind: "write", request: { operation_id: "op", trace_id: "trace",
    mutation: { kind: "save_template", group_id: "member", expected_revision: 7, expected_template_revision: 3,
      template: { schema_version: 1, grants: [{ permission_id: "component:notes:use", definition_version: 1, security_epoch: 1 }],
        file_rules: [{ rule_id: "unrelated", root_id: target.root_id, root_security_generation: 1, definition_version: 1,
          directory_anchor: "another", include_descendants: true, allow: ["list"], deny: ["delete"] }] } } } };
  await scoped.manage(request);
  assert.equal(proofs, 1);
  assert.equal(calls[0], request);
  const denied = scopedFolderAuthorizationRuntime(original, async () => { throw new Error("local_files.stale_reference"); });
  await assert.rejects(denied.manage(request), /directory_target_pending/);
  assert.equal(calls.length, 1);
  for (const code of ["local_files.effect_uncertain", "local_files.worker_unavailable", "remote.request_context_changed"]) {
    const unproved = scopedFolderAuthorizationRuntime(original, async () => { throw new Error(code); });
    await assert.rejects(unproved.manage(request), cause => {
      assert.equal(authorizationFailure(cause), "unavailable");
      return cause instanceof Error && cause.message === "local_files.directory_target_pending";
    });
  }
  assert.equal(calls.length, 1);
  const dispatchedUnknown = scopedFolderAuthorizationRuntime({ ...original, manage: async () => { throw new Error("remote.request_send_failed"); } }, async () => {});
  await assert.rejects(dispatchedUnknown.manage(request), /remote.request_send_failed/);
  await assert.rejects(scoped.manage({ kind: "initialize", operation_id: "new", trace_id: "trace" }), /owner_required/);
  await assert.rejects(scopedFolderAuthorizationRuntime({ ...original, source: "remote" }, async () => {}).manage({ kind: "snapshot" }), /owner_required/);
});
