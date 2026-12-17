import { createRoot } from "react-dom/client";
import { mockIPC } from "@tauri-apps/api/mocks";
import type { ExternalIndexV2Entry, ResourceUseSnapshot } from "../../../../.tmp/yichen-contracts/index.js";
import { ExternalIndexView } from "../../src/components/resources/external-index-view.js";
import { ExternalResourceDatabaseTable, ExternalResourceOverviewTable } from "../../src/components/resources/external-resource-tables.js";
import { LocalResourceOverviewTable, type LocalResourceOverviewRow } from "../../src/components/resources/local-resource-overview-table.js";
import { resourceManagerRuntime, type ResourceManagerRuntimePort } from "../../src/platform/resource-manager-runtime.js";
import "../../src/design/tokens.css";
import "../../src/components/resources/resource-manager-view.css";

const cover = `netease:${"a".repeat(64)}`;
const view = new URLSearchParams(location.search).get("view");
const metrics = { reads: [] as unknown[], uses: 0, localViews: [] as unknown[], unexpectedCommands: [] as string[] };
const entry = (id: number): ExternalIndexV2Entry => ({
  module_id: "netmusic_music", module_resource_id: id, role: "item", resource_kind: "song",
  remote_provider: "netease", remote_id: id === 2 ? "" : `fixture-${id}`, canonical_url: null,
  user_display_name: null, mechanical_name: `Layout fixture ${String(id).padStart(3, "0")}`,
  source_fields: {}, source_content: { author: "Fixture author", description: "Synthetic layout evidence" },
  user_content: { author: null, description: null, comments: null },
  effective_content: { author: "Fixture author", description: "Synthetic layout evidence", comments: null },
  content_is_preview: false, cover_ref: cover, usage_pipeline: "audio", parent_module_resource_id: null,
  remote_status: "active", row_revision: 1, created_at_unix_ms: 1, updated_at_unix_ms: id === 2 ? 0 : 1796783700000, knowledge_indexed: false,
});
const localRow = (entryId: string, resourceId: number, itemId: string, name: string): LocalResourceOverviewRow => ({
  entryId, resourceId, itemId, name, iconDescriptor: null, catalogTitle: "已发布的规范名称",
  responsible: "作者：范例", summary: `已发布简介 ${"LongSingleUnbrokenTitle".repeat(12)}`,
  tags: ["标签甲", "标签乙", "标签丙", "标签丁", "标签戊"], catalogNames: "已发布名称", materials: 1, notes: "",
  encyclopedia: "1 条链接", comment: "", academicAssessment: "", originalTitle: "", translatedTitles: "", aliases: "",
  category: "文本作品", releaseTime: "2026", publicIdentifiers: "", size: "32 KB", modified: "2026-12-09 08:25",
  diskFolder: itemId === "item-a" ? "C:\\resources\\actual" : null,
  formats: "text/plain", source: "", boundary: "single_file", imageSpec: "", audioSpec: "", videoSpec: "",
  documentSpec: "", archiveSpec: "", softwareSpec: "", diskLocation: "", indexingNote: "", statusLabel: "信息索引完成", tone: "normal",
});
const runtime: ResourceManagerRuntimePort = {
  ...resourceManagerRuntime,
  externalV2Catalog: async () => ({ modules: [] }),
  externalV2LoginStatus: async () => ({ logged_in: false, account_name: null, expires_at_unix_ms: null }),
  externalV2List: async request => {
    metrics.reads.push(request);
    if (request.query === "fixture-failure") throw new Error("fixture external catalog unavailable");
    const start = request.after_module_resource_id ?? 0;
    return { entries: Array.from({ length: Math.min(request.limit, 102 - start) }, (_, index) => {
      const value = entry(start + index + 1);
      if (view === "index" && value.module_resource_id === 3) return { ...value, role: "package" as const, remote_id: "local:fixture" };
      return { ...value, role: view === "packages" && request.parent_module_resource_id === null ? "package" as const : "item" as const };
    }),
      has_more: start === 0, next_after_module_resource_id: start === 0 ? request.limit : null,
      total_count: 102, source_updated_at_unix_ms: 1, module_status: [] };
  },
};
mockIPC((command, input) => {
  const request = (input as { request: { protocol_version: number; command_id: string; trace: unknown; payload: { target: ResourceUseSnapshot["target"] } } }).request;
  if (command !== "resource_manager_use_prepare") { metrics.unexpectedCommands.push(command); throw new Error(`fixture.unexpected:${command}`); }
  metrics.uses += 1;
  const data: ResourceUseSnapshot = {
    contract_version: 2, use_id: `layout-use-${metrics.uses}`, target: request.payload.target,
    pipeline_id: "fixture.unsupported", route: "unsupported", capabilities: [], phase: "completed",
    component_id: null, tool_id: null, instance_id: null, created_instance: false, browser_instance_id: null,
    component_command_id: null, module_id: null, module_open_ticket: null, module_open_result: null,
    error_code: null, created_at_unix_ms: 1, updated_at_unix_ms: 1,
  };
  return { protocol_version: request.protocol_version, command_id: request.command_id, trace: request.trace, outcome: { status: "succeeded", data } };
});

createRoot(document.getElementById("root")!).render(<main style={{ height: "calc(100vh - 32px)", display: "grid", gridTemplateRows: "minmax(0, 1fr)", padding: 12, boxSizing: "border-box" }}>
  <div className="resource-manager__workspace">
    {view === "local" || view === "overview" || view === "database" ? <div className="resource-manager__overview">
      {view === "local" ? <LocalResourceOverviewTable preferenceScope="layout-fixture" loading={false} error={null}
        packages={[
          { entryId: "entry-a", packageName: "本地资源甲", logicalFolder: "工作文档 / 样例", rows: [
            localRow("entry-a", 1, "item-a", "本地项甲"), localRow("entry-a", 1, "item-b", "本地项乙"),
          ] },
          { entryId: "entry-b", packageName: "本地资源乙", logicalFolder: null, rows: [localRow("entry-b", 2, "item-a", "本地项丙")] },
        ]} onView={target => metrics.localViews.push(target)} /> :
        view === "overview" ? <ExternalResourceOverviewTable runtime={runtime} preferenceScope="layout-fixture" /> : <ExternalResourceDatabaseTable runtime={runtime} />}
    </div> : <ExternalIndexView runtime={runtime} />}
  </div>
</main>);
Object.assign(globalThis, { externalResourceLayoutMetrics: metrics });
