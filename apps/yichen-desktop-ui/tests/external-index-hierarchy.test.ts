import assert from "node:assert/strict";
import test from "node:test";

import type { ExternalIndexV2Entry } from "../../../.tmp/yichen-contracts/index.js";
import {
  externalKnowledgeIndexSelections,
  externalLoginErrorText,
  externalNextKnowledgeSelection,
  externalNextPackageItemSelection,
  externalPackageItemSelection,
  externalSearchAutoExpandedContainers,
} from "../src/components/resources/external-index-view.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";

function entry(
  id: number,
  role: "package" | "item",
  parentId: number | null,
): ExternalIndexV2Entry {
  return {
    module_id: "test",
    module_resource_id: id,
    role,
    parent_module_resource_id: parentId,
  } as ExternalIndexV2Entry;
}

test("external table search auto-expands only a bounded set of top-level containers", () => {
  const entries = [
    ...Array.from({ length: 15 }, (_, index) =>
      entry(index + 1, "package", null),
    ),
    entry(90, "item", null),
    entry(91, "package", 1),
  ];

  assert.deepEqual(
    externalSearchAutoExpandedContainers(entries, "命中", 3).map(
      (candidate) => candidate.module_resource_id,
    ),
    [1, 2, 3],
  );
  assert.deepEqual(externalSearchAutoExpandedContainers(entries, ""), []);
});

test("external package item selection remains scoped to its parent package", () => {
  let selected = new Map<number, ReadonlySet<number>>();
  selected = new Map(
    externalNextPackageItemSelection(selected, 10, [101, 102], true),
  );
  selected = new Map(
    externalNextPackageItemSelection(selected, 20, [201], true),
  );

  assert.deepEqual([...externalPackageItemSelection(selected, 10)], [101, 102]);
  assert.deepEqual([...externalPackageItemSelection(selected, 20)], [201]);

  selected = new Map(
    externalNextPackageItemSelection(selected, 10, [101, 102], false),
  );
  assert.deepEqual([...externalPackageItemSelection(selected, 10)], []);
  assert.deepEqual([...externalPackageItemSelection(selected, 20)], [201]);
});

test("external knowledge selection retains paged identities and package semantics", () => {
  const packageOne = entry(1, "package", null);
  const itemTwo = entry(2, "item", 1);
  const itemThree = entry(3, "item", 1);
  const packageFour = entry(4, "package", null);
  let selected = new Map<string, ExternalIndexV2Entry>();
  selected = new Map(externalNextKnowledgeSelection(selected, itemTwo, true));
  selected = new Map(
    externalNextKnowledgeSelection(selected, packageFour, true),
  );

  // Item three arrives on another page; item two remains selected by identity.
  selected = new Map(externalNextKnowledgeSelection(selected, itemThree, true));

  assert.deepEqual(externalKnowledgeIndexSelections([...selected.values()]), [
    {
      source_kind: "external",
      module_id: "test",
      module_resource_id: 1,
      selected_item_ids: [2, 3],
    },
    {
      source_kind: "external",
      module_id: "test",
      module_resource_id: 4,
      selected_item_ids: null,
    },
  ]);

  selected = new Map(
    externalNextKnowledgeSelection(selected, packageOne, true),
  );
  assert.deepEqual(externalKnowledgeIndexSelections([...selected.values()]), [
    {
      source_kind: "external",
      module_id: "test",
      module_resource_id: 1,
      selected_item_ids: null,
    },
    {
      source_kind: "external",
      module_id: "test",
      module_resource_id: 4,
      selected_item_ids: null,
    },
  ]);

  selected = new Map(externalNextKnowledgeSelection(selected, itemTwo, true));
  assert.deepEqual(externalKnowledgeIndexSelections([...selected.values()]), [
    {
      source_kind: "external",
      module_id: "test",
      module_resource_id: 1,
      selected_item_ids: [2],
    },
    {
      source_kind: "external",
      module_id: "test",
      module_resource_id: 4,
      selected_item_ids: null,
    },
  ]);
});

function loginFailure(safeParams: Readonly<Record<string, string>>) {
  return new DesktopRuntimeError(
    "external_platform.qq_login_failed",
    "trace-qq-login",
    {
      category: "dependency_unavailable",
      retryability: "manual",
      safe_params: safeParams,
    },
  );
}

test("external login errors append only a bounded diagnostic cause code", () => {
  assert.equal(
    externalLoginErrorText(
      loginFailure({
        cause_code: "external_platform.qq_login.check_sig_cookie",
        upstream_detail: "must-not-be-rendered",
      }),
      "QQ 音乐登录轮询失败",
    ),
    "QQ 音乐登录轮询失败（external_platform.qq_login_failed；原因：external_platform.qq_login.check_sig_cookie）",
  );

  const original = "QQ 音乐登录启动失败（external_platform.qq_login_failed）";
  assert.equal(
    externalLoginErrorText(
      loginFailure({ upstream_detail: "must-not-be-rendered" }),
      "QQ 音乐登录启动失败",
    ),
    original,
  );
  assert.equal(
    externalLoginErrorText(
      loginFailure({ cause_code: `external_platform.${"x".repeat(128)}` }),
      "QQ 音乐登录启动失败",
    ),
    original,
  );
  assert.equal(
    externalLoginErrorText(
      loginFailure({ cause_code: "https://example.invalid/?token=secret" }),
      "QQ 音乐登录启动失败",
    ),
    original,
  );
});
