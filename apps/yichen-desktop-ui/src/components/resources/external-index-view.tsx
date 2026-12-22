import {
  Bookmark,
  CheckCircle2,
  ChevronRight,
  CircleAlert,
  Clapperboard,
  ExternalLink,
  Globe2,
  Headphones,
  LayoutGrid,
  LoaderCircle,
  LogIn,
  LogOut,
  MonitorUp,
  Music,
  Music2,
  Play,
  RefreshCw,
  Search,
  Settings2,
  Trash2,
  Upload,
  X,
} from "lucide-react";
import {
  Component,
  Fragment,
  type ReactNode,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import type {
  ExternalIndexV2BrowserDetectEntry,
  ExternalIndexV2BrowserKind,
  ExternalIndexV2CatalogResult,
  ExternalIndexV2Entry,
  ExternalIndexV2ImportCandidate,
  ExternalIndexV2ModuleStatus,
} from "../../../../../.tmp/yichen-contracts/index.js";
import { runtimeErrorText } from "../../core/runtime-error-text.js";
import { effectAttributes } from "../../design/effects.js";
import { externalCoverAssetUrl } from "../../platform/external-cover-assets.js";
import { DesktopRuntimeError } from "../../platform/ipc-client.js";
import {
  type ResourceManagerRuntimePort,
  type ResourceStage3KnowledgeBatchSelection,
  resourceManagerRuntime,
} from "../../platform/resource-manager-runtime.js";
import type { ComponentCatalogOpenResult } from "../component-catalog-model.js";
import {
  ExternalResourceDetailsProvider,
  ExternalResourceViewButton,
  useExternalResourceDetails,
} from "./external-resource-details.js";
import {
  createResourceUseCoordinator,
  type ResourceUseCoordinator,
} from "./resource-use-coordinator.js";
import { useSearchExpansion } from "./search-expansion.js";
import { ResourceTable, resourceTableColumns } from "./resource-table.js";
import { useResourceTablePages, WorkListPager } from "./index-workspace/work-list-controls.js";
import "./external-index-view.css";

const NETMUSIC_MODULE_ID = "netmusic_music";
const BILIBILI_MODULE_ID = "bilibili";
const EXTERNAL_TABLE_PAGE_SIZE = 100;
const EXTERNAL_CANDIDATE_PAGE_SIZE = 50;
const EXTERNAL_IMPORT_BATCH_SIZE = 512;
const EXTERNAL_SEARCH_AUTO_EXPAND_LIMIT = 12;
const EMPTY_MODULE_STATUS: readonly ExternalIndexV2ModuleStatus[] = [];

export type ExternalComponentOpenPort = (
  componentId: string,
  instanceId?: string | null,
  createNew?: boolean,
  viewportStyleId?: string | null,
) => Promise<ComponentCatalogOpenResult>;

export type ExternalIndexTarget = Readonly<{
  moduleId: string;
  externalResourceId: number;
}>;

async function launchExternalResource(
  coordinator: ResourceUseCoordinator,
  entry: ExternalIndexV2Entry,
): Promise<"opened" | "unsupported"> {
  const result = await coordinator.use(
    {
      kind: "external",
      module_id: entry.module_id,
      module_resource_id: entry.module_resource_id,
    },
    { instancePolicy: "always_create" },
  );
  return result.status === "unsupported" ? "unsupported" : "opened";
}
const WEB_PAGE_MODULE_ID = "web_page";

const MODULE_LABELS: Record<string, string> = {
  all: "全部资源",
  [NETMUSIC_MODULE_ID]: "网络音乐",
  [BILIBILI_MODULE_ID]: "Bilibili",
  [WEB_PAGE_MODULE_ID]: "网页",
};

function moduleLabel(moduleId: string): string {
  return MODULE_LABELS[moduleId] ?? moduleId;
}

function moduleErrorText(status: ExternalIndexV2ModuleStatus): string {
  const code = status.error_code === null ? "" : `（${status.error_code}）`;
  const detail =
    status.error_message === null || status.error_message.trim() === ""
      ? ""
      : `：${status.error_message}`;
  if (status.status === "degraded") {
    return `${moduleLabel(status.module_id)}子模块已隔离损坏资源项${code}${detail}`;
  }
  if (status.status === "unknown") {
    return `未取得${moduleLabel(status.module_id)}子模块状态${code}`;
  }
  return `${moduleLabel(status.module_id)}子模块的表发生错误，请查修${code}${detail}`;
}

function moduleStatusSuffix(status: ExternalIndexV2ModuleStatus): string {
  if (status.status === "unknown") return "；已读取的资源仍可使用。";
  return status.status === "degraded"
    ? "；其他可读取的资源不受影响。"
    : "；总表暂不显示该模块的资源。修复来源后需重建总表。";
}

class ExternalModuleBoundary extends Component<
  Readonly<{ moduleId: string; children: ReactNode }>,
  Readonly<{ failed: boolean }>
> {
  state = { failed: false };

  static getDerivedStateFromError(): Readonly<{ failed: boolean }> {
    return { failed: true };
  }

  render() {
    if (!this.state.failed) return this.props.children;
    return (
      <div className="external-index__module-error" role="alert">
        <CircleAlert size={15} aria-hidden="true" />
        {moduleLabel(this.props.moduleId)}子页面加载失败，其他外部资源不受影响。
        <button
          type="button"
          onClick={() => this.setState({ failed: false })}
          {...effectAttributes("press_feedback")}
        >
          <RefreshCw size={14} aria-hidden="true" />
          重试
        </button>
      </div>
    );
  }
}

function errorText(cause: unknown, fallback: string): string {
  return runtimeErrorText(cause, fallback);
}

const REBUILD_OUTCOME_UNKNOWN = "未能确认重建结果，请核对最新模块状态，不要重复提交。";
const REBUILD_ERRORS: Readonly<Record<string, string>> = {
  "resource.external_index.rebuild_local_required": "仅可在本机个人工作区重建总表。",
  "resource.external_index.rebuild_account_changed": "未能核实当前账号和工作区，请查看最新模块状态。",
  "resource.external_index.rebuild_state_changed": "模块状态已变化，本次未重建。",
  "resource.external_index.rebuild_sources_missing": "没有找到该模块的原始记录，未重建总表。",
  "resource.external_index.rebuild_sources_invalid": "来源记录损坏、缺失关联或仍有隔离项，未重建总表。",
  "resource.external_index.rebuild_verification_failed": "重建结果与原始记录不符，本次未生效。",
  "resource.external_index.rebuild_storage_unavailable": "暂时无法读取来源或更新总表，本次未生效。",
  "resource.external_index.rebuild_commit_unknown": REBUILD_OUTCOME_UNKNOWN,
};

const EXTERNAL_LOGIN_CAUSE_CODE_LIMIT = 128;
const EXTERNAL_LOGIN_CAUSE_CODE_PATTERN = /^[a-z0-9][a-z0-9._-]*$/i;

export function externalLoginErrorText(
  cause: unknown,
  fallback: string,
): string {
  const base = errorText(cause, fallback);
  if (!(cause instanceof DesktopRuntimeError)) return base;
  const rawCauseCode = cause.safeParams?.cause_code;
  if (typeof rawCauseCode !== "string") return base;
  const causeCode = rawCauseCode.trim();
  if (
    causeCode.length === 0 ||
    causeCode.length > EXTERNAL_LOGIN_CAUSE_CODE_LIMIT ||
    !EXTERNAL_LOGIN_CAUSE_CODE_PATTERN.test(causeCode)
  ) {
    return base;
  }
  return `${fallback}（${cause.code}；原因：${causeCode}）`;
}

function isTerminalLoginPollError(cause: unknown): boolean {
  return (
    cause instanceof DesktopRuntimeError &&
    [
      "external_platform.login_session_expired",
      "external_platform.login_session_invalid",
      "external_platform.login_session_authority_lost",
      "external_platform.qq_login_status_unknown",
      "external_platform.kugou_login_status_unknown",
      "external_platform.bilibili_login_failed",
      "external_platform.bilibili_login_status_unknown",
    ].includes(cause.code)
  );
}

export function entryDisplayName(entry: ExternalIndexV2Entry): string {
  return entry.user_display_name?.trim() || entry.mechanical_name;
}

export function entryKey(entry: ExternalIndexV2Entry): string {
  return `${entry.module_id}:${entry.module_resource_id}`;
}

export function externalKnowledgeIndexMarker(
  entry: ExternalIndexV2Entry,
): "√" | "×" | "－" {
  return entry.knowledge_indexed == null ? "－" : entry.knowledge_indexed ? "√" : "×";
}

export function externalKnowledgeIndexStatus(entry: ExternalIndexV2Entry): string {
  return entry.knowledge_indexed == null ? "未核对" : entry.knowledge_indexed ? "已建立" : "未建立";
}

export function externalKnowledgeIndexSelections(
  selectedEntries: readonly ExternalIndexV2Entry[],
): readonly ResourceStage3KnowledgeBatchSelection[] {
  const selectedPackages = new Set(
    selectedEntries
      .filter((entry) => entry.role === "package")
      .map((entry) => entryKey(entry)),
  );
  const selections = new Map<
    string,
    Extract<ResourceStage3KnowledgeBatchSelection, { source_kind: "external" }>
  >();
  for (const entry of selectedEntries) {
    if (entry.role === "package" || entry.parent_module_resource_id === null) {
      selections.set(entryKey(entry), {
        source_kind: "external",
        module_id: entry.module_id,
        module_resource_id: entry.module_resource_id,
        selected_item_ids: null,
      });
      continue;
    }
    const parentKey = `${entry.module_id}:${entry.parent_module_resource_id}`;
    if (selectedPackages.has(parentKey)) continue;
    const current = selections.get(parentKey);
    selections.set(parentKey, {
      source_kind: "external",
      module_id: entry.module_id,
      module_resource_id: entry.parent_module_resource_id,
      selected_item_ids: [
        ...(current?.selected_item_ids ?? []),
        entry.module_resource_id,
      ].sort((left, right) => left - right),
    });
  }
  return [...selections.values()].sort(
    (left, right) =>
      left.module_id.localeCompare(right.module_id) ||
      left.module_resource_id - right.module_resource_id,
  );
}

export function externalNextKnowledgeSelection(
  current: ReadonlyMap<string, ExternalIndexV2Entry>,
  entry: ExternalIndexV2Entry,
  checked: boolean,
): ReadonlyMap<string, ExternalIndexV2Entry> {
  const next = new Map(current);
  const key = entryKey(entry);
  if (!checked) {
    next.delete(key);
    return next;
  }

  if (entry.parent_module_resource_id !== null) {
    next.delete(`${entry.module_id}:${entry.parent_module_resource_id}`);
  }
  if (entry.role === "package") {
    for (const [selectedKey, selectedEntry] of next) {
      if (
        selectedEntry.module_id === entry.module_id &&
        selectedEntry.parent_module_resource_id === entry.module_resource_id
      ) {
        next.delete(selectedKey);
      }
    }
  }
  next.set(key, entry);
  return next;
}

export function externalSearchAutoExpandedContainers(
  entries: readonly ExternalIndexV2Entry[],
  query: string,
  limit = EXTERNAL_SEARCH_AUTO_EXPAND_LIMIT,
): readonly ExternalIndexV2Entry[] {
  if (query.trim() === "" || limit <= 0) return [];
  return entries
    .filter(
      (entry) =>
        entry.role === "package" && entry.parent_module_resource_id === null,
    )
    .slice(0, limit);
}

const EMPTY_EXTERNAL_ITEM_SELECTION: ReadonlySet<number> = new Set();

export function externalPackageItemSelection(
  selections: ReadonlyMap<number, ReadonlySet<number>>,
  packageId: number,
): ReadonlySet<number> {
  return selections.get(packageId) ?? EMPTY_EXTERNAL_ITEM_SELECTION;
}

export function externalNextPackageItemSelection(
  selections: ReadonlyMap<number, ReadonlySet<number>>,
  packageId: number,
  itemIds: readonly number[],
  selected: boolean,
): ReadonlyMap<number, ReadonlySet<number>> {
  const nextItems = new Set(
    externalPackageItemSelection(selections, packageId),
  );
  for (const itemId of itemIds) {
    if (selected) nextItems.add(itemId);
    else nextItems.delete(itemId);
  }
  const next = new Map(selections);
  if (nextItems.size === 0) next.delete(packageId);
  else next.set(packageId, nextItems);
  return next;
}

function entryMatchesTarget(
  entry: ExternalIndexV2Entry,
  target: ExternalIndexTarget,
): boolean {
  return (
    entry.module_id === target.moduleId &&
    entry.module_resource_id === target.externalResourceId
  );
}

function fieldText(entry: ExternalIndexV2Entry, key: string): string {
  const value = entry.source_fields[key];
  if (typeof value === "string") return value;
  if (typeof value === "number") return String(value);
  return "";
}

function moduleCoverIcon(moduleId: string, size: number) {
  if (moduleId === BILIBILI_MODULE_ID) {
    return <Clapperboard size={size} aria-hidden="true" />;
  }
  if (moduleId === WEB_PAGE_MODULE_ID) {
    return <Globe2 size={size} aria-hidden="true" />;
  }
  return <Music2 size={size} aria-hidden="true" />;
}

export function ExternalEntryCover({
  entry,
  size,
  fallback,
}: Readonly<{
  entry: Pick<ExternalIndexV2Entry, "cover_ref" | "module_id">;
  size: number;
  /**
   * Callers that render an external item outside the index table can opt into
   * their own presentation fallback. The index table keeps its module icon.
   */
  fallback?: ReactNode;
}>) {
  const [failedRef, setFailedRef] = useState<string | null>(null);
  const url = externalCoverAssetUrl(entry.cover_ref);
  if (url === null || failedRef === entry.cover_ref) {
    return fallback ?? moduleCoverIcon(entry.module_id, size);
  }
  return (
    <img
      src={url}
      alt=""
      width={size}
      height={size}
      style={{ maxWidth: "100%", maxHeight: "100%", objectFit: "contain" }}
      loading="lazy"
      decoding="async"
      draggable={false}
      onError={() => setFailedRef(entry.cover_ref)}
    />
  );
}

type ExternalPageNavigation = Readonly<{
  query: string;
  cursor: number | null;
  history: readonly (number | null)[];
  sourceRevision: number;
}>;

export function useExternalEntryPage({
  runtime,
  moduleId,
  remoteProvider,
  parentModuleResourceId = null,
  initialQuery = "",
  sourceRevision = 0,
}: Readonly<{
  runtime: ResourceManagerRuntimePort;
  moduleId: string | null;
  remoteProvider: string | null;
  parentModuleResourceId?: number | null;
  initialQuery?: string;
  sourceRevision?: number;
}>) {
  const [navigation, setNavigation] = useState<ExternalPageNavigation>({
    query: initialQuery.trim(),
    cursor: null,
    history: [],
    sourceRevision,
  });
  const [entries, setEntries] = useState<readonly ExternalIndexV2Entry[]>([]);
  const [moduleStatus, setModuleStatus] = useState<
    readonly ExternalIndexV2ModuleStatus[]
  >([]);
  const [nextCursor, setNextCursor] = useState<number | null>(null);
  const [totalCount, setTotalCount] = useState<number | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [reloadRevision, setReloadRevision] = useState(0);
  const requestRevision = useRef(0);
  const details = useExternalResourceDetails();
  const [loadedKey, setLoadedKey] = useState<string | null>(null);
  const [readAtUnixMs, setReadAtUnixMs] = useState<number | null>(null);
  const [sourceUpdatedAtUnixMs, setSourceUpdatedAtUnixMs] = useState<
    number | null
  >(null);
  const sourceChanged = navigation.sourceRevision !== sourceRevision;
  const effectiveNavigation: ExternalPageNavigation = sourceChanged
    ? {
        query: navigation.query,
        cursor: null,
        history: [],
        sourceRevision,
      }
    : navigation;
  const pageKey = JSON.stringify([
    moduleId,
    remoteProvider,
    parentModuleResourceId,
    effectiveNavigation.cursor,
    effectiveNavigation.query,
    sourceRevision,
  ]);

  // biome-ignore lint/correctness/useExhaustiveDependencies: detail saves explicitly invalidate this list projection.
  useEffect(() => {
    // This revision is an explicit reload signal even though it is not part of the request payload.
    void reloadRevision;
    const requestId = requestRevision.current + 1;
    requestRevision.current = requestId;
    setLoading(true);
    setError(null);
    void runtime
      .externalV2List({
        module_id: moduleId,
        remote_provider: remoteProvider,
        parent_module_resource_id: parentModuleResourceId,
        after_module_resource_id: effectiveNavigation.cursor,
        query:
          effectiveNavigation.query === "" ? null : effectiveNavigation.query,
        include_total: effectiveNavigation.cursor === null,
        limit: EXTERNAL_TABLE_PAGE_SIZE,
      })
      .then((result) => {
        if (requestRevision.current !== requestId) return;
        setNavigation((current) =>
          current.sourceRevision === sourceRevision
            ? current
            : {
                query: current.query,
                cursor: null,
                history: [],
                sourceRevision,
              },
        );
        setEntries(result.entries);
        setLoadedKey(pageKey);
        setReadAtUnixMs(Date.now());
        if (
          moduleId === null &&
          remoteProvider === null &&
          parentModuleResourceId === null &&
          effectiveNavigation.query === "" &&
          effectiveNavigation.cursor === null
        ) {
          setSourceUpdatedAtUnixMs(result.source_updated_at_unix_ms);
        }
        if (result.module_status.length > 0) {
          setModuleStatus(result.module_status);
        }
        setNextCursor(result.next_after_module_resource_id);
        if (result.total_count !== null) setTotalCount(result.total_count);
      })
      .catch((cause: unknown) => {
        if (requestRevision.current !== requestId) return;
        setNavigation((current) =>
          current.sourceRevision === sourceRevision
            ? current
            : {
                query: current.query,
                cursor: null,
                history: [],
                sourceRevision,
              },
        );
        setEntries([]);
        setModuleStatus([]);
        setTotalCount(null);
        setNextCursor(null);
        setError(errorText(cause, "加载外部资源失败"));
        setLoadedKey(pageKey);
      })
      .finally(() => {
        if (requestRevision.current === requestId) setLoading(false);
      });
    return () => {
      requestRevision.current += 1;
    };
  }, [
    moduleId,
    effectiveNavigation.cursor,
    effectiveNavigation.query,
    parentModuleResourceId,
    reloadRevision,
    remoteProvider,
    runtime,
    sourceRevision,
    details.revision,
    pageKey,
  ]);

  const search = useCallback(
    (query: string) => {
      setNavigation({
        query: query.trim(),
        cursor: null,
        history: [],
        sourceRevision,
      });
      setReloadRevision((value) => value + 1);
    },
    [sourceRevision],
  );

  const reload = useCallback(() => {
    setReloadRevision((value) => value + 1);
  }, []);

  const nextPage = useCallback(() => {
    if (nextCursor === null) return;
    setNavigation((current) => ({
      ...(current.sourceRevision === sourceRevision
        ? current
        : effectiveNavigation),
      cursor: nextCursor,
      history: [
        ...(current.sourceRevision === sourceRevision
          ? current.history
          : effectiveNavigation.history),
        current.sourceRevision === sourceRevision
          ? current.cursor
          : effectiveNavigation.cursor,
      ],
      sourceRevision,
    }));
  }, [effectiveNavigation, nextCursor, sourceRevision]);

  const previousPage = useCallback(() => {
    setNavigation((current) => {
      const normalized =
        current.sourceRevision === sourceRevision
          ? current
          : effectiveNavigation;
      const previous = normalized.history.at(-1);
      if (previous === undefined) return normalized;
      return {
        ...normalized,
        cursor: previous,
        history: normalized.history.slice(0, -1),
      };
    });
  }, [effectiveNavigation, sourceRevision]);

  return {
    pageKey,
    entries: loadedKey !== pageKey ? [] : entries,
    readAtUnixMs,
    sourceUpdatedAtUnixMs,
    moduleStatus: sourceChanged ? EMPTY_MODULE_STATUS : moduleStatus,
    incompletePage: effectiveNavigation.history.length > 0 || nextCursor !== null ||
      moduleStatus.some((status) => status.status !== "healthy"),
    totalCount: sourceChanged ? null : totalCount,
    loading: loadedKey !== pageKey || loading,
    error,
    query: effectiveNavigation.query,
    pageNumber: effectiveNavigation.history.length + 1,
    hasPrevious: effectiveNavigation.history.length > 0,
    hasNext: !sourceChanged && nextCursor !== null,
    search,
    reload,
    nextPage,
    previousPage,
  } as const;
}

export function ExternalPageControls({
  pageNumber,
  entryCount,
  totalCount,
  hasPrevious,
  hasNext,
  loading,
  error = null,
  onPrevious,
  onNext,
}: Readonly<{
  pageNumber: number;
  entryCount: number;
  totalCount: number | null;
  hasPrevious: boolean;
  hasNext: boolean;
  loading: boolean;
  error?: string | null;
  onPrevious: () => void;
  onNext: () => void;
}>) {
  return (
    <footer className="external-page-controls">
      <span role="status">
        {loading ? "正在读取分页结果" : error !== null ? `第 ${pageNumber} 页 · 未取得结果` :
          `第 ${pageNumber} 页 · 本页 ${entryCount} 项${totalCount === null ? "" : ` · 共 ${totalCount} 项`}`}
      </span>
      <div>
        <button
          type="button"
          disabled={loading || !hasPrevious}
          onClick={onPrevious}
          {...effectAttributes("press_feedback")}
        >
          上一页
        </button>
        <button
          type="button"
          disabled={loading || !hasNext}
          onClick={onNext}
          {...effectAttributes("press_feedback")}
        >
          下一页
        </button>
      </div>
    </footer>
  );
}

function formatDuration(seconds: unknown): string {
  const total = Number(seconds);
  if (!Number.isFinite(total) || total <= 0) return "—";
  const minutes = Math.floor(total / 60);
  const rest = Math.floor(total % 60);
  return `${minutes}:${String(rest).padStart(2, "0")}`;
}

function formatByteSize(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
  if (bytes < 1024) return `${Math.floor(bytes)} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KiB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MiB`;
}

function formatPubTime(value: unknown): string {
  const ms = Number(value);
  if (!Number.isFinite(ms) || ms <= 0) return "";
  const date = new Date(ms);
  if (Number.isNaN(date.getTime())) return "";
  const month = String(date.getMonth() + 1).padStart(2, "0");
  const day = String(date.getDate()).padStart(2, "0");
  return `${date.getFullYear()}-${month}-${day}`;
}

function pipelineLabel(
  pipeline: ExternalIndexV2Entry["usage_pipeline"],
): string {
  if (pipeline === "audio") return "音乐";
  if (pipeline === "video") return "视频";
  if (pipeline === "web") return "网页";
  return "—";
}

function statusLabel(status: string): string {
  switch (status) {
    case "active":
      return "正常";
    case "private":
      return "私密";
    case "removed":
      return "已失效";
    case "auth_required":
      return "需登录";
    case "unavailable":
      return "不可用";
    default:
      return "状态未确认";
  }
}

export function sourceLabel(entry: ExternalIndexV2Entry): string {
  if (entry.module_id === NETMUSIC_MODULE_ID) {
    const channel =
      entry.remote_provider === "qq"
        ? "QQ 音乐"
        : entry.remote_provider === "kugou"
          ? "酷狗音乐"
          : entry.remote_provider === "netease"
            ? "网易云音乐"
            : entry.remote_provider?.trim() || "平台未记录";
    return `网络音乐 · ${channel}`;
  }
  if (entry.module_id === BILIBILI_MODULE_ID) return "Bilibili";
  if (entry.module_id === WEB_PAGE_MODULE_ID) return "网页";
  return entry.module_id;
}

export function externalSourceIdentity(entry: Pick<ExternalIndexV2Entry, "role" | "remote_id">) {
  const value = entry.remote_id.trim();
  if (entry.role === "package" && value.startsWith("local:")) return { kind: "local" } as const;
  return value === "" ? { kind: "missing" } as const : { kind: "source", value } as const;
}

function ExternalEntryIdentity({ entry }: Readonly<{ entry: ExternalIndexV2Entry }>) {
  const identity = externalSourceIdentity(entry);
  return (
    <span className="external-all__identity">
      {identity.kind === "source" ? <code title={identity.value}>{identity.value}</code> : (
        <span className="external-all__missing">{identity.kind === "local" ? "本地编组" : "未取得来源标识"}</span>
      )}
      <small title={entryKey(entry)}>库内 {entryKey(entry)}</small>
    </span>
  );
}

const externalIndexTime = new Intl.DateTimeFormat("zh-CN", {
  year: "numeric", month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit",
});

function ExternalEntryUpdatedAt({ timestamp }: Readonly<{ timestamp: number }>) {
  const date = new Date(timestamp);
  return timestamp > 0 && Number.isFinite(date.getTime())
    ? <time dateTime={date.toISOString()}>{externalIndexTime.format(date)}</time>
    : <span className="external-all__missing">未记录</span>;
}

function dynamicFieldLabel(key: string): string {
  switch (key) {
    case "name":
      return "名称";
    case "title":
      return "标题";
    case "artist":
      return "歌手";
    case "upper":
      return "UP 主";
    case "album":
      return "专辑";
    case "duration_seconds":
      return "时长";
    case "pub_time_unix_ms":
      return "发布时间";
    case "folder_path":
      return "收藏夹路径";
    default:
      return key;
  }
}

function dynamicFieldSummary(fields: Record<string, unknown>): string {
  const ignored = new Set([
    "cover_url",
    "cover_ref",
    "lyrics_lrc",
    "lyrics_tlrc",
    "song_id",
    "cid",
    "bvid",
  ]);
  const parts: string[] = [];
  for (const [key, value] of Object.entries(fields)) {
    if (ignored.has(key)) continue;
    if (key === "duration_seconds") {
      parts.push(`时长: ${formatDuration(value)}`);
    } else if (key === "pub_time_unix_ms") {
      const formatted = formatPubTime(value);
      if (formatted !== "") parts.push(`发布时间: ${formatted}`);
    } else if (typeof value === "string" && value.trim() !== "") {
      parts.push(
        `${dynamicFieldLabel(key)}: ${value.length > 240 ? `${value.slice(0, 240)}…` : value}`,
      );
    } else if (typeof value === "number") {
      parts.push(`${dynamicFieldLabel(key)}: ${value}`);
    }
  }
  return parts.length === 0 ? "—" : parts.join("  ");
}

function QrCanvas({
  matrix,
  scale = 6,
}: Readonly<{
  matrix: ReadonlyArray<ReadonlyArray<boolean>>;
  scale?: number;
}>) {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  useEffect(() => {
    const canvas = canvasRef.current;
    if (canvas === null || matrix.length === 0) return;
    const size = matrix.length;
    const pixel = Math.max(2, Math.floor(scale));
    canvas.width = size * pixel;
    canvas.height = size * pixel;
    const context = canvas.getContext("2d");
    if (context === null) return;
    context.fillStyle = "#ffffff";
    context.fillRect(0, 0, canvas.width, canvas.height);
    context.fillStyle = "#111318";
    for (let y = 0; y < size; y += 1) {
      const row = matrix[y];
      if (row === undefined) continue;
      for (let x = 0; x < size; x += 1) {
        if (row[x] === true) {
          context.fillRect(x * pixel, y * pixel, pixel, pixel);
        }
      }
    }
  }, [matrix, scale]);
  return (
    <canvas ref={canvasRef} className="external-qr" aria-label="登录二维码" />
  );
}

function Notice({
  error,
  notice,
}: Readonly<{ error: string | null; notice: string | null }>) {
  if (error === null && notice === null) return null;
  return (
    <div className="external-index__feedback">
      {error === null ? null : (
        <p role="alert">
          <CircleAlert size={13} aria-hidden="true" />
          {error}
        </p>
      )}
      {notice === null ? null : (
        <p role="status">
          <CheckCircle2 size={13} aria-hidden="true" />
          {notice}
        </p>
      )}
    </div>
  );
}

const RISK_DISCLAIMER =
  "风险声明：本模块通过非官方接口获取数据，仅供学习研究使用。账号凭据由系统安全存储保护，" +
  "但第三方接口本身存在失效、风控或服务变更风险；请遵守当地法律法规与平台规则，" +
  "禁止用于商业或任何非法用途。";

function confirmExplicitSourceImport(subject: string): boolean {
  return window.confirm(
    `确认${subject}？若系统内已有完全相同的原始网址，将保留资源包关系，但用本次渠道资料覆写来源层，并清空该资源的人工名称、作者、简介和评论。`,
  );
}

const CHANNEL_HELP: Record<
  string,
  { title: string; sections: readonly string[] }
> = {
  netease: {
    title: "网易云音乐使用说明",
    sections: [
      "登录：点击“扫码登录”，使用网易云音乐 App 扫码并确认；登录状态保存在本机系统凭据中。",
      "歌单引入：登录后点击“引入渠道歌单”，会读取你当前的公开/自建歌单。同一原始网址会更新渠道资料并清空人工编辑，不同网址新增；不会删除系统内已有资源。",
      "搜索引入：在输入框输入歌名搜索，勾选结果后引入为资源包。",
      "播放：双击资源包打开内置播放器，实时解析播放地址与歌词；VIP 歌曲提示“账号权限不足”。",
      "资源管理：可勾选多个资源包合并，勾选资源项拆分，删除为整包删除。",
    ],
  },
  qq: {
    title: "QQ 音乐使用说明",
    sections: [
      "登录：可选“手机 QQ 扫码”或“微信扫码”。前者只能使用手机 QQ 内置“扫一扫”；若仍跳转下载页，说明当前 QQ Web 授权在该账号或客户端不可用，请改用微信扫码。当前不支持 QQ 音乐 App 的 MQTT 扫码。",
      "歌单引入：登录后点击“引入渠道歌单”，读取当前歌单；同一原始网址更新渠道资料，不同网址新增，不会删除已有资源。",
      "搜索引入：输入歌名搜索并勾选引入。",
      "播放：双击资源包打开内置播放器；未购买/权限不足的歌曲提示“账号权限不足”。",
      "资源管理：合并、拆分、删除与网易云渠道一致。",
    ],
  },
  kugou: {
    title: "酷狗音乐使用说明",
    sections: [
      "登录：优先使用“扫码登录”；也可切换到“账号密码登录”（账号密码仅经本机通道传递，不落库）。",
      "歌单引入：登录后点击“引入渠道歌单”，读取当前歌单；同一原始网址更新渠道资料，不同网址新增，不会删除已有资源。",
      "搜索引入：输入歌名搜索并勾选引入。",
      "播放：双击资源包打开内置播放器，实时解析播放地址与歌词；VIP 歌曲提示“账号权限不足”。",
      "资源管理：合并、拆分、删除与其他音乐渠道一致。",
    ],
  },
  bilibili: {
    title: "Bilibili 使用说明",
    sections: [
      "登录：点击“扫码登录”，使用 B 站 App 扫码并确认；登录状态保存在本机系统凭据中。",
      "收藏夹引入：登录后点击“引入渠道收藏夹”，读取当前收藏夹；同一原始网址更新渠道资料，不同网址新增，不会删除已有资源。",
      "BV 引入：输入 BV 号或视频链接，获取标题/UP 主/时长/封面后引入。",
      "播放：双击视频资源包打开内置播放器（含弹幕）；权限不足提示“用户账户权限不足”，失效提示“该视频原址已失联”。",
      "资源管理：合并、拆分、删除与音乐渠道一致；视频默认为独立资源包。",
    ],
  },
};

function RiskNotice() {
  return (
    <div className="external-index__risk" role="note">
      <CircleAlert size={14} aria-hidden="true" />
      <span>{RISK_DISCLAIMER}</span>
    </div>
  );
}

function HelpDialog({
  title,
  sections,
  onClose,
}: Readonly<{
  title: string;
  sections: readonly string[];
  onClose: () => void;
}>) {
  return (
    // biome-ignore lint/a11y/noStaticElementInteractions: The backdrop dismisses the modal; the dialog itself stops backdrop dismissal.
    <div
      className="external-index__help-overlay"
      role="presentation"
      onMouseDown={(event) => {
        if (event.currentTarget === event.target) onClose();
      }}
    >
      <div
        className="external-index__help-dialog"
        role="dialog"
        aria-modal="true"
        aria-label={title}
      >
        <header>
          <h3>{title}</h3>
          <button
            type="button"
            onClick={onClose}
            aria-label="关闭"
            {...effectAttributes("press_feedback")}
          >
            ×
          </button>
        </header>
        <ol>
          {sections.map((section) => (
            <li key={section}>{section}</li>
          ))}
        </ol>
        <footer>
          <button
            type="button"
            onClick={onClose}
            {...effectAttributes("press_feedback")}
          >
            知道了
          </button>
        </footer>
      </div>
    </div>
  );
}

function LoginSection({
  runtime,
  moduleId,
  provider,
  channelName,
}: Readonly<{
  runtime: ResourceManagerRuntimePort;
  moduleId: string;
  provider: string | null;
  channelName: string;
}>) {
  const [loggedIn, setLoggedIn] = useState(false);
  const [loginStatusKnown, setLoginStatusKnown] = useState(false);
  const [accountName, setAccountName] = useState<string | null>(null);
  const [qrMatrix, setQrMatrix] = useState<
    readonly (readonly boolean[])[] | null
  >(null);
  const [qrImage, setQrImage] = useState<string | null>(null);
  const [qrImageMimeType, setQrImageMimeType] = useState("image/png");
  const [qrStatus, setQrStatus] = useState<string | null>(null);
  const [qrSessionId, setQrSessionId] = useState<string | null>(null);
  const [passwordMode, setPasswordMode] = useState(false);
  const [account, setAccount] = useState("");
  const [password, setPassword] = useState("");
  const [busy, setBusy] = useState(false);
  const [loginStartMethod, setLoginStartMethod] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const pollTimer = useRef<number | null>(null);
  const pollGeneration = useRef(0);
  const pollInFlight = useRef<number | null>(null);
  const scopeGeneration = useRef(0);
  const activeSession = useRef<{
    readonly sessionId: string;
    readonly moduleId: string;
    readonly provider: string | null;
  } | null>(null);

  const reloadStatus = useCallback(
    async (generation: number) => {
      try {
        const result = await runtime.externalV2LoginStatus({
          module_id: moduleId,
          provider,
        });
        if (scopeGeneration.current !== generation) return;
        setLoggedIn(result.logged_in);
        setLoginStatusKnown(true);
        setAccountName(result.account_name ?? null);
      } catch (cause) {
        if (scopeGeneration.current !== generation) return;
        setLoginStatusKnown(false);
        setError(errorText(cause, `读取${channelName}登录状态失败`));
      }
    },
    [channelName, moduleId, provider, runtime],
  );

  useEffect(() => {
    const generation = scopeGeneration.current + 1;
    scopeGeneration.current = generation;
    setLoggedIn(false);
    setLoginStatusKnown(false);
    setAccountName(null);
    setQrMatrix(null);
    setQrImage(null);
    setQrImageMimeType("image/png");
    setQrStatus(null);
    setQrSessionId(null);
    setPasswordMode(false);
    setAccount("");
    setPassword("");
    setBusy(false);
    setError(null);
    void reloadStatus(generation);
    return () => {
      if (pollTimer.current !== null) window.clearInterval(pollTimer.current);
      pollTimer.current = null;
      pollGeneration.current += 1;
      pollInFlight.current = null;
      scopeGeneration.current += 1;
      const session = activeSession.current;
      activeSession.current = null;
      if (session !== null) {
        void runtime
          .externalV2LoginCancel({
            module_id: session.moduleId,
            provider: session.provider,
            login_session_id: session.sessionId,
          })
          .catch(() => undefined);
      }
    };
  }, [reloadStatus, runtime]);

  async function startLogin(
    loginMethod: "qr" | "qr_qq" | "qr_wechat" | "password",
  ) {
    const usePassword = loginMethod === "password";
    const scope = scopeGeneration.current;
    const requestModuleId = moduleId;
    const requestProvider = provider;
    setBusy(true);
    setLoginStartMethod(loginMethod);
    setError(null);
    setQrStatus(null);
    try {
      const result = await runtime.externalV2LoginStart({
        module_id: requestModuleId,
        provider: requestProvider,
        login_method: loginMethod,
        account: usePassword ? account : null,
        password: usePassword ? password : null,
      });
      if (scopeGeneration.current !== scope) {
        await runtime
          .externalV2LoginCancel({
            module_id: requestModuleId,
            provider: requestProvider,
            login_session_id: result.login_session_id,
          })
          .catch(() => undefined);
        return;
      }
      activeSession.current = {
        sessionId: result.login_session_id,
        moduleId: requestModuleId,
        provider: requestProvider,
      };
      setQrMatrix(result.qr_matrix);
      setQrImage(result.qr_image_png_base64 ?? null);
      setQrImageMimeType(result.qr_image_mime_type ?? "image/png");
      setQrSessionId(result.login_session_id);
      setQrStatus(
        usePassword
          ? "登录中…"
          : loginMethod === "qr_wechat"
            ? "请用微信扫一扫扫码并确认"
            : requestProvider === "qq"
              ? "请用手机 QQ 内置“扫一扫”扫码并确认"
              : "等待扫码",
      );
      if (usePassword) {
        setPassword("");
      }
      if (pollTimer.current !== null) window.clearInterval(pollTimer.current);
      const generation = ++pollGeneration.current;
      pollInFlight.current = null;
      pollTimer.current = window.setInterval(() => {
        void pollLogin(
          result.login_session_id,
          generation,
          scope,
          requestModuleId,
          requestProvider,
        );
      }, 2000);
      if (usePassword) {
        await pollLogin(
          result.login_session_id,
          generation,
          scope,
          requestModuleId,
          requestProvider,
        );
        return;
      }
    } catch (cause) {
      if (scopeGeneration.current !== scope) return;
      setError(externalLoginErrorText(cause, `${channelName}登录启动失败`));
    } finally {
      if (scopeGeneration.current === scope) {
        setBusy(false);
        setLoginStartMethod(null);
      }
    }
  }

  async function pollLogin(
    sessionId: string,
    generation: number,
    scope: number,
    requestModuleId: string,
    requestProvider: string | null,
  ) {
    if (
      scope !== scopeGeneration.current ||
      generation !== pollGeneration.current ||
      pollInFlight.current === generation
    )
      return;
    pollInFlight.current = generation;
    try {
      const result = await runtime.externalV2LoginPoll({
        module_id: requestModuleId,
        provider: requestProvider,
        login_session_id: sessionId,
      });
      if (
        scope !== scopeGeneration.current ||
        generation !== pollGeneration.current
      )
        return;
      setError(null);
      if (result.status === "success") {
        if (pollTimer.current !== null) window.clearInterval(pollTimer.current);
        pollTimer.current = null;
        pollGeneration.current += 1;
        setQrMatrix(null);
        setQrImage(null);
        setQrImageMimeType("image/png");
        setQrSessionId(null);
        setQrStatus(null);
        activeSession.current = null;
        setAccountName(result.account_name ?? null);
        setLoggedIn(true);
        setLoginStatusKnown(true);
        setPasswordMode(false);
      } else if (result.status === "expired" || result.status === "failed") {
        if (pollTimer.current !== null) window.clearInterval(pollTimer.current);
        pollTimer.current = null;
        pollGeneration.current += 1;
        activeSession.current = null;
        setQrMatrix(null);
        setQrImage(null);
        setQrImageMimeType("image/png");
        setQrSessionId(null);
        setQrStatus(null);
        setError(result.message ?? "二维码已过期，请重新获取");
      } else {
        setQrStatus(result.message ?? "等待扫码…");
      }
    } catch (cause) {
      if (
        scope !== scopeGeneration.current ||
        generation !== pollGeneration.current
      )
        return;
      setError(externalLoginErrorText(cause, `${channelName}登录轮询失败`));
      if (isTerminalLoginPollError(cause)) {
        if (pollTimer.current !== null) window.clearInterval(pollTimer.current);
        pollTimer.current = null;
        pollGeneration.current += 1;
        activeSession.current = null;
        setQrMatrix(null);
        setQrImage(null);
        setQrImageMimeType("image/png");
        setQrSessionId(null);
        setQrStatus(null);
      } else {
        setQrStatus("轮询暂时失败，正在重试…");
      }
    } finally {
      if (pollInFlight.current === generation) pollInFlight.current = null;
    }
  }

  async function cancelLogin() {
    const session = activeSession.current;
    if (session === null || session.sessionId !== qrSessionId) return;
    const scope = scopeGeneration.current;
    if (pollTimer.current !== null) window.clearInterval(pollTimer.current);
    pollTimer.current = null;
    pollGeneration.current += 1;
    pollInFlight.current = null;
    setBusy(true);
    setError(null);
    try {
      await runtime.externalV2LoginCancel({
        module_id: session.moduleId,
        provider: session.provider,
        login_session_id: session.sessionId,
      });
      if (scopeGeneration.current !== scope) return;
      activeSession.current = null;
      setQrMatrix(null);
      setQrImage(null);
      setQrImageMimeType("image/png");
      setQrSessionId(null);
      setQrStatus(null);
    } catch (cause) {
      if (scopeGeneration.current !== scope) return;
      setQrStatus("取消失败，请重试");
      setError(errorText(cause, `${channelName}取消登录失败`));
    } finally {
      if (scopeGeneration.current === scope) setBusy(false);
    }
  }

  async function logout() {
    const scope = scopeGeneration.current;
    setBusy(true);
    setError(null);
    try {
      await runtime.externalV2LoginLogout({ module_id: moduleId, provider });
      if (scopeGeneration.current !== scope) return;
      activeSession.current = null;
      setLoggedIn(false);
      setLoginStatusKnown(true);
      setAccountName(null);
      setQrMatrix(null);
      setQrImage(null);
      setQrImageMimeType("image/png");
      setQrSessionId(null);
      setPasswordMode(false);
      setAccount("");
      setPassword("");
      if (pollTimer.current !== null) window.clearInterval(pollTimer.current);
      pollTimer.current = null;
      pollGeneration.current += 1;
      pollInFlight.current = null;
    } catch (cause) {
      if (scopeGeneration.current !== scope) return;
      setError(errorText(cause, `${channelName}退出登录失败`));
    } finally {
      if (scopeGeneration.current === scope) setBusy(false);
    }
  }

  return (
    <section
      className="external-panel__login"
      aria-label={`${channelName}登录`}
    >
      <div className="external-panel__login-info">
        <strong>{channelName}</strong>
        {!loginStatusKnown ? (
          <span>登录状态未确认</span>
        ) : loggedIn ? (
          <span className="is-online">
            <CheckCircle2 size={13} aria-hidden="true" />
            {accountName === null ? "已登录" : accountName}
          </span>
        ) : (
          <span>未登录</span>
        )}
      </div>
      {qrSessionId === null ? (
        <div className="external-panel__login-actions">
          {loggedIn ? (
            <button
              type="button"
              disabled={busy}
              onClick={() => void logout()}
              {...effectAttributes("press_feedback")}
            >
              <LogOut size={14} aria-hidden="true" />
              退出登录
            </button>
          ) : (
            <>
              {provider === "qq" ? (
                <>
                  <button
                    type="button"
                    disabled={busy}
                    onClick={() => {
                      setPasswordMode(false);
                      setPassword("");
                      void startLogin("qr_qq");
                    }}
                    {...effectAttributes("press_feedback")}
                  >
                    {loginStartMethod === "qr_qq" ? (
                      <LoaderCircle
                        className="external-index__spinner"
                        size={14}
                        aria-hidden="true"
                      />
                    ) : (
                      <LogIn size={14} aria-hidden="true" />
                    )}
                    手机 QQ 扫码
                  </button>
                  <button
                    type="button"
                    disabled={busy}
                    onClick={() => {
                      setPasswordMode(false);
                      setPassword("");
                      void startLogin("qr_wechat");
                    }}
                    {...effectAttributes("press_feedback")}
                  >
                    {loginStartMethod === "qr_wechat" ? (
                      <LoaderCircle
                        className="external-index__spinner"
                        size={14}
                        aria-hidden="true"
                      />
                    ) : (
                      <LogIn size={14} aria-hidden="true" />
                    )}
                    微信扫码
                  </button>
                </>
              ) : (
                <button
                  type="button"
                  disabled={busy}
                  onClick={() => {
                    setPasswordMode(false);
                    setPassword("");
                    void startLogin("qr");
                  }}
                  {...effectAttributes("press_feedback")}
                >
                  {loginStartMethod === "qr" ? (
                    <LoaderCircle
                      className="external-index__spinner"
                      size={14}
                      aria-hidden="true"
                    />
                  ) : (
                    <LogIn size={14} aria-hidden="true" />
                  )}
                  扫码登录
                </button>
              )}
              {provider === "kugou" ? (
                <button
                  type="button"
                  disabled={busy}
                  onClick={() => setPasswordMode(true)}
                  {...effectAttributes("press_feedback")}
                >
                  账号密码登录
                </button>
              ) : null}
            </>
          )}
          {!loggedIn && passwordMode ? (
            <div className="external-panel__password-form">
              <input
                value={account}
                onChange={(event) => setAccount(event.currentTarget.value)}
                placeholder="酷狗账号"
                autoComplete="username"
              />
              <input
                value={password}
                onChange={(event) => setPassword(event.currentTarget.value)}
                placeholder="密码"
                type="password"
                autoComplete="current-password"
              />
              <button
                type="button"
                disabled={busy || account.trim() === "" || password === ""}
                onClick={() => void startLogin("password")}
                {...effectAttributes("press_feedback")}
              >
                {busy ? (
                  <LoaderCircle
                    className="external-index__spinner"
                    size={14}
                    aria-hidden="true"
                  />
                ) : (
                  <LogIn size={14} aria-hidden="true" />
                )}
                登录
              </button>
            </div>
          ) : null}
        </div>
      ) : (
        <div className="external-panel__qr">
          {qrMatrix !== null && qrMatrix.length > 0 ? (
            <QrCanvas matrix={qrMatrix} />
          ) : qrImage !== null ? (
            <img
              className="external-qr-image"
              src={`data:${qrImageMimeType};base64,${qrImage}`}
              alt="登录二维码"
            />
          ) : null}
          <p>{qrStatus ?? "等待扫码…"}</p>
          <button
            type="button"
            disabled={busy}
            onClick={() => void cancelLogin()}
            {...effectAttributes("press_feedback")}
          >
            取消登录
          </button>
        </div>
      )}
      <Notice error={error} notice={null} />
    </section>
  );
}

function CandidateImportList({
  runtime,
  moduleId,
  candidates,
  onImported,
}: Readonly<{
  runtime: ResourceManagerRuntimePort;
  moduleId: string;
  candidates: readonly ExternalIndexV2ImportCandidate[];
  onImported: (
    created: number,
    updated: number,
    skipped: number,
    skippedReasons: readonly string[],
  ) => void;
}>) {
  const [allSelected, setAllSelected] = useState(true);
  const [selectionOverrides, setSelectionOverrides] = useState<
    ReadonlySet<number>
  >(new Set());
  const [pageIndex, setPageIndex] = useState(0);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // biome-ignore lint/correctness/useExhaustiveDependencies: A replacement result set must reset selection and pagination.
  useEffect(() => {
    setAllSelected(true);
    setSelectionOverrides(new Set());
    setPageIndex(0);
  }, [candidates]);

  const selectedCount = allSelected
    ? candidates.length - selectionOverrides.size
    : selectionOverrides.size;
  const pageStart = pageIndex * EXTERNAL_CANDIDATE_PAGE_SIZE;
  const visibleCandidates = candidates.slice(
    pageStart,
    pageStart + EXTERNAL_CANDIDATE_PAGE_SIZE,
  );
  const hasNextPage = pageStart + visibleCandidates.length < candidates.length;

  function isSelected(index: number): boolean {
    return allSelected
      ? !selectionOverrides.has(index)
      : selectionOverrides.has(index);
  }

  function setCandidateSelected(index: number, checked: boolean) {
    setSelectionOverrides((current) => {
      const next = new Set(current);
      if (checked === allSelected) next.delete(index);
      else next.add(index);
      return next;
    });
  }

  async function importSelected() {
    if (selectedCount === 0) return;
    if (!confirmExplicitSourceImport(`引入选中的 ${selectedCount} 项资源`))
      return;
    setBusy(true);
    setError(null);
    try {
      let created = 0;
      let existing = 0;
      let skipped = 0;
      const skippedReasons: string[] = [];
      let batch: ExternalIndexV2ImportCandidate[] = [];
      const flush = async () => {
        if (batch.length === 0) return;
        const result = await runtime.externalV2Import({
          module_id: moduleId,
          candidates: batch,
        });
        created += result.created.length;
        existing += result.existing.length;
        skipped += result.skipped.length;
        skippedReasons.push(...result.skipped.map((item) => item.reason));
        batch = [];
      };
      for (let index = 0; index < candidates.length; index += 1) {
        const candidate = candidates[index];
        if (candidate === undefined || !isSelected(index)) continue;
        batch.push(candidate);
        if (batch.length === EXTERNAL_IMPORT_BATCH_SIZE) await flush();
      }
      await flush();
      onImported(created, existing, skipped, skippedReasons);
      setAllSelected(false);
      setSelectionOverrides(new Set());
    } catch (cause) {
      setError(errorText(cause, "引入失败"));
    } finally {
      setBusy(false);
    }
  }

  return (
    <section className="external-panel__candidates" aria-label="候选资源">
      <header>
        <h3>搜索结果 / 候选资源</h3>
        <span>
          {candidates.length} 项 · 已选 {selectedCount}
        </span>
        <div className="external-panel__candidate-actions">
          <button
            type="button"
            onClick={() => {
              setAllSelected(true);
              setSelectionOverrides(new Set());
            }}
            {...effectAttributes("press_feedback")}
          >
            全选
          </button>
          <button
            type="button"
            disabled={busy || selectedCount === 0}
            onClick={() => void importSelected()}
            {...effectAttributes("press_feedback")}
          >
            {busy ? (
              <LoaderCircle
                className="external-index__spinner"
                size={14}
                aria-hidden="true"
              />
            ) : (
              <Upload size={14} aria-hidden="true" />
            )}
            引入选中为资源包
          </button>
        </div>
      </header>
      <Notice error={error} notice={null} />
      {candidates.length === 0 ? (
        <p className="external-panel__empty">暂无候选资源</p>
      ) : (
        <div className="external-panel__candidate-list">
          {visibleCandidates.map((candidate, visibleIndex) => {
            const index = pageStart + visibleIndex;
            return (
              <label
                key={`${candidate.remote_id}-${index}`}
                className="external-panel__candidate"
              >
                <input
                  type="checkbox"
                  checked={isSelected(index)}
                  onChange={(event) =>
                    setCandidateSelected(index, event.currentTarget.checked)
                  }
                />
                <span className="external-panel__candidate-cover">
                  {moduleCoverIcon(moduleId, 16)}
                </span>
                <span className="external-panel__candidate-main">
                  <strong>{candidate.mechanical_name}</strong>
                  <small>
                    {candidate.remote_id}
                    {candidate.remote_provider === null
                      ? ""
                      : ` · ${candidate.remote_provider}`}
                  </small>
                </span>
                <span className="external-panel__candidate-meta">
                  <span>
                    {fieldLabel(candidate.source_fields, "artist") ||
                      fieldLabel(candidate.source_fields, "upper") ||
                      "—"}
                  </span>
                  <span>
                    {fieldLabel(candidate.source_fields, "album") ||
                      formatPubTime(candidate.source_fields.pub_time_unix_ms) ||
                      "—"}
                  </span>
                  <span>
                    {formatDuration(candidate.source_fields.duration_seconds)}
                  </span>
                </span>
              </label>
            );
          })}
        </div>
      )}
      <ExternalPageControls
        pageNumber={pageIndex + 1}
        entryCount={visibleCandidates.length}
        totalCount={candidates.length}
        hasPrevious={pageIndex > 0}
        hasNext={hasNextPage}
        loading={busy}
        onPrevious={() => setPageIndex((value) => Math.max(0, value - 1))}
        onNext={() => setPageIndex((value) => value + 1)}
      />
    </section>
  );
}

function fieldLabel(fields: Record<string, unknown>, key: string): string {
  const value = fields[key];
  if (typeof value === "string" && value.trim() !== "") return value;
  return "";
}

function PackageItemsPage({
  runtime,
  moduleId,
  packageId,
  busy,
  selectedItems,
  onToggleItem,
  onTogglePage,
  onSplit,
}: Readonly<{
  runtime: ResourceManagerRuntimePort;
  moduleId: string;
  packageId: number;
  busy: boolean;
  selectedItems: ReadonlySet<number>;
  onToggleItem: (id: number) => void;
  onTogglePage: (items: readonly ExternalIndexV2Entry[]) => void;
  onSplit: () => void;
}>) {
  const page = useExternalEntryPage({
    runtime,
    moduleId,
    remoteProvider: null,
    parentModuleResourceId: packageId,
  });

  return (
    <div className="external-panel__items">
      <div className="external-panel__items-toolbar">
        <span>资源项（勾选后可拆分回独立资源包）</span>
        <button
          type="button"
          disabled={busy || page.entries.length === 0}
          onClick={() => onTogglePage(page.entries)}
          {...effectAttributes("press_feedback")}
        >
          全选本页
        </button>
        <button
          type="button"
          disabled={busy || selectedItems.size === 0}
          onClick={onSplit}
          {...effectAttributes("press_feedback")}
        >
          拆分选中
        </button>
      </div>
      {page.loading ? (
        <p className="external-panel__empty">
          <LoaderCircle
            size={13}
            className="external-index__spinner"
            aria-hidden="true"
          />
          正在读取资源项
        </p>
      ) : page.error !== null ? (
        <p className="external-panel__empty" role="alert">
          {page.error}
        </p>
      ) : page.entries.length === 0 ? (
        <p className="external-panel__empty">
          {page.incompletePage ? "本页没有可显示的资源项" : "该资源包没有资源项（单条资源可直接播放）"}
        </p>
      ) : (
        page.entries.map((item) => (
          <div
            className="external-panel__package-item"
            key={`${item.module_id}:${item.module_resource_id}`}
          >
            <label>
              <input
                type="checkbox"
                checked={selectedItems.has(item.module_resource_id)}
                onChange={() => onToggleItem(item.module_resource_id)}
              />
              <span>
                {entryDisplayName(item)} · {item.module_resource_id}
              </span>
            </label>
            <ExternalResourceViewButton entry={item} />
          </div>
        ))
      )}
      <ExternalPageControls
        pageNumber={page.pageNumber}
        entryCount={page.entries.length}
        totalCount={page.totalCount}
        hasPrevious={page.hasPrevious}
        hasNext={page.hasNext}
        loading={page.loading}
        error={page.error}
        onPrevious={page.previousPage}
        onNext={page.nextPage}
      />
    </div>
  );
}

function samePackageVersion(left: ExternalIndexV2Entry | undefined, right: ExternalIndexV2Entry): boolean {
  return left !== undefined && right.role === "package" && left.module_id === right.module_id &&
    left.module_resource_id === right.module_resource_id && left.remote_id === right.remote_id &&
    left.created_at_unix_ms === right.created_at_unix_ms && left.row_revision === right.row_revision;
}

function PackageManager({
  runtime,
  moduleId,
  remoteProvider = null,
  onChanged,
  onOpenComponent,
}: Readonly<{
  runtime: ResourceManagerRuntimePort;
  moduleId: string;
  remoteProvider?: string | null;
  onChanged: () => void;
  onOpenComponent?: ExternalComponentOpenPort;
}>) {
  const [selectedPackages, setSelectedPackages] = useState<ReadonlyMap<number, ExternalIndexV2Entry>>(
    new Map(),
  );
  const [uncertainDelete, setUncertainDelete] = useState<ExternalIndexV2Entry | null>(null);
  const deleteRun = useRef<object | null>(null);
  const [selectedItemsByPackage, setSelectedItemsByPackage] = useState<
    ReadonlyMap<number, ReadonlySet<number>>
  >(new Map());
  const [query, setQuery] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const resourceUse = useMemo(
    () => createResourceUseCoordinator(onOpenComponent),
    [onOpenComponent],
  );
  const page = useExternalEntryPage({
    runtime,
    moduleId,
    remoteProvider,
  });

  const packages = useMemo(
    () =>
      page.entries.filter(
        (entry) =>
          entry.role === "package" && entry.parent_module_resource_id === null,
      ),
    [page.entries],
  );
  const filteredPackages = packages;
  const searchExpandedPackageIds = useMemo(
    () =>
      new Set(
        externalSearchAutoExpandedContainers(packages, page.query).map(
          (entry) => entry.module_resource_id,
        ),
      ),
    [packages, page.query],
  );
  const packageExpansion = useSearchExpansion<number>({ query: page.query });

  useLayoutEffect(() => {
    setSelectedPackages(new Map());
    setUncertainDelete(null);
    setBusy(false);
    return () => { deleteRun.current = null; };
  }, [runtime, moduleId, remoteProvider]);

  useEffect(() => {
    if (page.loading) return;
    setSelectedItemsByPackage(new Map());
  }, [page.loading]);

  async function mergeSelected() {
    const ids = [...selectedPackages.keys()];
    if (ids.length < 2 || uncertainDelete) return;
    const newName = window.prompt("合并后的资源包名称：", "合并资源");
    if (newName === null || newName.trim() === "") return;
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      await runtime.externalV2Merge({
        module_id: moduleId,
        package_ids: ids,
        new_name: newName.trim(),
      });
      setSelectedPackages(new Map());
      setNotice("合并成功");
      page.reload();
      onChanged();
    } catch (cause) {
      setError(errorText(cause, "合并失败"));
    } finally {
      setBusy(false);
    }
  }

  async function packageState(entry: ExternalIndexV2Entry): Promise<"present" | "missing" | "changed"> {
    try {
      const { entry: actual } = await runtime.externalV2GetDetail({
        module_id: entry.module_id, module_resource_id: entry.module_resource_id,
      });
      return samePackageVersion(entry, actual) ? "present" : "changed";
    } catch (cause) {
      if (cause instanceof DesktopRuntimeError && cause.code === "resource.external_index_not_found" &&
          cause.category === "not_found") return "missing";
      throw cause;
    }
  }

  function consumeSelection(entry: ExternalIndexV2Entry) {
    setSelectedPackages(current => {
      if (current.get(entry.module_resource_id) !== entry) return current;
      const next = new Map(current);
      next.delete(entry.module_resource_id);
      return next;
    });
  }

  async function deleteSelected() {
    if (busy || deleteRun.current !== null) return;
    const entries = [...selectedPackages.values()];
    if (!uncertainDelete && (entries.length === 0 ||
        !window.confirm(`确定删除选中的 ${entries.length} 个资源包？删除后无法恢复。`))) return;
    const run = {};
    deleteRun.current = run;
    const current = () => deleteRun.current === run;
    setBusy(true);
    setError(null);
    setNotice(null);
    let completed = 0;
    let needsRefresh = false;
    async function reconcile(entry: ExternalIndexV2Entry) {
      const state = await packageState(entry);
      if (!current()) return;
      setUncertainDelete(null);
      if (state !== "present") consumeSelection(entry);
      return state;
    }
    try {
      if (uncertainDelete) {
        needsRefresh = true;
        const state = await reconcile(uncertainDelete);
        if (current()) setNotice(state === "present" ? "已核对：原资源包仍在，可在确认后重试。" : "已核对：原资源包不再可见，未重发删除。");
        return;
      }
      let skipped = 0;
      for (const entry of entries) {
        const state = await packageState(entry);
        if (!current()) return;
        if (state !== "present") {
          consumeSelection(entry);
          needsRefresh = true;
          skipped++;
          continue;
        }
        needsRefresh = true;
        try {
          const receipt = await runtime.externalV2Delete({
            module_id: entry.module_id,
            module_resource_id: entry.module_resource_id,
            expected_remote_id: entry.remote_id,
            expected_created_at_unix_ms: entry.created_at_unix_ms,
            expected_row_revision: entry.row_revision,
          });
          if (!Number.isSafeInteger(receipt?.deleted_count) || receipt.deleted_count < 1)
            throw new Error("resource.external_index_delete_receipt_invalid");
        } catch (cause) {
          if (!current()) return;
          setUncertainDelete(entry);
          const after = await reconcile(entry).catch(() => undefined);
          if (!current()) return;
          setError(after === "present" ? errorText(cause, "删除未完成，原资源包仍在。")
            : after === undefined ? "删除结果未确认。请先核对该资源包，不会自动重试。"
            : "原资源包不再可见，但未取得该次删除回执。未重发删除。");
          setNotice(`已确认删除 ${completed} 个；本次未确认删除 ${entries.length - completed} 个。`);
          return;
        }
        if (!current()) return;
        consumeSelection(entry);
        completed++;
      }
      setNotice(`已确认删除 ${completed} 个。${skipped ? `另有 ${skipped} 个已变化或不可见，未发删除。` : ""}`);
    } catch (cause) {
      if (current()) {
        setError(errorText(cause, "无法核对资源包，已停止。"));
        if (!uncertainDelete) setNotice(`已确认删除 ${completed} 个；本次未确认删除 ${entries.length - completed} 个。`);
      }
    } finally {
      if (current()) {
        deleteRun.current = null;
        setBusy(false);
        if (needsRefresh) {
          page.reload();
          onChanged();
        }
      }
    }
  }

  async function renamePackage(entry: ExternalIndexV2Entry) {
    const nextName = window.prompt("新的资源名称：", entryDisplayName(entry));
    if (nextName === null || nextName.trim() === "") return;
    setBusy(true);
    setError(null);
    try {
      await runtime.externalV2Update({
        module_id: moduleId,
        module_resource_id: entry.module_resource_id,
        expected_row_revision: entry.row_revision,
        user_display_name: nextName.trim(),
        user_content: null,
      });
      setNotice("名称已更新");
      page.reload();
      onChanged();
    } catch (cause) {
      setError(errorText(cause, "重命名失败"));
    } finally {
      setBusy(false);
    }
  }

  async function splitSelectedItems(packageId: number) {
    const ids = [
      ...externalPackageItemSelection(selectedItemsByPackage, packageId),
    ];
    if (ids.length === 0) return;
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      await runtime.externalV2Split({
        module_id: moduleId,
        package_module_resource_id: packageId,
        item_ids: ids,
      });
      setSelectedItemsByPackage((current) => {
        const next = new Map(current);
        next.delete(packageId);
        return next;
      });
      setNotice("拆分成功");
      page.reload();
      onChanged();
    } catch (cause) {
      setError(errorText(cause, "拆分失败"));
    } finally {
      setBusy(false);
    }
  }

  async function launch(entry: ExternalIndexV2Entry) {
    setError(null);
    setNotice(null);
    try {
      const result = await launchExternalResource(resourceUse, entry);
      setNotice(
        result === "unsupported"
          ? "当前软件不支持该资源的使用管道"
          : "已打开资源",
      );
    } catch (cause) {
      setError(
        errorText(cause, "无法打开：该资源原址可能已失联或账号权限不足"),
      );
    }
  }

  function togglePackage(entry: ExternalIndexV2Entry) {
    setSelectedPackages(current => {
      const next = new Map(current);
      const selected = next.get(entry.module_resource_id);
      if (selected && samePackageVersion(selected, entry)) next.delete(entry.module_resource_id);
      else next.set(entry.module_resource_id, entry);
      return next;
    });
  }

  function toggleItem(packageId: number, id: number) {
    setSelectedItemsByPackage((current) => {
      const selected = externalPackageItemSelection(current, packageId).has(id);
      return externalNextPackageItemSelection(
        current,
        packageId,
        [id],
        !selected,
      );
    });
  }

  function togglePackageExpanded(entry: ExternalIndexV2Entry) {
    const key = entry.module_resource_id;
    packageExpansion.toggle(key, searchExpandedPackageIds.has(key));
  }

  function toggleSelectAllPackages() {
    setSelectedPackages((current) => {
      const allSelected = filteredPackages.length > 0 && filteredPackages.every(entry => {
        const selected = current.get(entry.module_resource_id);
        return selected !== undefined && samePackageVersion(selected, entry);
      });
      const next = new Map(current);
      for (const entry of filteredPackages) {
        if (allSelected) next.delete(entry.module_resource_id);
        else next.set(entry.module_resource_id, entry);
      }
      return next;
    });
  }

  function toggleSelectAllItems(
    packageId: number,
    visibleItems: readonly ExternalIndexV2Entry[],
  ) {
    const ids = visibleItems.map((item) => item.module_resource_id);
    setSelectedItemsByPackage((current) => {
      const selectedItems = externalPackageItemSelection(current, packageId);
      const allSelected =
        ids.length > 0 && ids.every((id) => selectedItems.has(id));
      return externalNextPackageItemSelection(
        current,
        packageId,
        ids,
        !allSelected,
      );
    });
  }

  return (
    <section className="external-panel__packages" aria-label="已引入资源">
      <header>
        <h3>已引入资源包</h3>
        {page.loading || page.error !== null ? null : (
          <span>
            本页 {filteredPackages.length} 个
            {page.totalCount === null ? "" : ` / 共 ${page.totalCount} 个`}
          </span>
        )}
        <div className="external-panel__package-search">
          <input
            value={query}
            aria-label="搜索已引入资源包"
            onChange={(event) => setQuery(event.currentTarget.value)}
            placeholder="搜索名称、来源或动态字段"
            onKeyDown={(event) => {
              if (event.key === "Enter") page.search(query);
            }}
          />
          <button
            type="button"
            onClick={() => page.search(query)}
            {...effectAttributes("press_feedback")}
          >
            <Search size={14} aria-hidden="true" />
            搜索
          </button>
          <button
            type="button"
            disabled={query === "" && page.query === ""}
            onClick={() => {
              setQuery("");
              page.search("");
            }}
            {...effectAttributes("press_feedback")}
          >
            <X size={14} aria-hidden="true" />
            取消搜索
          </button>
        </div>
        <div className="external-panel__package-actions">
          <button
            type="button"
            disabled={busy || filteredPackages.length === 0}
            onClick={toggleSelectAllPackages}
            {...effectAttributes("press_feedback")}
          >
            全选本页
          </button>
          <button
            type="button"
            disabled={busy || uncertainDelete !== null || selectedPackages.size < 2}
            onClick={() => void mergeSelected()}
            {...effectAttributes("press_feedback")}
          >
            合并选中
          </button>
          <button
            type="button"
            disabled={busy || (uncertainDelete === null && selectedPackages.size === 0)}
            onClick={() => void deleteSelected()}
            {...effectAttributes("press_feedback")}
          >
            <Trash2 size={14} aria-hidden="true" />
            {uncertainDelete === null ? "删除选中" : "核对删除结果"}
          </button>
        </div>
      </header>
      <Notice error={error} notice={notice} />
      <Notice error={page.error} notice={null} />
      {page.moduleStatus
        .filter((status) => status.status !== "healthy")
        .map((status) => (
          <div
            className="external-index__module-error"
            role="alert"
            key={status.module_id}
          >
            <CircleAlert size={13} aria-hidden="true" />
            {moduleErrorText(status)}
            {moduleStatusSuffix(status)}
          </div>
        ))}
      {page.loading ? (
        <p className="external-panel__empty">
          <LoaderCircle
            size={13}
            className="external-index__spinner"
            aria-hidden="true"
          />
          正在读取资源包
        </p>
      ) : page.error !== null ? (
        <p className="external-panel__empty">未取得资源包结果</p>
      ) : filteredPackages.length === 0 ? (
        <p className="external-panel__empty">{page.incompletePage ? "本页没有可显示的资源包" :
          page.query === "" ? "尚未引入资源包" : "没有符合搜索条件的资源包"}</p>
      ) : (
        <div className="external-panel__package-list">
          {filteredPackages.map((entry) => {
            const expanded = packageExpansion.isExpanded(
              entry.module_resource_id,
              searchExpandedPackageIds.has(entry.module_resource_id),
            );
            return (
              <article
                key={`${entry.module_id}:${entry.module_resource_id}`}
                className="external-panel__package"
              >
                <div className="external-panel__package-row">
                  <input
                    type="checkbox"
                    checked={samePackageVersion(selectedPackages.get(entry.module_resource_id), entry)}
                    disabled={busy}
                    onChange={() => togglePackage(entry)}
                    aria-label={`选择 ${entryDisplayName(entry)}`}
                  />
                  <button
                    type="button"
                    className="external-panel__package-cover"
                    title="双击播放"
                    onDoubleClick={() => void launch(entry)}
                    onClick={() => togglePackageExpanded(entry)}
                    {...effectAttributes("press_feedback")}
                  >
                    <ExternalEntryCover entry={entry} size={20} />
                  </button>
                  <div className="external-panel__package-main">
                    <strong>{entryDisplayName(entry)}</strong>
                    <small>
                      {entry.module_resource_id} ·{" "}
                      {entry.remote_provider ?? entry.resource_kind}
                    </small>
                    <span className="external-panel__package-meta">
                      <span>
                        {fieldText(entry, "artist") ||
                          fieldText(entry, "upper")}
                      </span>
                      <span>{fieldText(entry, "album")}</span>
                      <span>
                        {formatDuration(entry.source_fields.duration_seconds)}
                      </span>
                    </span>
                  </div>
                  <div className="external-panel__package-tools">
                    <button
                      type="button"
                      title="播放 / 打开"
                      onClick={() => void launch(entry)}
                      {...effectAttributes("press_feedback")}
                    >
                      <Play size={14} aria-hidden="true" />
                    </button>
                    <button
                      type="button"
                      title="重命名"
                      onClick={() => void renamePackage(entry)}
                      {...effectAttributes("press_feedback")}
                    >
                      改名
                    </button>
                    {entry.canonical_url === null ? null : (
                      <a
                        href={entry.canonical_url}
                        target="_blank"
                        rel="noreferrer"
                        title="打开原链接"
                      >
                        <ExternalLink size={14} aria-hidden="true" />
                      </a>
                    )}
                    <ExternalResourceViewButton entry={entry} />
                  </div>
                </div>
                {expanded ? (
                  <PackageItemsPage
                    key={entry.module_resource_id}
                    runtime={runtime}
                    moduleId={moduleId}
                    packageId={entry.module_resource_id}
                    busy={busy}
                    selectedItems={externalPackageItemSelection(
                      selectedItemsByPackage,
                      entry.module_resource_id,
                    )}
                    onToggleItem={(id) =>
                      toggleItem(entry.module_resource_id, id)
                    }
                    onTogglePage={(items) =>
                      toggleSelectAllItems(entry.module_resource_id, items)
                    }
                    onSplit={() =>
                      void splitSelectedItems(entry.module_resource_id)
                    }
                  />
                ) : null}
              </article>
            );
          })}
        </div>
      )}
      <ExternalPageControls
        pageNumber={page.pageNumber}
        entryCount={packages.length}
        totalCount={page.totalCount}
        hasPrevious={page.hasPrevious}
        hasNext={page.hasNext}
        loading={page.loading}
        error={page.error}
        onPrevious={page.previousPage}
        onNext={page.nextPage}
      />
    </section>
  );
}

const ALL_RESOURCE_COLUMN_COUNT = 11;

function AllResourcesItemsRow({
  runtime,
  entry,
  selectedEntries,
  onToggleKnowledgeEntry,
  onLaunch,
}: Readonly<{
  runtime: ResourceManagerRuntimePort;
  entry: ExternalIndexV2Entry;
  selectedEntries: ReadonlyMap<string, ExternalIndexV2Entry>;
  onToggleKnowledgeEntry: (
    entry: ExternalIndexV2Entry,
    checked: boolean,
  ) => void;
  onLaunch: (entry: ExternalIndexV2Entry) => void;
}>) {
  const page = useExternalEntryPage({
    runtime,
    moduleId: entry.module_id,
    remoteProvider: null,
    parentModuleResourceId: entry.module_resource_id,
  });
  return (
    <tr className="external-all__items-row">
      <td colSpan={ALL_RESOURCE_COLUMN_COUNT}>
        {page.loading ? (
          <p className="external-all__empty">
            <LoaderCircle
              size={13}
              className="external-index__spinner"
              aria-hidden="true"
            />
            正在读取资源包内容
          </p>
        ) : page.error !== null ? (
          <p className="external-all__empty" role="alert">
            {page.error}
          </p>
        ) : page.entries.length === 0 ? (
          <p className="external-all__empty">{page.incompletePage ? "本页没有可显示的资源项" : "该资源包没有资源项"}</p>
        ) : (
          <ul className="external-all__item-list">
            {page.entries.map((item) => (
              <li key={`${item.module_id}:${item.module_resource_id}`}>
                <input
                  type="checkbox"
                  checked={selectedEntries.has(entryKey(item))}
                  onChange={(event) =>
                    onToggleKnowledgeEntry(item, event.currentTarget.checked)
                  }
                  aria-label={`选择 ${entryDisplayName(item)}`}
                />
                <span className="external-all__item-name">
                  {entryDisplayName(item)}
                </span>
                <span className="external-all__item-source">
                  {sourceLabel(item)}
                </span>
                <ExternalEntryIdentity entry={item} />
                <span>{pipelineLabel(item.usage_pipeline)}</span>
                <span className="external-all__knowledge-marker">
                  是否已建数据库 {externalKnowledgeIndexMarker(item)}
                </span>
                <button
                  type="button"
                  title="播放 / 打开"
                  onClick={() => onLaunch(item)}
                  {...effectAttributes("press_feedback")}
                >
                  <Play size={13} aria-hidden="true" />
                </button>
                <ExternalResourceViewButton entry={item} />
              </li>
            ))}
          </ul>
        )}
        <ExternalPageControls
          pageNumber={page.pageNumber}
          entryCount={page.entries.length}
          totalCount={page.totalCount}
          hasPrevious={page.hasPrevious}
          hasNext={page.hasNext}
          loading={page.loading}
          error={page.error}
          onPrevious={page.previousPage}
          onNext={page.nextPage}
        />
      </td>
    </tr>
  );
}

function AllResourcesPanel({
  runtime,
  revision,
  initialTarget,
  onModuleStatusChange,
  onAggregateChanged,
  onOpenComponent,
  onKnowledgeSelectionChange,
}: Readonly<{
  runtime: ResourceManagerRuntimePort;
  revision: number;
  initialTarget: ExternalIndexTarget | null;
  onModuleStatusChange?: (
    statuses: readonly ExternalIndexV2ModuleStatus[],
  ) => void;
  onAggregateChanged: () => void;
  onOpenComponent?: ExternalComponentOpenPort;
  onKnowledgeSelectionChange: (
    selections: readonly ResourceStage3KnowledgeBatchSelection[],
  ) => void;
}>) {
  const details = useExternalResourceDetails();
  useEffect(() => {
    if (initialTarget !== null)
      details.open({
        module_id: initialTarget.moduleId,
        module_resource_id: initialTarget.externalResourceId,
      });
  }, [initialTarget, details.open]);
  const [query, setQuery] = useState("");
  const [activeTarget, setActiveTarget] = useState<ExternalIndexTarget | null>(
    initialTarget,
  );
  const [selectedEntries, setSelectedEntries] = useState<
    ReadonlyMap<string, ExternalIndexV2Entry>
  >(new Map());
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [rebuildingModule, setRebuildingModule] = useState<string | null>(null);
  const rebuildInFlight = useRef(false);
  const resourceUse = useMemo(
    () => createResourceUseCoordinator(onOpenComponent),
    [onOpenComponent],
  );
  const initialTargetQuery =
    initialTarget === null
      ? ""
      : `${initialTarget.moduleId}:${initialTarget.externalResourceId}`;
  const page = useExternalEntryPage({
    runtime,
    moduleId: null,
    remoteProvider: null,
    initialQuery: initialTargetQuery,
    sourceRevision: revision,
  });
  const filtered = page.entries;
  const allPageSelected = filtered.length > 0 && filtered.every((entry) => selectedEntries.has(entryKey(entry)));
  useEffect(() => {
    onKnowledgeSelectionChange(
      externalKnowledgeIndexSelections([...selectedEntries.values()]),
    );
  }, [onKnowledgeSelectionChange, selectedEntries]);
  const searchExpandedPackageKeys = useMemo(
    () =>
      new Set(
        externalSearchAutoExpandedContainers(filtered, page.query).map(
          entryKey,
        ),
      ),
    [filtered, page.query],
  );
  const packageExpansion = useSearchExpansion<string>({ query: page.query });
  const previousTargetQuery = useRef(initialTargetQuery);

  useEffect(() => {
    onModuleStatusChange?.(page.moduleStatus);
  }, [onModuleStatusChange, page.moduleStatus]);

  useEffect(() => {
    const targetQuery =
      initialTarget === null
        ? ""
        : `${initialTarget.moduleId}:${initialTarget.externalResourceId}`;
    if (previousTargetQuery.current === targetQuery) return;
    previousTargetQuery.current = targetQuery;
    setActiveTarget(initialTarget);
    setQuery("");
    page.search(targetQuery);
  }, [initialTarget, page.search]);

  function togglePackage(entry: ExternalIndexV2Entry) {
    const key = entryKey(entry);
    packageExpansion.toggle(key, searchExpandedPackageKeys.has(key));
  }

  function toggleSelectAll() {
    setSelectedEntries((current) => {
      let next: ReadonlyMap<string, ExternalIndexV2Entry> = new Map(current);
      for (const entry of filtered) {
        next = externalNextKnowledgeSelection(next, entry, !allPageSelected);
      }
      return next;
    });
  }

  function toggleKnowledgeEntry(
    entry: ExternalIndexV2Entry,
    checked: boolean,
  ): void {
    setSelectedEntries((current) =>
      externalNextKnowledgeSelection(current, entry, checked),
    );
  }

  async function launch(entry: ExternalIndexV2Entry) {
    setError(null);
    setNotice(null);
    try {
      const result = await launchExternalResource(resourceUse, entry);
      setNotice(
        result === "unsupported"
          ? "当前软件不支持该资源的使用管道"
          : `已打开：${entryDisplayName(entry)}`,
      );
    } catch (cause) {
      setError(
        errorText(cause, "无法打开：该资源原址可能已失联或账号权限不足"),
      );
    }
  }

  async function rebuildModule(status: ExternalIndexV2ModuleStatus) {
    if (
      status.status !== "error" || page.loading || rebuildInFlight.current ||
      runtime.externalV2Rebuild === undefined
    ) return;
    rebuildInFlight.current = true;
    setRebuildingModule(status.module_id);
    setError(null);
    setNotice(null);
    try {
      const result = await runtime.externalV2Rebuild({ module_id: status.module_id });
      if (result === null) return;
      if (
        result.module_id !== status.module_id || result.status !== "healthy" ||
        !Number.isSafeInteger(result.entry_count) || result.entry_count <= 0
      ) setError(REBUILD_OUTCOME_UNKNOWN);
      else setNotice(`已从现存原始记录重建${moduleLabel(status.module_id)}总表，共 ${result.entry_count} 条记录。`);
      onAggregateChanged();
    } catch (cause) {
      setError((cause instanceof DesktopRuntimeError ? REBUILD_ERRORS[cause.code] : undefined) ?? errorText(cause, REBUILD_OUTCOME_UNKNOWN));
      onAggregateChanged();
    } finally {
      rebuildInFlight.current = false;
      setRebuildingModule(null);
    }
  }

  return (
    <div className="external-panel">
      <section className="external-all__toolbar" aria-label="全部外部资源操作">
        <form className="external-all__search" onSubmit={(event) => {
          event.preventDefault();
          setActiveTarget(null);
          page.search(query);
        }}>
          <input
            value={query}
            onChange={(event) => setQuery(event.currentTarget.value)}
            placeholder="搜索名称、来源或动态字段"
            aria-label="搜索全部外部资源"
          />
          <button
            type="submit"
            title="搜索"
            {...effectAttributes("press_feedback")}
          >
            <Search size={15} aria-hidden="true" />
          </button>
          <button
            type="button"
            title="取消搜索"
            disabled={
              query === "" && page.query === "" && activeTarget === null
            }
            onClick={() => {
              setQuery("");
              setActiveTarget(null);
              page.search("");
            }}
            {...effectAttributes("press_feedback")}
          >
            <X size={15} aria-hidden="true" />
          </button>
        </form>
        <div className="external-all__select-actions">
          <button
            type="button"
            title="手动刷新本地外部索引"
            disabled={page.loading}
            onClick={page.reload}
            {...effectAttributes("press_feedback")}
          >
            {page.loading ? (
              <LoaderCircle
                className="external-index__spinner"
                size={15}
                aria-hidden="true"
              />
            ) : (
              <RefreshCw size={15} aria-hidden="true" />
            )}
          </button>
          <button
            type="button"
            disabled={filtered.length === 0}
            onClick={toggleSelectAll}
            {...effectAttributes("press_feedback")}
          >
            {allPageSelected ? "取消全选" : "全选本页"}
          </button>
          <button
            type="button"
            disabled={selectedEntries.size === 0}
            onClick={() => setSelectedEntries(new Map())}
            {...effectAttributes("press_feedback")}
          >
            清空
          </button>
        </div>
      </section>
      <Notice error={error} notice={notice} />
      <Notice error={page.error} notice={null} />
      {page.moduleStatus
        .filter((status) => status.status !== "healthy")
        .map((status) => (
          <div
            className="external-index__module-error"
            role="alert"
            key={status.module_id}
          >
            <CircleAlert size={13} aria-hidden="true" />
            <span>{moduleErrorText(status)}{moduleStatusSuffix(status)}</span>
            {status.status === "error" && runtime.externalV2Rebuild !== undefined ? (
              <button
                className="external-index__rebuild"
                type="button"
                aria-label={`重建${moduleLabel(status.module_id)}总表`}
                disabled={page.loading || rebuildingModule !== null}
                aria-busy={rebuildingModule === status.module_id}
                onClick={() => void rebuildModule(status)}
                {...effectAttributes("press_feedback")}
              >
                {rebuildingModule === status.module_id ? (
                  <LoaderCircle className="external-index__spinner" size={14} aria-hidden="true" />
                ) : (
                  <RefreshCw size={14} aria-hidden="true" />
                )}
                重建总表
              </button>
            ) : null}
          </div>
        ))}
      <ResourceTable
        className="external-all__table"
        viewportClassName="external-all__table-wrap"
        label="全部外部资源索引表"
        loading={page.loading}
        scrollKey={page.pageKey}
        columns={[
          { id: "selection", label: "全选当前页", width: 40, min: 34, className: "external-all__selection", heading: (
            <input type="checkbox" checked={allPageSelected} onChange={toggleSelectAll} aria-label="全选当前页" />
          ) },
          { id: "name", label: "名称", width: 168, min: 108 },
          { id: "source", label: "来源", width: 90, min: 62, className: "external-all__source" },
          ...resourceTableColumns([
            ["来源标识", 106, 64], ["内部使用", 84, 58], ["状态", 75, 56],
            ["索引更新时间", 104, 75], ["简介与来源字段", 172, 90],
            ["数据库", 74, 55], ["操作", 82, 76], ["查看", 58, 51],
          ]),
        ]}
        pager={(
          <ExternalPageControls
            pageNumber={page.pageNumber}
            entryCount={filtered.length}
            totalCount={page.totalCount}
            hasPrevious={page.hasPrevious}
            hasNext={page.hasNext}
            loading={page.loading}
            error={page.error}
            onPrevious={page.previousPage}
            onNext={page.nextPage}
          />
        )}
      >
          <tbody>
            {filtered.length === 0 ? (
              <tr>
                <td className="external-all__empty" colSpan={ALL_RESOURCE_COLUMN_COUNT}>
                  {page.loading ? "正在读取外部资源" : page.error !== null ? "未取得外部资源结果" :
                    page.incompletePage ? "本页没有可显示的资源" :
                    activeTarget !== null ? `未找到目标资源 ${activeTarget.moduleId}:${activeTarget.externalResourceId}` :
                    page.query !== "" ? "没有符合搜索条件的外部资源" : "尚未引入外部资源"}
                </td>
              </tr>
            ) : (
              filtered.map((entry) => {
                const key = entryKey(entry);
                const expanded = packageExpansion.isExpanded(
                  key,
                  searchExpandedPackageKeys.has(key),
                );
                const expandable =
                  entry.role === "package" &&
                  entry.parent_module_resource_id === null;
                const sourceSummary = dynamicFieldSummary(entry.source_fields);
                return (
                  <Fragment
                    key={`${entry.module_id}:${entry.module_resource_id}`}
                  >
                    <tr
                      className={
                        activeTarget !== null &&
                        entryMatchesTarget(entry, activeTarget)
                          ? "is-targeted"
                          : undefined
                      }
                    >
                      <td className="external-all__selection">
                        <input
                          type="checkbox"
                          checked={selectedEntries.has(entryKey(entry))}
                          onChange={(event) =>
                            toggleKnowledgeEntry(
                              entry,
                              event.currentTarget.checked,
                            )
                          }
                          aria-label={`选择 ${entryDisplayName(entry)}`}
                        />
                      </td>
                      <th scope="row" className="external-all__resource-name">
                        <div className="external-all__name-cell">
                          {expandable ? (
                            <button
                              type="button"
                              className="external-all__expand"
                              aria-expanded={expanded}
                              aria-label={`${expanded ? "收起" : "展开"} ${entryDisplayName(entry)}`}
                              title={
                                expanded ? "收起资源包内容" : "查看资源包内容"
                              }
                              onClick={() => togglePackage(entry)}
                              {...effectAttributes("press_feedback")}
                            >
                              <ChevronRight
                                size={14}
                                className={expanded ? "is-expanded" : undefined}
                                aria-hidden="true"
                              />
                            </button>
                          ) : (
                            <span className="external-all__expand-placeholder" aria-hidden="true" />
                          )}
                          <span className="external-all__cover"><ExternalEntryCover entry={entry} size={24} /></span>
                          <span className="external-all__name-main">
                            <strong>{entryDisplayName(entry)}</strong>
                            <small>
                              {entry.role === "item" ? "资源项" : "资源包"}
                              {entry.resource_kind === "package" ? "" : ` · ${entry.resource_kind}`}
                              {entry.effective_content.author ? ` · ${entry.effective_content.author}` : ""}
                            </small>
                          </span>
                        </div>
                      </th>
                      <td className="external-all__source">{sourceLabel(entry)}</td>
                      <td>
                        <ExternalEntryIdentity entry={entry} />
                      </td>
                      <td>{pipelineLabel(entry.usage_pipeline)}</td>
                      <td>
                        <span
                          className={`external-all__status external-all__status--${entry.remote_status}`}
                        >
                          {statusLabel(entry.remote_status)}
                        </span>
                      </td>
                      <td className="external-all__updated"><ExternalEntryUpdatedAt timestamp={entry.updated_at_unix_ms} /></td>
                      <td className="external-all__fields">
                        {entry.effective_content.description ? (
                          <span className="external-all__excerpt" title={entry.effective_content.description}>{entry.effective_content.description}</span>
                        ) : null}
                        {sourceSummary === "—" ? null : (
                          <small className="external-all__excerpt" title={sourceSummary}>{sourceSummary}</small>
                        )}
                      </td>
                      <td className="external-all__knowledge-marker">
                        {externalKnowledgeIndexMarker(entry)}
                      </td>
                      <td>
                        <div className="external-all__actions">
                          <button
                            type="button"
                            title="播放 / 打开"
                            onClick={() => void launch(entry)}
                            {...effectAttributes("press_feedback")}
                          >
                            <Play size={14} aria-hidden="true" />
                          </button>
                          {entry.canonical_url === null ? null : (
                            <a
                              href={entry.canonical_url}
                              target="_blank"
                              rel="noreferrer"
                              title="打开原链接"
                            >
                              <ExternalLink size={14} aria-hidden="true" />
                            </a>
                          )}
                        </div>
                      </td>
                      <td>
                        <ExternalResourceViewButton entry={entry} />
                      </td>
                    </tr>
                    {expandable && expanded ? (
                      <AllResourcesItemsRow
                        runtime={runtime}
                        entry={entry}
                        selectedEntries={selectedEntries}
                        onToggleKnowledgeEntry={toggleKnowledgeEntry}
                        onLaunch={(item) => void launch(item)}
                      />
                    ) : null}
                  </Fragment>
                );
              })
            )}
          </tbody>
      </ResourceTable>
    </div>
  );
}

function NetworkMusicPanel({
  runtime,
  catalog,
  onAggregateChanged,
  onOpenComponent,
}: Readonly<{
  runtime: ResourceManagerRuntimePort;
  catalog: ExternalIndexV2CatalogResult | null;
  onAggregateChanged?: () => void;
  onOpenComponent?: ExternalComponentOpenPort;
}>) {
  const [channel, setChannel] = useState<"netease" | "qq" | "kugou">("netease");
  const [listRevision, setListRevision] = useState(0);
  const [searchQuery, setSearchQuery] = useState("");
  const [candidates, setCandidates] = useState<
    readonly ExternalIndexV2ImportCandidate[]
  >([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [helpOpen, setHelpOpen] = useState(false);
  const requestGeneration = useRef(0);
  const selectedChannel = useRef<typeof channel>(channel);

  function selectChannel(nextChannel: typeof channel) {
    if (nextChannel === selectedChannel.current) return;
    selectedChannel.current = nextChannel;
    requestGeneration.current += 1;
    setBusy(false);
    setError(null);
    setNotice(null);
    setCandidates([]);
    setChannel(nextChannel);
  }

  async function importSources() {
    if (!confirmExplicitSourceImport("引入当前渠道歌单")) return;
    const provider = selectedChannel.current;
    const generation = ++requestGeneration.current;
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      const result = await runtime.externalV2ImportSources({
        module_id: NETMUSIC_MODULE_ID,
        provider,
      });
      onAggregateChanged?.();
      if (generation !== requestGeneration.current) return;
      setNotice(
        `渠道歌单引入完成：写入 ${result.imported.length} 项，跳过 ${result.skipped.length} 项${result.skipped[0]?.reason ? `；${result.skipped[0].reason}` : ""}`,
      );
      setListRevision((value) => value + 1);
    } catch (cause) {
      if (generation !== requestGeneration.current) return;
      setError(errorText(cause, "引入渠道歌单失败"));
    } finally {
      if (generation === requestGeneration.current) setBusy(false);
    }
  }

  async function cleanCoverCache() {
    const provider = selectedChannel.current;
    const generation = ++requestGeneration.current;
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      const result = await runtime.externalV2CoverCacheClean({
        module_id: NETMUSIC_MODULE_ID,
        provider,
      });
      if (generation !== requestGeneration.current) return;
      const deleted =
        result.deleted_orphan_count +
        result.deleted_temporary_count +
        result.deleted_invalid_count;
      setNotice(
        `封面缓存清理完成：扫描 ${result.scanned_count} 项（${formatByteSize(result.scanned_bytes)}），保留 ${result.retained_referenced_count} 项，删除 ${deleted} 项并回收 ${formatByteSize(result.deleted_bytes)}${result.delete_failed_count > 0 ? `，${result.delete_failed_count} 项删除失败` : ""}`,
      );
    } catch (cause) {
      if (generation !== requestGeneration.current) return;
      setError(errorText(cause, "清理无效封面缓存失败"));
    } finally {
      if (generation === requestGeneration.current) setBusy(false);
    }
  }

  async function runSearch() {
    const query = searchQuery.trim();
    if (query === "") return;
    const provider = selectedChannel.current;
    const generation = ++requestGeneration.current;
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      const result = await runtime.externalV2Search({
        module_id: NETMUSIC_MODULE_ID,
        provider,
        query,
      });
      if (generation !== requestGeneration.current) return;
      setCandidates(result.candidates);
      setNotice(`搜索完成，找到 ${result.candidates.length} 项`);
    } catch (cause) {
      if (generation !== requestGeneration.current) return;
      setError(errorText(cause, "搜索失败"));
    } finally {
      if (generation === requestGeneration.current) setBusy(false);
    }
  }

  const channels = catalog?.modules.find(
    (module) => module.module_id === NETMUSIC_MODULE_ID,
  )?.channels;

  return (
    <div className="external-panel">
      <RiskNotice />
      <div className="external-panel__channels">
        <button
          type="button"
          disabled={
            channels !== undefined &&
            !channels.some((item) => item.channel_id === "netease")
          }
          className={channel === "netease" ? "is-active" : undefined}
          onClick={() => selectChannel("netease")}
          {...effectAttributes("press_feedback")}
        >
          <Headphones size={15} aria-hidden="true" />
          网易云音乐
        </button>
        <button
          type="button"
          disabled={
            channels !== undefined &&
            !channels.some((item) => item.channel_id === "qq")
          }
          className={channel === "qq" ? "is-active" : undefined}
          onClick={() => selectChannel("qq")}
          {...effectAttributes("press_feedback")}
        >
          <Music size={15} aria-hidden="true" />
          QQ 音乐
        </button>
        <button
          type="button"
          disabled={
            channels !== undefined &&
            !channels.some((item) => item.channel_id === "kugou")
          }
          className={channel === "kugou" ? "is-active" : undefined}
          onClick={() => selectChannel("kugou")}
          {...effectAttributes("press_feedback")}
        >
          <Music size={15} aria-hidden="true" />
          酷狗音乐
        </button>
        <button
          type="button"
          className="external-panel__help-button"
          onClick={() => setHelpOpen(true)}
          {...effectAttributes("press_feedback")}
        >
          <CircleAlert size={14} aria-hidden="true" />
          使用说明
        </button>
      </div>
      <Notice error={error} notice={notice} />
      <LoginSection
        runtime={runtime}
        moduleId={NETMUSIC_MODULE_ID}
        provider={channel}
        channelName={
          channel === "netease"
            ? "网易云音乐"
            : channel === "qq"
              ? "QQ 音乐"
              : "酷狗音乐"
        }
      />
      <section className="external-panel__tools">
        <button
          type="button"
          disabled={busy}
          onClick={() => void importSources()}
          {...effectAttributes("press_feedback")}
        >
          {busy ? (
            <LoaderCircle
              className="external-index__spinner"
              size={15}
              aria-hidden="true"
            />
          ) : (
            <Upload size={15} aria-hidden="true" />
          )}
          引入渠道歌单
        </button>
        <button
          type="button"
          disabled={busy}
          onClick={() => void cleanCoverCache()}
          {...effectAttributes("press_feedback")}
        >
          <Trash2 size={15} aria-hidden="true" />
          清理无效封面缓存
        </button>
        <div className="external-panel__search">
          <input
            value={searchQuery}
            onChange={(event) => setSearchQuery(event.currentTarget.value)}
            onKeyDown={(event) => {
              if (event.key === "Enter") void runSearch();
            }}
            placeholder="输入歌名搜索并引入"
          />
          <button
            type="button"
            disabled={busy || searchQuery.trim() === ""}
            onClick={() => void runSearch()}
            {...effectAttributes("press_feedback")}
          >
            <Search size={15} aria-hidden="true" />
            搜索
          </button>
        </div>
      </section>
      <CandidateImportList
        key={channel}
        runtime={runtime}
        moduleId={NETMUSIC_MODULE_ID}
        candidates={candidates}
        onImported={(created, updated, skipped, skippedReasons) => {
          onAggregateChanged?.();
          if (selectedChannel.current !== channel) return;
          setCandidates([]);
          setNotice(
            `引入完成：新增 ${created}，更新 ${updated}，跳过 ${skipped}${skippedReasons[0] ? `；${skippedReasons[0]}` : ""}`,
          );
          setListRevision((value) => value + 1);
        }}
      />
      <PackageManager
        key={`${channel}:${listRevision}`}
        runtime={runtime}
        moduleId={NETMUSIC_MODULE_ID}
        remoteProvider={channel}
        {...(onOpenComponent === undefined ? {} : { onOpenComponent })}
        onChanged={() => {
          onAggregateChanged?.();
        }}
      />
      {helpOpen ? (
        <HelpDialog
          title={CHANNEL_HELP[channel]?.title ?? "网络音乐使用说明"}
          sections={CHANNEL_HELP[channel]?.sections ?? []}
          onClose={() => setHelpOpen(false)}
        />
      ) : null}
    </div>
  );
}

function BilibiliPanel({
  runtime,
  onAggregateChanged,
  onOpenComponent,
}: Readonly<{
  runtime: ResourceManagerRuntimePort;
  onAggregateChanged?: () => void;
  onOpenComponent?: ExternalComponentOpenPort;
}>) {
  const [listRevision, setListRevision] = useState(0);
  const [bvInput, setBvInput] = useState("");
  const [candidates, setCandidates] = useState<
    readonly ExternalIndexV2ImportCandidate[]
  >([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [helpOpen, setHelpOpen] = useState(false);

  async function importSources() {
    if (!confirmExplicitSourceImport("引入当前渠道收藏夹")) return;
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      const result = await runtime.externalV2ImportSources({
        module_id: BILIBILI_MODULE_ID,
        provider: null,
      });
      setNotice(
        `渠道收藏夹引入完成：写入 ${result.imported.length} 项，跳过 ${result.skipped.length} 项${result.skipped[0]?.reason ? `；${result.skipped[0].reason}` : ""}`,
      );
      setListRevision((value) => value + 1);
      onAggregateChanged?.();
    } catch (cause) {
      setError(errorText(cause, "引入渠道收藏夹失败"));
    } finally {
      setBusy(false);
    }
  }

  async function cleanCoverCache() {
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      const result = await runtime.externalV2CoverCacheClean({
        module_id: BILIBILI_MODULE_ID,
        provider: "bilibili",
      });
      const deleted =
        result.deleted_orphan_count +
        result.deleted_temporary_count +
        result.deleted_invalid_count;
      setNotice(
        `封面缓存清理完成：扫描 ${result.scanned_count} 项（${formatByteSize(result.scanned_bytes)}），保留 ${result.retained_referenced_count} 项，删除 ${deleted} 项并回收 ${formatByteSize(result.deleted_bytes)}${result.delete_failed_count > 0 ? `，${result.delete_failed_count} 项删除失败` : ""}`,
      );
    } catch (cause) {
      setError(errorText(cause, "清理无效封面缓存失败"));
    } finally {
      setBusy(false);
    }
  }

  async function importBv() {
    const value = bvInput.trim();
    if (value === "") return;
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      const result = await runtime.externalV2Search({
        module_id: BILIBILI_MODULE_ID,
        provider: null,
        query: value,
      });
      setCandidates(result.candidates);
      setNotice(
        result.candidates.length > 0 ? "已获取视频信息" : "未找到该视频",
      );
    } catch (cause) {
      setError(errorText(cause, "获取视频信息失败"));
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="external-panel">
      <RiskNotice />
      <div className="external-panel__bili-toolbar">
        <strong>Bilibili</strong>
        <button
          type="button"
          className="external-panel__help-button"
          onClick={() => setHelpOpen(true)}
          {...effectAttributes("press_feedback")}
        >
          <CircleAlert size={14} aria-hidden="true" />
          使用说明
        </button>
      </div>
      <Notice error={error} notice={notice} />
      <LoginSection
        runtime={runtime}
        moduleId={BILIBILI_MODULE_ID}
        provider={null}
        channelName="Bilibili"
      />
      <section className="external-panel__tools">
        <button
          type="button"
          disabled={busy}
          onClick={() => void importSources()}
          {...effectAttributes("press_feedback")}
        >
          {busy ? (
            <LoaderCircle
              className="external-index__spinner"
              size={15}
              aria-hidden="true"
            />
          ) : (
            <Upload size={15} aria-hidden="true" />
          )}
          引入渠道收藏夹
        </button>
        <button
          type="button"
          disabled={busy}
          onClick={() => void cleanCoverCache()}
          {...effectAttributes("press_feedback")}
        >
          <Trash2 size={15} aria-hidden="true" />
          清理无效封面缓存
        </button>
        <div className="external-panel__search">
          <input
            value={bvInput}
            onChange={(event) => setBvInput(event.currentTarget.value)}
            onKeyDown={(event) => {
              if (event.key === "Enter") void importBv();
            }}
            placeholder="输入 BV 号或视频链接"
          />
          <button
            type="button"
            disabled={busy || bvInput.trim() === ""}
            onClick={() => void importBv()}
            {...effectAttributes("press_feedback")}
          >
            <Search size={15} aria-hidden="true" />
            获取
          </button>
        </div>
      </section>
      <CandidateImportList
        runtime={runtime}
        moduleId={BILIBILI_MODULE_ID}
        candidates={candidates}
        onImported={(created, updated, skipped, skippedReasons) => {
          setCandidates([]);
          setNotice(
            `引入完成：新增 ${created}，更新 ${updated}，跳过 ${skipped}${skippedReasons[0] ? `；${skippedReasons[0]}` : ""}`,
          );
          setListRevision((value) => value + 1);
          onAggregateChanged?.();
        }}
      />
      <PackageManager
        key={listRevision}
        runtime={runtime}
        moduleId={BILIBILI_MODULE_ID}
        {...(onOpenComponent === undefined ? {} : { onOpenComponent })}
        onChanged={() => {
          onAggregateChanged?.();
        }}
      />
      {helpOpen ? (
        <HelpDialog
          title={CHANNEL_HELP.bilibili?.title ?? "Bilibili 使用说明"}
          sections={CHANNEL_HELP.bilibili?.sections ?? []}
          onClose={() => setHelpOpen(false)}
        />
      ) : null}
    </div>
  );
}

function extensionInstallSteps(
  browser: ExternalIndexV2BrowserKind,
): readonly string[] {
  if (browser === "firefox") {
    return [
      "打开 about:debugging#/runtime/this-firefox",
      "点击“临时载入附加组件”，选择项目根目录 browser-extension 下的 manifest.json",
    ];
  }
  if (browser === "edge") {
    return [
      "打开 edge://extensions，开启“开发者模式”",
      "点击“加载已解压的扩展程序”，选择项目根目录下的 browser-extension 文件夹",
    ];
  }
  return [
    "打开 chrome://extensions，开启“开发者模式”",
    "点击“加载已解压的扩展程序”，选择项目根目录下的 browser-extension 文件夹",
  ];
}

function WebPagePanel({
  runtime,
  onAggregateChanged,
}: Readonly<{
  runtime: ResourceManagerRuntimePort;
  onAggregateChanged?: () => void;
}>) {
  const [browsers, setBrowsers] = useState<
    readonly ExternalIndexV2BrowserDetectEntry[]
  >([]);
  const [listRevision, setListRevision] = useState(0);
  const [url, setUrl] = useState("");
  const [name, setName] = useState("");
  const [batchText, setBatchText] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [browserBusy, setBrowserBusy] = useState<string | null>(null);
  const [browserError, setBrowserError] = useState<string | null>(null);
  const [browserNotice, setBrowserNotice] = useState<string | null>(null);
  const [pendingBookmarkBrowser, setPendingBookmarkBrowser] = useState<
    string | null
  >(null);
  const [pendingProfileId, setPendingProfileId] = useState("");
  const [batchFailures, setBatchFailures] = useState<
    readonly { url: string; reason: string }[]
  >([]);
  const [pairing, setPairing] = useState<{
    browser: ExternalIndexV2BrowserKind;
    displayName: string;
    code: string;
  } | null>(null);
  type CaptureRun = { phase: "waiting" | "submitting" };
  const captureRun = useRef<CaptureRun | null>(null);

  useLayoutEffect(() => {
    setBrowserBusy(null);
    setPairing(null);
    return () => { captureRun.current = null; };
  }, [runtime]);

  useEffect(() => {
    let cancelled = false;
    runtime
      .externalV2BrowserDetect()
      .then((result) => {
        if (!cancelled) setBrowsers(result.browsers);
      })
      .catch(() => {
        if (!cancelled) setBrowserError("浏览器检测失败");
      });
    return () => {
      cancelled = true;
    };
  }, [runtime]);

  async function addSingle() {
    const target = url.trim();
    if (target === "") return;
    if (!confirmExplicitSourceImport("添加这个网页")) return;
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      let display_name: string | null = name.trim() === "" ? null : name.trim();
      let titleWarning: string | null = null;
      if (display_name === null) {
        try {
          const probe = await runtime.externalV2ProbeWebPage({ url: target });
          display_name = probe.fallback_display_name;
          if (probe.failure !== null) {
            titleWarning = `标题获取失败：${probe.failure.message}，已以网址为标题`;
          }
        } catch {
          titleWarning = "标题探测失败，已以网址为标题";
        }
      }
      const result = await runtime.externalV2CreateWebPage({
        url: target,
        display_name,
      });
      setUrl("");
      setName("");
      setNotice(
        titleWarning === null
          ? `已添加：${result.entry.mechanical_name}`
          : `已添加：${result.entry.mechanical_name}（${titleWarning}）`,
      );
      setListRevision((value) => value + 1);
      onAggregateChanged?.();
    } catch (cause) {
      setError(errorText(cause, "添加网页失败"));
    } finally {
      setBusy(false);
    }
  }

  async function addBatch() {
    const urls = batchText
      .split(/\r?\n/)
      .map((line) => line.trim())
      .filter((line) => line !== "");
    if (urls.length === 0) return;
    if (!confirmExplicitSourceImport(`批量添加这 ${urls.length} 个网页`))
      return;
    setBusy(true);
    setError(null);
    setNotice(null);
    setBatchFailures([]);
    let created = 0;
    let failed = 0;
    let titleFallback = 0;
    const failures: { url: string; reason: string }[] = [];
    for (const target of urls) {
      try {
        let display_name: string | null = null;
        try {
          const probe = await runtime.externalV2ProbeWebPage({ url: target });
          display_name = probe.fallback_display_name;
          if (probe.failure !== null) {
            titleFallback += 1;
            failures.push({ url: target, reason: probe.failure.message });
          }
        } catch {
          failures.push({ url: target, reason: "标题探测失败" });
        }
        await runtime.externalV2CreateWebPage({ url: target, display_name });
        created += 1;
      } catch {
        failed += 1;
        const last = failures[failures.length - 1];
        if (last !== undefined && last.url === target) {
          last.reason = "添加失败";
        } else {
          failures.push({ url: target, reason: "添加失败" });
        }
      }
    }
    setBatchText("");
    setBatchFailures(failures);
    setNotice(
      `批量添加完成：成功 ${created}，失败 ${failed}；其中 ${titleFallback} 条标题获取失败，已以网址为标题`,
    );
    setListRevision((value) => value + 1);
    onAggregateChanged?.();
    setBusy(false);
  }

  async function importBookmarks(
    entry: ExternalIndexV2BrowserDetectEntry,
    profileId: string,
  ) {
    if (!confirmExplicitSourceImport(`${entry.display_name} 收藏夹引入`)) {
      return;
    }
    setBrowserBusy(entry.browser);
    setBrowserError(null);
    setBrowserNotice(null);
    setPendingBookmarkBrowser(null);
    try {
      const result = await runtime.externalV2BrowserImportBookmarks({
        browser: entry.browser,
        profile_id: profileId,
      });
      const counts = `新增 ${result.created_count}，更新 ${result.updated_count}，跳过 ${result.skipped_count}`;
      if (result.completed) {
        setBrowserNotice(`${entry.display_name} 收藏夹引入完成：${counts}`);
      } else {
        setBrowserNotice(
          `${entry.display_name} 收藏夹引入中断前已处理 ${result.read_count} 条、写入 ${result.committed_count} 条：${counts}`,
        );
        setBrowserError(
          result.failure?.message ?? `${entry.display_name} 收藏夹引入未完成`,
        );
      }
      if (result.committed_count > 0) {
        setListRevision((value) => value + 1);
        onAggregateChanged?.();
      }
    } catch (cause) {
      setBrowserError(errorText(cause, `${entry.display_name} 收藏夹引入失败`));
    } finally {
      setBrowserBusy(null);
    }
  }

  function importBrowserBookmarks(entry: ExternalIndexV2BrowserDetectEntry) {
    if (entry.profiles.length === 0) {
      setBrowserError(`${entry.display_name} 未找到本机书签数据`);
      return;
    }
    if (entry.profiles.length === 1) {
      const profileId = entry.profiles[0]?.profile_id;
      if (profileId !== undefined) {
        void importBookmarks(entry, profileId);
      }
      return;
    }
    setPendingBookmarkBrowser(entry.browser);
    setPendingProfileId(entry.profiles[0]?.profile_id ?? "");
  }

  async function captureTab(entry: ExternalIndexV2BrowserDetectEntry) {
    if (captureRun.current !== null) return;
    const run: CaptureRun = { phase: "waiting" };
    captureRun.current = run;
    const current = () => captureRun.current === run;
    const poll = () => runtime.externalV2BrowserCaptureActiveTab({ browser: entry.browser });
    async function accept(captured: { url: string; title: string | null }) {
      if (!current() || !confirmExplicitSourceImport("添加捕获到的当前页面")) return;
      if (!current()) return;
      run.phase = "submitting";
      setPairing(null);
      const result = await runtime.externalV2CreateWebPage({ url: captured.url, display_name: captured.title?.trim() || null });
      if (!current()) return;
      setBrowserNotice(`已添加当前页面：${result.entry.mechanical_name}`);
      setListRevision(value => value + 1);
      onAggregateChanged?.();
    }
    setBrowserBusy(entry.browser);
    setBrowserError(null);
    setBrowserNotice(null);
    try {
      const first = await poll();
      if (!current()) return;
      if (first.status === "captured") {
        await accept(first);
        return;
      }
      if (first.status === "bridge_unavailable") {
        setBrowserError(`${entry.display_name}：${first.message}`);
        return;
      }
      setPairing({
        browser: entry.browser,
        displayName: entry.display_name,
        code: first.pairing_code,
      });
      for (let attempt = 0; attempt < 80; attempt += 1) {
        await new Promise((resolve) => setTimeout(resolve, 1500));
        if (!current()) return;
        let next: Awaited<ReturnType<typeof poll>>;
        try {
          next = await poll();
        } catch {
          continue; // Only the read step may be retried automatically.
        }
        if (!current()) return;
        if (next.status === "captured") {
          await accept(next);
          return;
        }
        if (next.status === "bridge_unavailable") {
          setBrowserError(`${entry.display_name}：${next.message}`);
          return;
        }
      }
      setPairing(null);
      setBrowserError(
        `${entry.display_name}：等待配对超时，请重新点击“同步打开页面”`,
      );
    } catch (cause) {
      if (current()) setBrowserError(errorText(cause, run.phase === "submitting"
        ? `${entry.display_name} 网页添加结果未确认，请核对资源列表`
        : `${entry.display_name} 捕获当前页失败`));
      if (current() && run.phase === "submitting") {
        setListRevision(value => value + 1);
        onAggregateChanged?.();
      }
    } finally {
      if (current()) {
        captureRun.current = null;
        setPairing(null);
        setBrowserBusy(null);
      }
    }
  }

  function cancelPairing() {
    if (captureRun.current?.phase !== "waiting") return;
    captureRun.current = null;
    setPairing(null);
    setBrowserBusy(null);
    setBrowserNotice("已取消等待");
  }

  return (
    <div className="external-panel external-panel--web">
      <Notice error={error} notice={notice} />
      <section className="external-panel__tools">
        <div className="external-panel__web-form">
          <input
            value={url}
            onChange={(event) => setUrl(event.currentTarget.value)}
            placeholder="https://…"
          />
          <input
            value={name}
            onChange={(event) => setName(event.currentTarget.value)}
            placeholder="名称（可选，留空自动抓取标题）"
          />
          <button
            type="button"
            disabled={busy || url.trim() === ""}
            onClick={() => void addSingle()}
            {...effectAttributes("press_feedback")}
          >
            <Upload size={15} aria-hidden="true" />
            添加网页
          </button>
        </div>
        <div className="external-panel__web-batch">
          <textarea
            value={batchText}
            onChange={(event) => setBatchText(event.currentTarget.value)}
            placeholder={
              "批量添加：每行一个 URL\nhttps://a.example\nhttps://b.example"
            }
            rows={3}
          />
          <button
            type="button"
            disabled={busy || batchText.trim() === ""}
            onClick={() => void addBatch()}
            {...effectAttributes("press_feedback")}
          >
            批量添加
          </button>
        </div>
      </section>
      {batchFailures.length === 0 ? null : (
        <details className="external-panel__batch-failures">
          <summary>查看批量失败明细（{batchFailures.length}）</summary>
          <ul>
            {batchFailures.map((failure) => (
              <li key={failure.url}>
                <span className="external-panel__batch-failure-url">
                  {failure.url}
                </span>
                {failure.reason}
              </li>
            ))}
          </ul>
        </details>
      )}
      <section className="external-panel__browser-sync">
        <h3 className="external-panel__section-title">从浏览器引入</h3>
        <p className="external-panel__browser-sync-hint">
          直接读取本机浏览器已保存的数据，不需要登录；云收藏夹请先在浏览器内同步到本地。
        </p>
        <div className="external-panel__browser-list">
          {browsers.map((entry) => (
            <div className="external-panel__browser-card" key={entry.browser}>
              <div className="external-panel__browser-header">
                <Globe2 size={14} aria-hidden="true" />
                <strong>{entry.display_name}</strong>
                {browserBusy === entry.browser ? (
                  <LoaderCircle
                    size={13}
                    className="external-index__spinner"
                    aria-hidden="true"
                  />
                ) : null}
              </div>
              {!entry.available ? (
                <p className="external-panel__browser-reason">
                  {entry.reason ?? "不可用"}
                </p>
              ) : (
                <div className="external-panel__browser-actions">
                  <button
                    type="button"
                    disabled={busy || browserBusy !== null}
                    onClick={() => importBrowserBookmarks(entry)}
                    {...effectAttributes("press_feedback")}
                  >
                    <Bookmark size={14} aria-hidden="true" />
                    引入收藏夹
                  </button>
                  <button
                    type="button"
                    disabled={busy || browserBusy !== null}
                    onClick={() => void captureTab(entry)}
                    {...effectAttributes("press_feedback")}
                  >
                    <MonitorUp size={14} aria-hidden="true" />
                    同步打开页面
                  </button>
                </div>
              )}
              <p className="external-panel__browser-note">
                引入收藏夹：仅读取已同步到本机的收藏夹，云收藏夹请先在浏览器内同步到本地。
              </p>
              <p className="external-panel__browser-note">
                同步打开页面：需一次性安装配套扩展（项目根目录
                browser-extension）。
              </p>
              {pendingBookmarkBrowser === entry.browser &&
              entry.profiles.length > 1 ? (
                <div className="external-panel__browser-profile">
                  <select
                    value={pendingProfileId}
                    onChange={(event) =>
                      setPendingProfileId(event.currentTarget.value)
                    }
                    aria-label={`${entry.display_name} 配置`}
                  >
                    {entry.profiles.map((profile) => (
                      <option
                        key={profile.profile_id}
                        value={profile.profile_id}
                      >
                        {profile.profile_name}
                      </option>
                    ))}
                  </select>
                  <button
                    type="button"
                    disabled={pendingProfileId === ""}
                    onClick={() =>
                      void importBookmarks(entry, pendingProfileId)
                    }
                    {...effectAttributes("press_feedback")}
                  >
                    导入
                  </button>
                  <button
                    type="button"
                    onClick={() => setPendingBookmarkBrowser(null)}
                    {...effectAttributes("press_feedback")}
                  >
                    取消
                  </button>
                </div>
              ) : null}
            </div>
          ))}
        </div>
        {pairing === null ? null : (
          <div className="external-panel__browser-pairing" role="status">
            <p>
              <strong>{pairing.displayName} 配对</strong>
              ：请在扩展中输入配对码{" "}
              <code className="external-panel__pairing-code">
                {pairing.code}
              </code>
              ，然后点击“发送当前页”。
            </p>
            <ol>
              {extensionInstallSteps(pairing.browser).map((step) => (
                <li key={step}>{step}</li>
              ))}
            </ol>
            <button
              type="button"
              onClick={cancelPairing}
              {...effectAttributes("press_feedback")}
            >
              取消等待
            </button>
          </div>
        )}
        <Notice error={browserError} notice={browserNotice} />
      </section>
      <PackageManager
        key={listRevision}
        runtime={runtime}
        moduleId={WEB_PAGE_MODULE_ID}
        onChanged={() => {
          onAggregateChanged?.();
        }}
      />
    </div>
  );
}

function ExternalIndexSettingsDialog({
  catalog,
  loadError,
  moduleStatus,
  onClose,
}: Readonly<{
  catalog: ExternalIndexV2CatalogResult | null;
  loadError: string | null;
  moduleStatus: readonly ExternalIndexV2ModuleStatus[];
  onClose: () => void;
}>) {
  const statuses = new Map(
    moduleStatus.map((status) => [status.module_id, status] as const),
  );
  const page = useResourceTablePages(catalog?.modules ?? []);
  return (
    <div className="external-index__help-overlay" role="presentation">
      <section
        className="external-index__help-dialog external-index__settings-dialog resource-table-page"
        role="dialog"
        aria-modal="true"
        aria-labelledby="external-index-settings-title"
      >
        <header>
          <div>
            <h3 id="external-index-settings-title">外部资源索引设置</h3>
            <p>只读运行配置</p>
          </div>
          <button
            type="button"
            aria-label="关闭索引设置"
            onClick={onClose}
            {...effectAttributes("press_feedback")}
          >
            <X size={16} aria-hidden="true" />
          </button>
        </header>
        {loadError !== null ? (
          <p className="external-index__settings-empty" role="alert">{loadError}</p>
        ) : catalog === null ? (
          <p className="external-index__settings-empty">正在读取模块目录</p>
        ) : catalog.modules.length === 0 ? (
          <p className="external-index__settings-empty">未登记外部索引模块</p>
        ) : (
          <ResourceTable
            label="外部索引模块目录"
            viewportClassName="external-index__settings-table-wrap"
            className="external-index__settings-table"
            columns={resourceTableColumns([["模块目录", 142, 80], ["渠道", 170, 88], ["资源类型", 182, 88], ["保护状态", 154, 80]])}
            scrollKey={page.pageKey}
            pager={page.pager.total > page.pager.limit ? <WorkListPager {...page.pager} label="外部索引模块目录分页" /> : null}
          >
              <tbody>
                {page.rows.map((module) => {
                  const status = statuses.get(module.module_id);
                  return (
                    <tr key={module.module_id}>
                      <td>
                        <strong>{module.display_name}</strong>
                        <code>{module.module_id}</code>
                      </td>
                      <td>
                        {module.channels
                          .map(
                            (channel) =>
                              `${channel.display_name} (${channel.channel_id})`,
                          )
                          .join("、") || "无独立渠道"}
                      </td>
                      <td>
                        {module.resource_kinds
                          .map(
                            (kind) =>
                              `${kind.display_name} · ${pipelineLabel(kind.usage_pipeline)}`,
                          )
                          .join("、") || "未注册"}
                      </td>
                      <td>
                        {status === undefined || status.status === "unknown"
                          ? "未取得索引表状态"
                          : status.status === "healthy"
                            ? `正常 · ${status.entry_count} 项`
                            : status.status === "degraded"
                              ? `已隔离异常项 · ${status.entry_count} 项可用`
                              : "已隐藏错误子表"}
                      </td>
                    </tr>
                  );
                })}
              </tbody>
          </ResourceTable>
        )}
      </section>
    </div>
  );
}

function ExternalIndexContent({
  runtime = resourceManagerRuntime,
  initialTarget = null,
  onOpenComponent,
  onKnowledgeSelectionChange = ignoreKnowledgeSelection,
}: Readonly<{
  runtime?: ResourceManagerRuntimePort;
  initialTarget?: ExternalIndexTarget | null;
  onOpenComponent?: ExternalComponentOpenPort;
  onKnowledgeSelectionChange?: (
    selections: readonly ResourceStage3KnowledgeBatchSelection[],
  ) => void;
}>) {
  const [catalog, setCatalog] = useState<ExternalIndexV2CatalogResult | null>(
    null,
  );
  const [activePage, setActivePage] = useState<"index" | "modules">("index");
  const [activeModuleId, setActiveModuleId] =
    useState<string>(NETMUSIC_MODULE_ID);
  const [aggregateRevision, setAggregateRevision] = useState(0);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [moduleStatus, setModuleStatus] = useState<
    readonly ExternalIndexV2ModuleStatus[]
  >([]);
  const [settingsOpen, setSettingsOpen] = useState(false);

  useEffect(() => {
    let cancelled = false;
    runtime
      .externalV2Catalog()
      .then((result) => {
        if (!cancelled) {
          setCatalog(result);
          setLoadError(null);
        }
      })
      .catch((cause) => {
        if (!cancelled) {
          setLoadError(errorText(cause, "外部索引模块加载失败"));
        }
      });
    return () => {
      cancelled = true;
    };
  }, [runtime]);

  useEffect(() => {
    if (initialTarget === null) return;
    setActivePage("index");
  }, [initialTarget]);

  const onAggregateChanged = useCallback(() => {
    setAggregateRevision((revision) => revision + 1);
  }, []);

  return (
    <section
      className="system-surface external-index external-index--v2"
      aria-label="外部资源"
    >
      <nav className="external-index__tabs" aria-label="外部资源页面">
        <button
          type="button"
          data-external-page="index"
          className={activePage === "index" ? "is-active" : undefined}
          aria-current={activePage === "index" ? "page" : undefined}
          onClick={() => setActivePage("index")}
          {...effectAttributes("press_feedback")}
        >
          <LayoutGrid size={15} aria-hidden="true" />
          外部资源索引表
        </button>
        <button
          type="button"
          data-external-page="modules"
          className={activePage === "modules" ? "is-active" : undefined}
          aria-current={activePage === "modules" ? "page" : undefined}
          onClick={() => setActivePage("modules")}
          {...effectAttributes("press_feedback")}
        >
          <Globe2 size={15} aria-hidden="true" />
          外部资源子模块
        </button>
        {activePage === "index" ? (
          <button
            type="button"
            className="external-index__tabs-settings"
            onClick={() => setSettingsOpen(true)}
            {...effectAttributes("press_feedback")}
          >
            <Settings2 size={15} aria-hidden="true" />
            索引设置
          </button>
        ) : null}
      </nav>
      <Notice error={loadError} notice={null} />
      <div className="external-index__body external-index__body--v2 resource-table-page">
        {activePage === "index" ? (
          <ExternalModuleBoundary moduleId="all">
            <AllResourcesPanel
              runtime={runtime}
              revision={aggregateRevision}
              initialTarget={initialTarget}
              onModuleStatusChange={setModuleStatus}
              onAggregateChanged={onAggregateChanged}
              onKnowledgeSelectionChange={onKnowledgeSelectionChange}
              {...(onOpenComponent === undefined ? {} : { onOpenComponent })}
            />
          </ExternalModuleBoundary>
        ) : (
          <div className="external-index__module-page">
            <nav
              className="external-index__tabs external-index__module-tabs"
              aria-label="外部资源子模块"
            >
              <button
                type="button"
                className={
                  activeModuleId === NETMUSIC_MODULE_ID
                    ? "is-active"
                    : undefined
                }
                onClick={() => setActiveModuleId(NETMUSIC_MODULE_ID)}
                {...effectAttributes("press_feedback")}
              >
                <Headphones size={15} aria-hidden="true" />
                网络音乐
              </button>
              <button
                type="button"
                className={
                  activeModuleId === BILIBILI_MODULE_ID
                    ? "is-active"
                    : undefined
                }
                onClick={() => setActiveModuleId(BILIBILI_MODULE_ID)}
                {...effectAttributes("press_feedback")}
              >
                <Play size={15} aria-hidden="true" />
                Bilibili
              </button>
              <button
                type="button"
                className={
                  activeModuleId === WEB_PAGE_MODULE_ID
                    ? "is-active"
                    : undefined
                }
                onClick={() => setActiveModuleId(WEB_PAGE_MODULE_ID)}
                {...effectAttributes("press_feedback")}
              >
                <Globe2 size={15} aria-hidden="true" />
                网页
              </button>
            </nav>
            <div className="external-index__module-body">
              <ExternalModuleBoundary
                key={activeModuleId}
                moduleId={activeModuleId}
              >
                {activeModuleId === NETMUSIC_MODULE_ID ? (
                  <NetworkMusicPanel
                    runtime={runtime}
                    catalog={catalog}
                    onAggregateChanged={onAggregateChanged}
                    {...(onOpenComponent === undefined
                      ? {}
                      : { onOpenComponent })}
                  />
                ) : activeModuleId === BILIBILI_MODULE_ID ? (
                  <BilibiliPanel
                    runtime={runtime}
                    onAggregateChanged={onAggregateChanged}
                    {...(onOpenComponent === undefined
                      ? {}
                      : { onOpenComponent })}
                  />
                ) : (
                  <WebPagePanel
                    runtime={runtime}
                    onAggregateChanged={onAggregateChanged}
                  />
                )}
              </ExternalModuleBoundary>
            </div>
          </div>
        )}
      </div>
      {settingsOpen ? (
        <ExternalIndexSettingsDialog
          catalog={catalog}
          loadError={loadError}
          moduleStatus={moduleStatus}
          onClose={() => setSettingsOpen(false)}
        />
      ) : null}
    </section>
  );
}

const ignoreKnowledgeSelection = () => undefined;

export function ExternalIndexView(
  props: Parameters<typeof ExternalIndexContent>[0],
) {
  return (
    <ExternalResourceDetailsProvider
      runtime={props.runtime ?? resourceManagerRuntime}
    >
      <ExternalIndexContent {...props} />
    </ExternalResourceDetailsProvider>
  );
}
