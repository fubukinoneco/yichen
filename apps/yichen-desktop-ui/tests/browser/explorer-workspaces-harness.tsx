import { mockIPC } from "@tauri-apps/api/mocks";
import { createRoot } from "react-dom/client";
import "../../src/design/tokens.css";
import "../../src/styles.css";
import type {
  LocalFileEntryView, LocalFileRootView, LocalFileViewLease, ResourceManagerLogicFolder,
  ResourceManagerLogicLoadResult, ResourceManagerLogicPackageSummary, ServerFileAction, WorkspacePageDeclaration,
} from "../../../../.tmp/yichen-contracts/index.js";
import { ResourceLogicManagerPage } from "../../src/components/resources/resource-logic-tree.js";
import "../../src/components/resources/resource-manager-view.css";
import { LocalFilesView } from "../../src/modules/local-files/local-files-view.js";
import { LocalFilesWindowSessions } from "../../src/modules/local-files/local-files-window-sessions.js";
import { scopedLocalFilesCutReference } from "../../src/modules/local-files/local-files-cut-reference.js";
import { createNativeLocalFilesRuntime } from "../../src/platform/local-files-runtime.js";
import type { ResourceManagerRuntimePort } from "../../src/platform/resource-manager-runtime.js";

// Only these explicitly synthetic ports supply data. Production views, browse
// validation, selection, dialogs and logical-directory coordination remain real.
const trace: { operation: string; arguments: unknown }[] = [];
const record = (operation: string, arguments_: unknown) => trace.push({ operation, arguments: structuredClone(arguments_) });
const reference = (value: number) => value.toString(16).padStart(64, "0");
const revision = "a".repeat(64);
const actions: ServerFileAction[] = ["list", "read_preview", "download", "create_file", "mkdir", "delete", "move_rename"];
const entry = (id: number, name: string, directory: boolean, bytes: number | null): LocalFileEntryView => ({
  entry_ref: reference(id), display_selector: `${id.toString(16)}.${revision}`, revision,
  display_name: name, kind: directory ? "directory" : "file", byte_length: bytes,
  allowed_actions: directory ? actions : ["read_preview", "download", "modify_existing", "delete", "move_rename"],
  mutation_actions: directory ? ["create_file", "mkdir", "delete", "move_rename"] : ["modify_existing", "delete", "move_rename"],
});
const homeDirectory = entry(2, "本机资料", true, null);
const entries = [
  entry(10, "创作资料", true, null), entry(11, "归档", true, null), entry(12, "项目计划", true, null),
  entry(20, "项目说明.docx", false, 48281), entry(21, "明细表.xlsx", false, 28581), entry(22, "季度汇报.pptx", false, 5288102),
  entry(23, "封面照片.png", false, 821356), entry(24, "音乐小样.mp3", false, 3145728), entry(25, "演示录像.mp4", false, 85235612),
  entry(26, "素材备份.zip", false, 5622356), entry(27, "file2.txt", false, 128), entry(28, "file10.txt", false, 2048),
  entry(29, "无扩展名的较长文件名称用于验证窄窗单行省略", false, null),
];
let currentDirectory = homeDirectory;
let issuedGeneration = 0;
let pendingHome: Promise<void> | null = null;
let releaseHome: (() => void) | null = null;
const nextView = (): LocalFileViewLease => ({ view_ref: reference(1), page_generation: ++issuedGeneration });
const root: LocalFileRootView = { root_id: "fixture-volume", label: "本机资料", kind: "local_volume", availability: "available",
  security_generation: 1, entry_ref: null, supported_actions: actions };
const directoryLocation = () => ({ view: nextView(), directory: currentDirectory, resolved_root: { ...root, entry_ref: currentDirectory.entry_ref } });
const nativeBrowse = createNativeLocalFilesRuntime(async <T,>(command: string, arguments_: Record<string, unknown>): Promise<T> => {
  record(command, arguments_);
  let result: unknown;
  switch (command) {
    case "local_files_view_open": result = nextView(); break;
    case "local_files_view_home": {
      currentDirectory = homeDirectory; result = nextView();
      const pending = pendingHome; pendingHome = null;
      if (pending) await pending;
      break;
    }
    case "local_files_roots": result = [root]; break;
    case "local_files_enter_root": currentDirectory = homeDirectory; result = homeDirectory; break;
    case "local_files_list": {
      const request = arguments_.request as { directory_ref: string };
      result = { directory_ref: request.directory_ref, revision, entries: currentDirectory.entry_ref === homeDirectory.entry_ref ? entries : [entry(30, "子目录文稿.txt", false, 1024)], next_cursor: null,
        resolved_root: { ...root, entry_ref: request.directory_ref } };
      break;
    }
    case "local_files_qualify": {
      const request = arguments_.request as { selectors: string[] };
      result = request.selectors.map(selector => {
        const observed = [homeDirectory, ...entries, entry(30, "子目录文稿.txt", false, 1024)].find(value => value.display_selector === selector);
        if (!observed) throw new Error(`Unknown fixture selector ${selector}`);
        return { status: "qualified", observed_revision: revision, entry: observed };
      });
      break;
    }
    case "local_files_view_navigate":
      currentDirectory = entries.find(value => value.entry_ref === arguments_.directoryRef && value.kind === "directory")!;
      if (!currentDirectory) throw new Error("Unknown fixture directory");
      result = directoryLocation(); break;
    case "local_files_view_navigate_display":
      currentDirectory = entries.find(value => value.display_selector === arguments_.selector && value.kind === "directory")!;
      if (!currentDirectory) throw new Error("Unknown fixture display directory");
      result = directoryLocation(); break;
    case "local_files_view_parent": currentDirectory = homeDirectory; result = directoryLocation(); break;
    case "local_files_view_refresh": result = directoryLocation(); break;
    case "local_files_shortcuts": result = [{ shortcut_id: reference(50), display_name: "常用资料" }]; break;
    case "local_files_shortcut_open": currentDirectory = homeDirectory; result = directoryLocation(); break;
    case "local_files_view_close": case "local_files_window_close": result = undefined; break;
    default: throw new Error(`Unsupported fixture native browse call: ${command}`);
  }
  return result as T;
});
mockIPC((command, arguments_) => {
  record(command, arguments_ ?? {});
  if (command === "plugin:event|listen") return 1;
  if (command === "plugin:event|unlisten") return;
  throw new Error(`Unexpected native action in read-only UI fixture: ${command}`);
});

const folders: ResourceManagerLogicFolder[] = [
  { folder_id: 1, parent_folder_id: null, name: "创作资料" },
  { folder_id: 2, parent_folder_id: null, name: "工作文档" },
  { folder_id: 3, parent_folder_id: 1, name: "参考图片" },
];
const packages: ResourceManagerLogicPackageSummary[] = [
  { resource_id: 41, display_name: "拍摄参考集", has_items: true, folder_id: 1 },
  { resource_id: 42, display_name: "项目说明包", has_items: true, folder_id: 1 },
  { resource_id: 43, display_name: "未分类素材", has_items: true, folder_id: null },
];
const logicPorts: Partial<ResourceManagerRuntimePort> = {
  async loadLogic(request) {
    record("logic.load", request);
    const parent = request.scope === "folder" ? request.folder_id : null;
    const current = folders.find(value => value.folder_id === parent) ?? null;
    const crumbs: ResourceManagerLogicFolder[] = [];
    for (let value = current; value; value = folders.find(folder => folder.folder_id === value!.parent_folder_id) ?? null) crumbs.unshift(value);
    const result: ResourceManagerLogicLoadResult = {
      scope: request.scope, current_folder: current, breadcrumbs: crumbs,
      folders: request.scope === "unclassified" || request.scope === "all" ? [] : folders.filter(value => value.parent_folder_id === parent).map(value => ({ ...value,
        child_folder_count: folders.filter(child => child.parent_folder_id === value.folder_id).length,
        package_count: packages.filter(item => item.folder_id === value.folder_id).length })),
      packages: request.scope === "root" ? [] : request.scope === "all" ? packages : packages.filter(value => value.folder_id === parent),
      total_package_count: packages.length, unclassified_package_count: packages.filter(value => value.folder_id === null).length,
    };
    return structuredClone(result);
  },
  async loadLogicFolderCatalog(request) { record("logic.catalog", request ?? {}); return { folders: structuredClone(folders) }; },
  async loadExternalLogic() { record("logic.external", {}); return { snapshot: { collections: [], loose_items: [] } }; },
  async loadLogicPackageTree(request) {
    record("logic.package", request);
    return { resource_id: request.resource_id, display_name: packages.find(value => value.resource_id === request.resource_id)?.display_name ?? "资源包",
      root_items: [{ entry_id: `fixture-entry-${request.resource_id}`, item_id: `fixture-item-${request.resource_id}`, display_name: "封面照片.png",
        icon: { fallback_kind: "text", has_custom_icon: true, presentation_revision: 1 } }], groups: [] };
  },
  async previewLocalItemIcon(request) {
    record("logic.preview", request);
    return { media_type: "image/png", presentation_revision: request.expected_presentation_revision,
      bytes_base64: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVQIHWP4z8DwHwAFgAI/ScLbtAAAAABJRU5ErkJggg==" };
  },
  async createLogicFolder(request) {
    record("logic.create", request);
    const created = { folder_id: 100 + folders.length, parent_folder_id: request.parent_folder_id, name: request.name };
    folders.push(created); return structuredClone(created);
  },
  async renameLogicFolder(request) {
    record("logic.rename", request);
    const folder = folders.find(value => value.folder_id === request.folder_id);
    if (!folder) throw new Error("Unknown fixture folder");
    folder.name = request.name; return structuredClone(folder);
  },
  async deleteLogicFolder(request) {
    record("logic.delete", request);
    const related = packages.filter(value => value.folder_id === request.folder_id);
    const deleted = related.length === 0 || request.confirm_non_empty;
    if (deleted) {
      related.forEach(value => { value.folder_id = null; });
      folders.splice(folders.findIndex(value => value.folder_id === request.folder_id), 1);
    }
    return { folder_id: request.folder_id, requires_confirmation: !deleted && related.length > 0, deleted,
      descendant_folder_count: 0, package_location_count: related.length };
  },
  async moveLogicPackage(request) {
    record("logic.move-package", request);
    const item = packages.find(value => value.resource_id === request.resource_id);
    if (!item) throw new Error("Unknown fixture package");
    item.folder_id = request.folder_id; return { resource_id: item.resource_id, folder_id: item.folder_id };
  },
};
const logicRuntime = new Proxy(logicPorts, { get(target, property) {
  if (property in target) return Reflect.get(target, property);
  throw new Error(`Unsupported fixture resource operation: ${String(property)}`);
} }) as ResourceManagerRuntimePort;
const cutReference = scopedLocalFilesCutReference(JSON.stringify(["native_owner", reference(99), "explorer-fixture"]));
const sessions = new LocalFilesWindowSessions(() => nativeBrowse, cutReference);
const session = sessions.session("explorer-fixture-window");
void sessions.loadShortcuts();
const workspace: WorkspacePageDeclaration = { schema_version: 1, workspace_id: "explorer-fixture", display_name: "个人工作区", kind: "local_personal",
  fixed_modules: [], components: [], missing_components: [] };
Object.assign(window, { explorerFixture: { trace, session, folders, packages,
  rootAvailability(value: LocalFileRootView["availability"]) { root.availability = value; },
  pauseNextHome() {
    if (releaseHome) throw new Error("Fixture home already paused");
    pendingHome = new Promise<void>(resolve => { releaseHome = resolve; });
  },
  releaseHome() { const release = releaseHome; releaseHome = null; release?.(); },
} });
createRoot(document.getElementById("root")!).render(new URLSearchParams(location.search).get("page") === "logic"
  ? <ResourceLogicManagerPage runtime={logicRuntime} onViewInIndex={() => { throw new Error("Index navigation is outside this fixture"); }} />
  : <LocalFilesView workspace={workspace} personId={reference(99)} runtimeScope="explorer-fixture" windowSession={session} windowSessions={sessions} />);
