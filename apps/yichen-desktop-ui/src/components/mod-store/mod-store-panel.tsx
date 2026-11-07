import {
  Download,
  FileArchive,
  LoaderCircle,
  RotateCw,
  Search,
  Upload,
  Wand2,
} from "lucide-react";
import { useEffect, useRef, useState } from "react";

import type {
  ModInstallHandbookListResult,
  ModInstallPlanDraft,
  ModOfficialRepositoryHealthResult,
  ModPendingInstallRecord,
  ModPendingListResult,
  ModRepositoryPackageListResult,
  ModRepositoryPackageSummary,
} from "../../../../../.tmp/yichen-contracts/index.js";
import { effectAttributes } from "../../design/effects.js";
import {
  modStoreInstallationRuntime,
  refreshModStoreInstalledViews,
} from "../../platform/mod-store-review-runtime.js";
import { modStoreRuntime } from "../../platform/mod-store-runtime.js";
import { ModStoreReviewPanel } from "./mod-store-review-panel.js";

const MOD_STORE_AVAILABLE = false;

type ModStoreState =
  | Readonly<{ phase: "loading" }>
  | Readonly<{
      phase: "ready";
      pending: ModPendingListResult;
      handbooks: ModInstallHandbookListResult;
      officialHealth: ModOfficialRepositoryHealthResult;
      catalog: ModRepositoryPackageListResult;
      draft: ModInstallPlanDraft | null;
    }>
  | Readonly<{ phase: "failed" }>;

export function ModStorePanel({
  onRefreshInstalledWorkspace,
}: {
  onRefreshInstalledWorkspace: () => Promise<void>;
}) {
  const [attempt, setAttempt] = useState(0);
  const [busyPendingId, setBusyPendingId] = useState<string | null>(null);
  const [operationError, setOperationError] = useState<string | null>(null);
  const [importNotice, setImportNotice] = useState<string | null>(null);
  const importRequest = useRef<string | null>(null);
  const operationGate = useRef(false);
  const mounted = useRef(true);
  const [catalogSearchText, setCatalogSearchText] = useState("");
  const [catalogQuery, setCatalogQuery] = useState("");
  const [state, setState] = useState<ModStoreState>({ phase: "loading" });

  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);

  async function refreshPending() {
    const pending = await modStoreRuntime.pendingList();
    if (mounted.current)
      setState((current) =>
        current.phase === "ready" ? { ...current, pending } : current,
      );
  }

  async function importZip() {
    if (operationGate.current || busyPendingId !== null) return;
    operationGate.current = true;
    setBusyPendingId("import");
    setOperationError(null);
    setImportNotice(null);
    importRequest.current ??= `mod-import:${crypto.randomUUID()}`;
    try {
      const result = await modStoreInstallationRuntime.importZip(
        importRequest.current,
      );
      if (!mounted.current) return;
      if (result.cancelled) {
        importRequest.current = null;
        return;
      }
      if (result.preview === null) throw new Error("missing_import_preview");
      importRequest.current = null;
      setImportNotice(
        `已导入 ${result.preview.component_id} · ${result.preview.component_version}；导入未执行审查或安装。`,
      );
      await refreshPending();
    } catch {
      if (mounted.current)
        setOperationError(
          "导入或待安装区刷新未完成，请核对候选列表；未自动审查或安装。",
        );
    } finally {
      operationGate.current = false;
      if (mounted.current) setBusyPendingId(null);
    }
  }

  useEffect(() => {
    if (!MOD_STORE_AVAILABLE) return;
    void attempt;
    let active = true;
    setState({ phase: "loading" });
    void Promise.all([
      modStoreRuntime.pendingList(),
      modStoreRuntime.handbookList(),
      modStoreRuntime.officialRepositoryHealth(),
      modStoreRuntime.repositoryPackageList({
        repository_id: "official.default",
        search_text: catalogQuery.length > 0 ? catalogQuery : null,
        limit: 64,
      }),
    ])
      .then(([pending, handbooks, officialHealth, catalog]) => {
        if (active)
          setState({
            phase: "ready",
            pending,
            handbooks,
            officialHealth,
            catalog,
            draft: null,
          });
      })
      .catch(() => {
        if (active) setState({ phase: "failed" });
      });
    return () => {
      active = false;
    };
  }, [attempt, catalogQuery]);

  async function requestDraft(record: ModPendingInstallRecord) {
    if (state.phase !== "ready" || busyPendingId !== null) return;
    setBusyPendingId(record.pending_id);
    setOperationError(null);
    try {
      const draft = await modStoreRuntime.installPlanDraft(record.pending_id);
      setState({ ...state, draft });
    } catch {
      setOperationError("安装方案获取失败，候选包仍保留在待安装区。");
    } finally {
      setBusyPendingId(null);
    }
  }

  async function downloadPackage(packageSummary: ModRepositoryPackageSummary) {
    if (state.phase !== "ready" || busyPendingId !== null) return;
    setBusyPendingId(packageSummary.package.package_id);
    setOperationError(null);
    try {
      await modStoreRuntime.repositoryPackageDownload({
        repository_id: packageSummary.repository_id,
        package_id: packageSummary.package.package_id,
        expected_zip_sha256: packageSummary.package.zip_sha256,
      });
      setAttempt((value) => value + 1);
    } catch {
      setOperationError("下载未完成，请检查仓库连接后重试。");
    } finally {
      setBusyPendingId(null);
    }
  }

  function submitCatalogSearch() {
    setCatalogQuery(catalogSearchText.trim());
  }

  if (!MOD_STORE_AVAILABLE) {
    return (
      <section className="mod-store-panel" aria-label="组件仓库">
        <section className="mod-store-ingest" aria-label="组件仓库操作">
          <strong>组件仓库</strong>
          <div>
            <button type="button" disabled><Upload size={16} aria-hidden="true" />导入 ZIP</button>
            <button type="button" disabled><Download size={16} aria-hidden="true" />下载与安装</button>
            <button type="button" disabled><Wand2 size={16} aria-hidden="true" />审查</button>
            <button type="button" disabled><RotateCw size={16} aria-hidden="true" />刷新</button>
          </div>
        </section>
        <p className="mod-store-status" role="status">组件仓库暂未开放</p>
      </section>
    );
  }

  if (state.phase === "loading") {
    return (
      <div className="mod-store-status" role="status">
        <LoaderCircle size={18} className="spin" aria-hidden="true" />
        正在读取模组待安装区
      </div>
    );
  }
  if (state.phase === "failed") {
    return (
      <div className="mod-store-status" role="alert">
        <span>模组待安装区暂时不可用</span>
        <button
          type="button"
          aria-label="重试读取模组待安装区"
          data-tooltip="重试"
          onClick={() => setAttempt((value) => value + 1)}
          {...effectAttributes("press_feedback")}
        >
          <RotateCw size={17} aria-hidden="true" />
        </button>
      </div>
    );
  }
  return (
    <section className="mod-store-panel" aria-label="模组文件">
      <section className="mod-store-ingest" aria-label="模组上传与导入">
        <strong>上传与导入</strong>
        <div>
          <button
            type="button"
            disabled={busyPendingId !== null}
            onClick={() => void importZip()}
            {...effectAttributes("press_feedback")}
          >
            <Upload size={16} aria-hidden="true" />
            导入 ZIP
          </button>
          <button type="button" disabled {...effectAttributes("none")}>
            <Upload size={16} aria-hidden="true" />
            上传到仓库
          </button>
        </div>
      </section>
      <div className="mod-store-summary">
        <strong>待安装区</strong>
        <span>{state.pending.records.length} 个候选包</span>
        <span>{state.handbooks.handbooks.length} 份安装手册</span>
        <span>{officialHealthLabel(state.officialHealth)}</span>
      </div>
      <section className="mod-store-catalog" aria-label="仓库目录">
        <div className="mod-store-catalog-toolbar">
          <strong>官方仓库</strong>
          <input
            type="search"
            value={catalogSearchText}
            onChange={(event) => setCatalogSearchText(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === "Enter") submitCatalogSearch();
            }}
            aria-label="搜索官方仓库"
          />
          <button
            type="button"
            onClick={submitCatalogSearch}
            {...effectAttributes("press_feedback")}
          >
            <Search size={16} aria-hidden="true" />
            搜索
          </button>
        </div>
        {state.catalog.packages.length === 0 ? (
          <div className="mod-store-empty">
            <FileArchive size={24} aria-hidden="true" />
            <span>当前仓库暂无可下载模组</span>
          </div>
        ) : (
          <div className="mod-store-list">
            {state.catalog.packages.map((packageSummary) => (
              <article
                className="mod-store-row"
                key={`${packageSummary.repository_id}:${packageSummary.package.package_id}`}
              >
                <div>
                  <strong>{packageSummary.package.display_name}</strong>
                  <small>
                    {packageKindLabel(packageSummary.package.package_kind)} ·{" "}
                    {packageSummary.package.version_label}
                  </small>
                </div>
                <button
                  type="button"
                  disabled={busyPendingId !== null}
                  onClick={() => void downloadPackage(packageSummary)}
                  {...effectAttributes("press_feedback")}
                >
                  <Download size={16} aria-hidden="true" />
                  下载
                </button>
              </article>
            ))}
          </div>
        )}
      </section>
      {operationError && <p role="alert">{operationError}</p>}
      {importNotice && <p role="status">{importNotice}</p>}
      <ModStoreReviewPanel
        onInstalled={() =>
          refreshModStoreInstalledViews(
            refreshPending,
            onRefreshInstalledWorkspace,
          )
        }
        records={state.pending.records.filter(
          (record) => record.package.package_kind === "component",
        )}
      />
      {state.pending.records.length === 0 ? (
        <div className="mod-store-empty">
          <FileArchive size={24} aria-hidden="true" />
          <span>暂无待安装模组</span>
        </div>
      ) : (
        <div className="mod-store-list">
          {state.pending.records
            .filter((record) => record.package.package_kind !== "component")
            .map((record) => (
              <article className="mod-store-row" key={record.pending_id}>
                <div>
                  <strong>{record.package.display_name}</strong>
                  <small>
                    {packageKindLabel(record.package.package_kind)} ·{" "}
                    {record.status}
                  </small>
                </div>
                <button
                  type="button"
                  disabled={busyPendingId !== null}
                  onClick={() => void requestDraft(record)}
                  {...effectAttributes("press_feedback")}
                >
                  <Wand2 size={16} aria-hidden="true" />
                  安装方案
                </button>
              </article>
            ))}
        </div>
      )}
      {state.draft === null ? null : (
        <section className="mod-store-draft" aria-label="LLM 安装方案入口">
          <h2>安装方案入口</h2>
          <p>{state.draft.instruction_text}</p>
        </section>
      )}
    </section>
  );
}

function officialHealthLabel(
  health: ModOfficialRepositoryHealthResult,
): string {
  switch (health.state) {
    case "reachable":
      return "官方仓库可达";
    case "unreachable":
      return "官方仓库不可达";
    case "misconfigured":
      return "官方仓库配置异常";
    default:
      return "官方仓库未检查";
  }
}

function packageKindLabel(kind: string): string {
  switch (kind) {
    case "component":
      return "组件";
    case "component_view_style":
      return "组件窗口样式";
    case "beichen_capability_protocol":
      return "北辰能力协议";
    case "xingshi_graph_design":
      return "星识设计图";
    case "sequencer_protocol":
      return "序轨协议";
    case "resource_index_data":
      return "资源索引数据";
    default:
      return "资源附属信息";
  }
}
