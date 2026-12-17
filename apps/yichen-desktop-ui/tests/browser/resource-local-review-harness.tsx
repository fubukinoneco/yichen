import { createRoot } from "react-dom/client";
import type {
  ResourceManagerCatalogLoadResult,
  ResourceManagerResourceInfo,
} from "../../../../.tmp/yichen-contracts/index.js";
import { ResourceManagerView } from "../../src/components/resources/resource-manager-view.js";
import type {
  ContentIndexView,
  ResourceContentIndexPort,
} from "../../src/components/resources/resource-content-index-model.js";
import { resourceManagerRuntime } from "../../src/platform/resource-manager-runtime.js";
import "../../src/design/tokens.css";
import "../../src/components/resources/resource-manager-view.css";

const target = { entry_id: "entry-41", resource_id: 41, item_id: "item-a" };
const executionRef = `task:${"a".repeat(64)}`;
const resource = {
  entry_id: target.entry_id,
  resource_id: target.resource_id,
  package_name: "审查样本包",
  record_revision: 4,
  credential_revision: 3,
  status: 2,
  is_latest: true,
  update_detected: false,
  source_issue: null,
  total_size_bytes: 1,
  item_count: 1,
  items: [{
    item_id: target.item_id,
    source_labels: ["fixture.txt"],
    source_refs: [{ role: "resource_boundary", relative_ref: "fixture.txt" }],
    llm_semantics: { tags: [], creators: [] },
    script_facts: {
      total_size_bytes: 1, modified_at_unix_ms: null,
      detected_formats: ["text"], facets: [],
    },
  }],
  index_stage: {
    fact_snapshot: null, boundary_review: [],
    receipts: { facts: null, classifications: [] },
  },
} as unknown as ResourceManagerResourceInfo;
const catalog: ResourceManagerCatalogLoadResult = {
  scope: {
    scan_scope_id: "scope-review-fixture", root_display_name: "Review Fixture",
    generation: 1, activated_at_unix_ms: 1,
  },
  resources: [resource],
  loaded_at_unix_ms: 1,
  database_published_at_unix_ms: null,
};
let index: ContentIndexView = {
  values: { title: "已发布的样本名称", type: "book" }, references: [],
  candidate: null, source_directory: null, credential_revision: 3, published: true,
};
const loadPackage = async () => ({ [target.item_id]: index });
const contentIndex: ResourceContentIndexPort = {
  definition: async () => ({
    revision: "review-fixture", templates: [{ id: "book", label: "作品" }],
    fields: [
      { id: "title", label: "名称", template: "*", format: "text", group: "basic", summary: "title", options: [], meaning: "" },
      { id: "type", label: "类型", template: "*", format: "text", group: "basic", summary: "template", options: [], meaning: "" },
    ],
  }),
  loadPackage, refreshPackage: loadPackage,
  load: async () => index, refresh: async () => index,
  activities: async () => ({}),
  open: async () => { throw new Error("The animation fixture does not read documents"); },
  approve: async (requested, ref) => {
    if (requested.entry_id !== target.entry_id || requested.resource_id !== target.resource_id ||
        requested.item_id !== target.item_id || index.candidate?.execution_ref !== ref) {
      throw new Error("Approval must address the fixture's exact candidate");
    }
    return (index = { ...index, values: index.candidate.values, candidate: null });
  },
};
Object.assign(globalThis, {
  deliverReviewFixtureCandidate: () => {
    index = {
      ...index,
      candidate: {
        execution_ref: executionRef, values: { title: "待审的样本名称", type: "book" },
        references: [], stale: false,
      },
    };
  },
});
createRoot(document.getElementById("root")!).render(
  <ResourceManagerView
    initialPage="table"
    contentIndex={contentIndex}
    runtime={{
      ...resourceManagerRuntime,
      load: async () => catalog,
      loadIndexScheme: async () => ({ scheme: { revision: 3 } }) as never,
      pipelineCatalog: async () => ({ pipelines: [] }) as never,
      loadIndexActivity: async () => ({
        activities: [], snapshot_revision: 1, unchanged: false,
        has_active_work: false, recommended_poll_after_ms: 0, loaded_at_unix_ms: 1,
      }),
    }}
  />,
);
