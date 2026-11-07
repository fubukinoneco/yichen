import assert from "node:assert/strict";
import test from "node:test";

import { DesktopRuntimeError } from "../src/platform/ipc-client.js";
import {
  STANDARD_GUIDANCE_ROOT_IDS,
  createStandardGuidanceRuntime,
  decodeStandardGuidanceCatalog,
  decodeStandardGuidanceReading,
  standardGuidanceFailureMessage,
  type StandardGuidanceReading,
  type StandardGuidanceRequest,
} from "../src/platform/standard-guidance-runtime.js";

const reading: StandardGuidanceReading = {
  guide_id: STANDARD_GUIDANCE_ROOT_IDS[2], guide_name: "Framework guide", version: "2.0.0", definition_hash: "a".repeat(64),
  requested_locator: STANDARD_GUIDANCE_ROOT_IDS[2], locator_kind: "root", requested_purpose: "pixel_character", purpose: "pixel_character",
  resolution: "known_purpose", included_nodes: ["pixel_common", "pixel_character", "pixel_room"],
  content: "Whole selected block\nC-P04\nC-PC06 final paragraph", complete: true, read_only: true,
};
const catalog = {
  contract: "yichen.standard-guidance.catalog.v1", navigation_kind: "guide_navigation", read_only: true,
  roots: STANDARD_GUIDANCE_ROOT_IDS.map((guide_id, index) => ({
    guide_id, guide_name: ["Sequence guide", "Beichen guide", "Yichen guide"][index], version: "2.0.0", description: "Same-source navigation",
    purposes: [{ purpose: "index", title: "Index", node_ids: ["index"] }, { purpose: "pixel_character", title: "Character", node_ids: ["pixel_common", "pixel_character", "pixel_room"] }],
  })),
};

test("runtime exposes only the finite static document catalog and direct whole-purpose read", async () => {
  const calls: StandardGuidanceRequest[] = [];
  const runtime = createStandardGuidanceRuntime(async (request) => { calls.push(request); return request.operation === "catalog" ? catalog : reading; });
  assert.deepEqual(Object.keys(runtime), ["catalog", "read"]);
  assert.deepEqual(await runtime.catalog(), catalog);
  assert.deepEqual(await runtime.read(STANDARD_GUIDANCE_ROOT_IDS[2], "pixel_character"), reading);
  assert.deepEqual(calls, [{ operation: "catalog" }, { operation: "read", guide_id: STANDARD_GUIDANCE_ROOT_IDS[2], purpose: "pixel_character" }]);
});

test("exact legacy handbook locators are forwarded unchanged rather than rejected as arbitrary file reads", async () => {
  const locator = "handbooks/component_install.md";
  const runtime = createStandardGuidanceRuntime(async (request) => {
    assert.deepEqual(request, { operation: "read", guide_id: locator });
    return { ...reading, requested_locator: locator, locator_kind: "handbook_ref", requested_purpose: null, purpose: "component_publish" };
  });
  assert.equal((await runtime.read(locator)).requested_locator, locator);
  await assert.rejects(runtime.read("../private"), (error) => error instanceof DesktopRuntimeError && error.code === "guidance.request_invalid");
});

test("catalog is exactly three independent roots and declared selections, never a fourth old Stargraph root", () => {
  assert.deepEqual(decodeStandardGuidanceCatalog(catalog), catalog);
  for (const change of [{ roots: [...catalog.roots, catalog.roots[0]] }, { navigation_kind: "execution" }, { read_only: false }, { content: "second book" }]) {
    assert.throws(() => decodeStandardGuidanceCatalog({ ...catalog, ...change }));
  }
});

test("reading rejects partial, mismatched, forged receipt and oversized UTF8 result objects", () => {
  assert.deepEqual(decodeStandardGuidanceReading(reading, reading.requested_locator, "pixel_character"), reading);
  for (const change of [{ complete: false }, { read_only: false }, { requested_purpose: "other" }, { content: "" }, { included_nodes: ["same", "same"] }, { content_pin: "invented" }, { content: "中".repeat(9000) }]) {
    assert.throws(() => decodeStandardGuidanceReading({ ...reading, ...change }, reading.requested_locator, "pixel_character"));
  }
  assert.match(standardGuidanceFailureMessage(new DesktopRuntimeError("guidance.output_too_large", "")), /24 KiB/u);
});

test("unknown purpose returns the real complete index instead of a truncated or empty selection", () => {
  const index = { ...reading, requested_purpose: "unknown_task", purpose: "index", resolution: "unknown_purpose_index", included_nodes: ["index"] };
  assert.equal(decodeStandardGuidanceReading(index, reading.requested_locator, "unknown_task").resolution, "unknown_purpose_index");
});
