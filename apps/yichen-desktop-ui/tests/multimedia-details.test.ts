import assert from "node:assert/strict";
import test from "node:test";
import type { ResourceIndexViewSection, ResourceManagerResourceInfo } from "../../../.tmp/yichen-contracts/index.js";
import { createMultimediaResourceDetails } from "../src/platform/multimedia-resource-details.js";
import type { ResourceManagerRuntimePort } from "../src/platform/resource-manager-runtime.js";
import type { ResourceInfo } from "../src/modules/multimedia/contracts.js";
import { formatResourceUpdatedAt } from "../src/modules/multimedia/ui/use-resource-details.js";

const resource: ResourceInfo = { ref: { kind: "local", resourceId: "12", itemId: "track" }, title: "Accepted title", revision: "decoder-source-id" };
const catalog = { entry_id: "entry-12", resource_id: 12, record_revision: 9, credential_revision: 7, index_document_revision: 4,
  credential_updated_at_unix_ms: 1234, items: [{ item_id: "track" }] } as ResourceManagerResourceInfo;
const section = (key: string, value: unknown, id = "record-a"): ResourceIndexViewSection => ({ item_id: "track", stage_id: "stage2", record_id: id,
  fields: [{ stable_field_key: key, values: [value], provenance: [{ url: "https://source.invalid/reference", exact: true }],
    frozen_definition: {}, current_definition: null, read_only: true, compatibility: "exact" }],
} as unknown as ResourceIndexViewSection);

test("resource update labels preserve unknown time instead of inventing a comment publication time", () => {
  for (const value of [null, 0, Number.NaN, Number.POSITIVE_INFINITY]) assert.equal(formatResourceUpdatedAt(value), "未知");
  assert.match(formatResourceUpdatedAt(Date.UTC(2026, 9, 26)), /2026/);
});

test("local details use the exact catalog entry and item, keeping metadata revisions separate from decoder revision", async () => {
  const calls: unknown[] = [];
  const comments = section("comment", { kind: "review", title: "Quoted material", url: "https://source.invalid/review", full_text: "Complete existing source text" }, "comment-full");
  const runtime = {
    async getLocalDetail(request: unknown) { calls.push(request); return { resource: catalog }; },
    async readIndex(request: unknown) { calls.push(request); return { resource_id: 12, item_id: "track", sections: [section("creator", "Actual creator")] }; },
    async loadStage2Detail(request: unknown) { calls.push(request); return { stage2_sections: [comments, { ...comments, item_id: "other" }] }; },
    async revealLogicTarget(request: unknown) { calls.push(request); },
  } as unknown as ResourceManagerRuntimePort;
  const port = createMultimediaResourceDetails({ isCurrent: () => true, lookupLocal: async ref => { assert.deepEqual(ref, resource.ref); return catalog; }, runtime });
  const result = await port.load(resource, new AbortController().signal);
  assert.equal(result.sourceRevision, "decoder-source-id"); assert.equal(result.metadataRevision, "local:9:7:4");
  assert.deepEqual(result.fields.map(field => field.key), ["creator", "comment"]);
  assert.equal(result.comments.length, 1); assert.equal(result.comments[0]!.text, "Complete existing source text");
  assert.equal(result.comments[0]!.kind, "reference"); assert.match(result.comments[0]!.provenance[0]!, /exact/);
  assert.deepEqual(calls, [{ entry_id: "entry-12" }, { resource_id: 12, item_id: "track", stage_filter: null, view_mode: "current_projection" }, { entry_id: "entry-12", item_id: "track" }]);
  await port.reveal(resource, "select_target", new AbortController().signal);
  assert.deepEqual(calls.at(-1), { resource_id: 12, item_id: "track", mode: "select_target" });
  assert.equal(resource.revision, "decoder-source-id");
});

test("external manual text remains one truthful material, never a fabricated platform comment stream", async () => {
  const external: ResourceInfo = { ...resource, ref: { kind: "external", providerId: "netmusic", resourceId: "21" } };
  const port = createMultimediaResourceDetails({ isCurrent: () => true, lookupLocal: async () => { throw new Error("must_not_read_local"); },
    runtime: { externalV2GetDetail: async () => ({ entry: { module_id: "netmusic", module_resource_id: 21, row_revision: 5,
      content_is_preview: false, updated_at_unix_ms: 123, mechanical_name: "Actual title", source_fields: { imported_field: "kept" },
      effective_content: { author: "Actual creator", description: "Actual description", comments: "First paragraph\n\nSecond paragraph" } } }) } as unknown as ResourceManagerRuntimePort });
  const result = await port.load(external, new AbortController().signal);
  assert.equal(result.comments.length, 1); assert.equal(result.comments[0]!.kind, "manual");
  assert.equal(result.comments[0]!.text, "First paragraph\n\nSecond paragraph"); assert.equal(result.canReveal, false);
  assert.equal(result.metadataRevision, "external:5"); assert.equal(result.sourceRevision, "decoder-source-id");
  assert.doesNotMatch(JSON.stringify(result.comments), /likes|username|platform|timestamp/);
  await assert.rejects(port.reveal(external, "open_directory", new AbortController().signal), /没有本机位置/);
});

test("late owner changes and aborted location actions cannot publish details or reach native reveal", async () => {
  let live = true, detail = 0, reveals = 0;
  const port = createMultimediaResourceDetails({ isCurrent: () => live,
    lookupLocal: async () => { live = false; return catalog; },
    runtime: { getLocalDetail: async () => { detail++; throw new Error("unexpected"); }, revealLogicTarget: async () => { reveals++; } } as unknown as ResourceManagerRuntimePort });
  await assert.rejects(port.load(resource, new AbortController().signal), /owner_changed/);
  assert.equal(detail, 0); live = true;
  await assert.rejects(port.reveal(resource, "select_target", new AbortController().signal), /owner_changed/);
  assert.equal(reveals, 0);
});

test("unreadable comment materials remain distinct from an empty or disconnected comment source", async () => {
  const port = createMultimediaResourceDetails({ isCurrent: () => true, lookupLocal: async () => catalog,
    runtime: { getLocalDetail: async () => ({ resource: catalog }), readIndex: async () => ({ resource_id: 12, item_id: "track", sections: [] }),
      loadStage2Detail: async () => { throw new Error("offline"); } } as unknown as ResourceManagerRuntimePort });
  const result = await port.load(resource, new AbortController().signal);
  assert.deepEqual(result.comments, []); assert.match(result.commentsError!, /未能读取/);
});
