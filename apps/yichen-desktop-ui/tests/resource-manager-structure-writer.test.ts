import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import test from "node:test";

const read = (...segments: string[]) =>
  readFileSync(resolve(process.cwd(), ...segments), "utf8");

test("local Stage 1 structure has one production writer", () => {
  const productionSources = [
    read("apps/yichen-desktop/src-tauri/src/main.rs"),
    read("apps/yichen-desktop/src-tauri/src/resource_manager.rs"),
    read("apps/yichen-desktop-ui/src/platform/resource-manager-runtime.ts"),
    read(
      "apps/yichen-desktop-ui/src/components/resources/resource-manager-view.tsx",
    ),
    read("crates/yichen-contracts/src/lib.rs"),
    read("crates/yichen-resource/src/lib.rs"),
  ].join("\n");

  assert.doesNotMatch(
    productionSources,
    /resource_manager_index_structure_patch|resource\.manager_index_structure_patch|ResourceIndexStructurePatch(?:Request|Result|Disposition)|patchIndexStructure|resourceManagerStructurePatchRequest/u,
  );
  assert.match(
    read("apps/yichen-desktop/src-tauri/src/resource_manager.rs"),
    /resource_manager_stage1_structure_replace/u,
  );
  assert.match(
    read("apps/yichen-desktop-ui/src/platform/resource-manager-runtime.ts"),
    /replaceStage1Structure/u,
  );
  assert.match(
    read("crates/yichen-resource/src/storage.rs"),
    /replace_stage1_structure_selection/u,
  );
});

test("saving the Stage 1 structure never starts a second index path", () => {
  const reviewView = read(
    "apps/yichen-desktop-ui/src/components/resources/resource-manager-view.tsx",
  );

  assert.doesNotMatch(
    reviewView,
    /runtime\.(?:forceUpdate|rerunIndexFacts)\s*\(/u,
  );
  assert.doesNotMatch(
    reviewView,
    /resourceManagerInitialStructureContinuationRequest/u,
  );
  assert.match(
    reviewView,
    /continuation !== null && requestedPaths\.length === 0/u,
  );
});

test("legacy review structure decisions remain readable but cannot be newly saved", () => {
  const reviewContract = read(
    "crates/yichen-contracts/src/resource_index_review.rs",
  );
  const desktopManager = read(
    "apps/yichen-desktop/src-tauri/src/resource_manager.rs",
  );
  const reviewView = read(
    "apps/yichen-desktop-ui/src/components/resources/resource-manager-view.tsx",
  );

  assert.match(
    reviewContract,
    /pub struct ResourceIndexReviewBoundaryDecision/u,
  );
  assert.match(
    desktopManager,
    /resource\.index_review_legacy_structure_read_only/u,
  );
  assert.doesNotMatch(reviewView, /展开一级|合并上级/u);
});
