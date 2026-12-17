import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test from "node:test";
import { act, type ComponentProps } from "react";

import type {
  ResourceManagerCatalogLoadResult,
  ResourceManagerIndexBatchActivity,
  ResourceManagerIndexResult,
  ResourceManagerResourceInfo,
  ResourceManagerStage1StructureReplaceRequest,
} from "../../../.tmp/yichen-contracts/index.js";
import { ResourceManagerView } from "../src/components/resources/resource-manager-view.js";
import {
  contentIndexTargetKey,
  type ContentIndexAttempt,
  type ContentIndexTarget,
  type ContentIndexView,
  type ResourceContentIndexPort,
} from "../src/components/resources/resource-content-index-model.js";
import { localResourceCatalogStoreFor } from "../src/components/resources/local-resource-catalog-store.js";
import { resourceIndexActivityStoreFor } from "../src/platform/resource-index-activity-store.js";
import {
  resourceManagerRuntime,
  type ResourceManagerRuntimePort,
  type ResourceManagerStage1IndexRequest,
} from "../src/platform/resource-manager-runtime.js";

function resource(
  id: number,
  status: 2 | 5 | 6 | 7,
  path?: string,
): ResourceManagerResourceInfo {
  const items =
    path === undefined
      ? []
      : [
          {
            item_id: `item-${id}`,
            source_labels: [path],
            source_refs: [{ role: "resource_boundary", relative_ref: path }],
            llm_semantics: { tags: [], creators: [] },
            script_facts: {
              total_size_bytes: 1,
              modified_at_unix_ms: null,
              detected_formats: ["text"],
              facets: [],
            },
          },
        ];
  return {
    entry_id: `entry-${id}`,
    resource_id: id,
    record_revision: 4,
    credential_revision: 3,
    package_name: `Package ${id}`,
    status,
    is_latest: true,
    update_detected: status === 5,
    source_issue: status === 6 ? "credential_missing" : null,
    total_size_bytes: null,
    item_count: items.length,
    items,
    index_stage: {
      fact_snapshot: null,
      boundary_review: [{ review_id: "archived-review" }],
      receipts: { facts: null, classifications: [] },
    },
  } as unknown as ResourceManagerResourceInfo;
}

function catalog(
  resources: ResourceManagerResourceInfo[],
  generation = 1,
): ResourceManagerCatalogLoadResult {
  return {
    scope: {
      scan_scope_id: "scope-test",
      root_display_name: "Fixture",
      generation,
      activated_at_unix_ms: 1,
    },
    resources,
    loaded_at_unix_ms: generation,
    database_published_at_unix_ms: null,
  };
}

function testRuntime(
  readCatalog: () => ResourceManagerCatalogLoadResult,
): ResourceManagerRuntimePort {
  return {
    ...resourceManagerRuntime,
    load: async () => readCatalog(),
    loadIndexReview: async () => {
      throw new Error("archived review storage unavailable");
    },
    loadIndexScheme: async () => ({ scheme: { revision: 3 } }) as never,
    pipelineCatalog: async () => ({ pipelines: [] }) as never,
    loadIndexActivity: async () => activityResult([]),
  };
}

function activityResult(activities: ResourceManagerIndexBatchActivity[]) {
  return {
    activities,
    snapshot_revision: activities.length + 1,
    unchanged: false,
    has_active_work: false,
    recommended_poll_after_ms: 0,
    loaded_at_unix_ms: 10,
  };
}

async function withStructureView(
  runtime: ResourceManagerRuntimePort,
  check: (
    doc: Document,
    click: (node: HTMLElement) => Promise<void>,
  ) => Promise<void>,
  options: Pick<
    ComponentProps<typeof ResourceManagerView>,
    "contentIndex" | "indexingUnavailableReason"
  > = {},
  initialPage: ComponentProps<
    typeof ResourceManagerView
  >["initialPage"] = "table",
): Promise<void> {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<div id='root'></div>", {
    url: "https://validation.invalid/",
    pretendToBeVisual: true,
  });
  const doc = dom.window.document as Document;
  Object.defineProperties(dom.window.HTMLDialogElement.prototype, {
    showModal: {
      value(this: HTMLDialogElement) {
        this.setAttribute("open", "");
      },
    },
    close: {
      value(this: HTMLDialogElement) {
        this.removeAttribute("open");
      },
    },
  });
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [key, value] of Object.entries({
    window: dom.window,
    document: doc,
    IS_REACT_ACT_ENVIRONMENT: true,
  })) {
    previous.set(key, Object.getOwnPropertyDescriptor(globalThis, key));
    Object.defineProperty(globalThis, key, { configurable: true, value });
  }
  const { createRoot } = await import("react-dom/client");
  const root = createRoot(doc.getElementById("root")!);
  try {
    await act(async () =>
      root.render(
        <ResourceManagerView
          initialPage={initialPage}
          runtime={runtime}
          {...options}
        />,
      ),
    );
    await check(doc, async (node) => {
      await act(async () => node.click());
    });
  } finally {
    await act(async () => root.unmount());
    dom.window.close();
    for (const [key, descriptor] of previous) {
      if (descriptor === undefined) Reflect.deleteProperty(globalThis, key);
      else Object.defineProperty(globalThis, key, descriptor);
    }
  }
}

function button(doc: Document, label: string): HTMLButtonElement {
  const element = Array.from(doc.querySelectorAll("button")).find(
    (candidate) =>
      (candidate.getAttribute("aria-label") ??
        candidate.textContent?.trim()) === label,
  );
  assert.ok(element, `Expected button: ${label}`);
  return element;
}

test("the database settings deep link mounts the formal database workspace", async () => {
  await withStructureView(
    testRuntime(() => catalog([])),
    async (doc) => {
      const database = doc.querySelector('[data-page="database"]');
      assert.ok(database?.querySelector('[data-section="settings"]'));
      assert.equal(
        database
          ?.querySelector('[aria-label="数据库子页面"] [aria-current="page"]')
          ?.textContent?.trim(),
        "索引设置",
      );
      assert.equal(
        doc.querySelector('[aria-label="数据库切片分类绑定"]'),
        null,
      );
    },
    {},
    "knowledge_pipeline",
  );
});

const emptyIndexView: ContentIndexView = {
  values: {},
  references: [],
  candidate: null,
  source_directory: null,
  credential_revision: 3,
  published: false,
};

function contentPort(
  overrides: Partial<ResourceContentIndexPort>,
): ResourceContentIndexPort {
  return {
    definition: async () => ({ revision: "test", templates: [], fields: [] }),
    activities: async () => ({}),
    loadPackage: async (entryId) => ({
      [entryId.replace("entry-", "item-")]: emptyIndexView,
    }),
    refresh: async () => assert.fail("not a refresh action"),
    open: async () => assert.fail("not a document read action"),
    approve: async () =>
      assert.fail("receiving a result must not auto-approve it"),
    ...overrides,
  };
}

test("one standard receipt serves all selected items in a package; only a real candidate lights review", async () => {
  let current = catalog([resource(1, 2)]);
  const [pack] = catalog([resource(1, 2, "first.txt")]).resources;
  const fresh = {
    ...pack!,
    item_count: 2,
    items: [
      pack!.items[0]!,
      {
        ...pack!.items[0]!,
        item_id: "item-b",
        source_labels: ["second.txt"],
        source_refs: [
          { role: "resource_boundary" as const, relative_ref: "second.txt" },
        ],
      },
    ],
  };
  const runtime = testRuntime(() => current);
  const targets = [
    { entry_id: "entry-1", resource_id: 1, item_id: "item-1" },
    { entry_id: "entry-1", resource_id: 1, item_id: "item-b" },
  ];
  const firstRef = `task:${"1".repeat(64)}`;
  const replacementRef = `task:${"2".repeat(64)}`;
  const submissions: ContentIndexAttempt[][] = [];
  const statusReads: [ContentIndexTarget, string][] = [];
  const approvals: [ContentIndexTarget, string][] = [];
  let activeRef: string | null = null;
  let confirmedDelivery = false;
  const views: Record<string, ContentIndexView> = {
    "item-1": emptyIndexView,
    "item-b": emptyIndexView,
  };
  const contentIndex = contentPort({
    definition: async () => ({
      revision: "test",
      templates: [{ id: "book", label: "作品" }],
      fields: [
        {
          id: "title",
          label: "名称",
          template: "*",
          format: "text",
          group: "basic",
          summary: "title",
          options: [],
          meaning: "",
        },
        {
          id: "type",
          label: "类型",
          template: "*",
          format: "text",
          group: "basic",
          summary: "template",
          options: [],
          meaning: "",
        },
      ],
    }),
    loadPackage: async () => ({ ...views }),
    startMixedBatch: async (rows) => {
      submissions.push([...rows]);
      activeRef = rows[0]?.force ? replacementRef : firstRef;
      confirmedDelivery = false;
      return { queued: rows.length, skipped: 0, packages: 1 };
    },
    activities: async () =>
      Object.fromEntries(
        (submissions.at(-1) ?? []).map(({ target }) => [
          contentIndexTargetKey(target),
          {
            target,
            phase: confirmedDelivery ? "delivered" : "waiting_dispatch",
            executionRef: confirmedDelivery ? activeRef : null,
            queue: !confirmedDelivery,
            error: null,
          },
        ]),
      ),
    status: async (target, ref) => {
      statusReads.push([target, ref]);
      assert.equal(ref, activeRef);
      return { phase: "completed" };
    },
    load: async ({ item_id }) => views[item_id]!,
    approve: async (target, ref) => {
      const pending = views[target.item_id]!.candidate;
      assert.equal(pending?.execution_ref, ref);
      approvals.push([target, ref]);
      return (views[target.item_id] = {
        ...emptyIndexView,
        values: pending!.values,
        published: true,
      });
    },
  });
  const deliver = (
    ref: string,
    items: readonly ContentIndexTarget[],
    label: string,
  ) => {
    for (const target of items)
      views[target.item_id] = {
        ...views[target.item_id]!,
        candidate: {
          execution_ref: ref,
          values: { title: label + target.item_id, type: "book" },
          references: [],
          stale: false,
        },
      };
    confirmedDelivery = true;
  };
  await withStructureView(
    runtime,
    async (doc, click) => {
      const index = () => button(doc, "信息索引");
      const badge = () =>
        button(doc, "资源审查表").hasAttribute("data-review-pending");
      assert.equal(index().title, "暂无正式资源项");
      assert.equal(badge(), false);

      current = catalog([fresh], 2);
      await act(async () => {
        await localResourceCatalogStoreFor(runtime).refresh();
      });
      assert.equal(index().title, "请选择要索引的资源项或整个资源包");
      const selection = doc.querySelector<HTMLInputElement>(
        '[aria-label="选择资源包 Package 1"]',
      );
      assert.ok(selection);
      await click(selection);
      assert.equal(index().disabled, false);
      await click(index());
      assert.deepEqual(submissions, [
        targets.map((target) => ({ target, force: false })),
      ]);
      assert.match(
        doc.querySelector(".resource-content--catalog")?.textContent ?? "",
        /已登记 1 个包、2 项/u,
      );
      assert.equal(badge(), false);
      assert.equal(statusReads.length, 0);
      assert.equal(approvals.length, 0);

      deliver(firstRef, targets, "待审 ");
      await act(async () => {
        await new Promise((resolve) => setTimeout(resolve, 1_650));
      });
      assert.equal(badge(), true);
      assert.deepEqual(
        new Map(statusReads.map(([target, ref]) => [target.item_id, ref])),
        new Map(targets.map(({ item_id }) => [item_id, firstRef])),
      );
      assert.equal(index().title, "该资源项有待审查结果");

      await click(button(doc, "资源审查表"));
      const review = doc.querySelector('[aria-label="资源审查表"] table');
      assert.match(review?.textContent ?? "", /待审 item-1/u);
      assert.match(review?.textContent ?? "", /待审 item-b/u);
      assert.equal(button(doc, "批准所选").disabled, true);
      const candidates = [
        ...review!.querySelectorAll<HTMLInputElement>(
          '[aria-label^="选择待审项 "]',
        ),
      ];
      assert.equal(candidates.length, 2);
      for (const candidate of candidates) await click(candidate);
      await click(button(doc, "批准所选"));
      assert.deepEqual(
        approvals,
        targets.map((target) => [target, firstRef]),
      );
      assert.equal(badge(), false);

      await click(button(doc, "返回索引表"));
      await click(index());
      const intent = doc.querySelector(
        '[data-testid="resource-content-index-confirmation"]',
      );
      assert.match(intent?.textContent ?? "", /2 个资源项已有批准的索引/u);
      await click(button(doc, "不，跳过已索引项"));
      assert.equal(submissions.length, 1);
      await click(index());
      await click(button(doc, "是的，重新索引"));
      assert.deepEqual(
        submissions[1],
        targets.map((target) => ({ target, force: true })),
      );
      assert.equal(
        badge(),
        false,
        "queued replacement is not a new pending review",
      );

      deliver(replacementRef, targets, "重做 ");
      await act(async () => {
        await new Promise((resolve) => setTimeout(resolve, 1_650));
      });
      assert.equal(badge(), true);
      await click(button(doc, "资源审查表"));
      assert.match(
        doc.querySelector('[aria-label="资源审查表"] table')?.textContent ?? "",
        /重做 item-b/u,
      );
      assert.deepEqual(
        approvals,
        targets.map((target) => [target, firstRef]),
      );
    },
    { contentIndex },
  );
});

test("scan-only displays but cannot start either workflow step", async () => {
  const runtime = {
    ...testRuntime(() => catalog([resource(1, 2, "indexed.txt")])),
    index: async () => assert.fail("scan-only must not submit structure"),
  };
  const reason = "本次仅扫描凭证";
  await withStructureView(
    runtime,
    async (doc, click) => {
      const item = doc.querySelector<HTMLInputElement>(
        '[data-parent-entry-id="entry-1"] input',
      );
      assert.ok(item);
      await click(item);
      for (const name of [
        "结构判断",
        "信息索引",
        "调整 Package 1 的资源结构",
      ]) {
        const action = button(doc, name);
        assert.equal(action.disabled, true, name);
        await click(action);
      }
      assert.equal(button(doc, "信息索引").title, reason);
      assert.equal(button(doc, "结构判断").title, reason);
      assert.equal(doc.querySelector('[role="dialog"]'), null);
    },
    {
      indexingUnavailableReason: reason,
      contentIndex: contentPort({
        startMixedBatch: async () =>
          assert.fail("scan-only must not submit information"),
        status: async () => assert.fail("scan-only must not read task status"),
      }),
    },
  );
});

test("structure keeps global ordinary work implicit but forces only explicitly confirmed existing packages", async () => {
  const resources = Array.from({ length: 513 }, (_, index) =>
    resource(index + 1, 2),
  );
  resources.push(
    resource(514, 2, "indexed.txt"),
    resource(515, 7),
    resource(516, 6),
  );
  const submitted: ResourceManagerStage1IndexRequest[] = [];
  const response: ResourceManagerIndexResult = {
    batches: [],
    runs: [],
    skipped_current_count: 1,
    skipped_active_count: 1,
    skipped_unavailable_count: 1,
  };
  let current = catalog(resources);
  const runtime = {
    ...testRuntime(() => current),
    index: async (input: ResourceManagerStage1IndexRequest) => {
      submitted.push(input);
      return response;
    },
  };
  await withStructureView(runtime, async (doc, click) => {
    await click(button(doc, "结构判断"));
    assert.match(
      doc.querySelector('[data-index-kind="structure"]')?.textContent ?? "",
      /516 个资源包/u,
    );
    await click(button(doc, "不，跳过已索引项"));
    assert.match(
      doc.body.textContent ?? "",
      /没有登记新的结构判断任务。跳过：1 包已有正式资源项、1 包已有活动任务、1 包不可用/u,
    );
    await click(button(doc, "结构判断"));
    await click(button(doc, "是的，重新索引"));
    const explicitSelection = doc.querySelector<HTMLInputElement>(
      '[aria-label="选择资源包 Package 514"]',
    );
    assert.ok(explicitSelection);
    await click(explicitSelection);
    await click(button(doc, "结构判断"));
    current = catalog(
      resources.map((row) =>
        row.resource_id === 514 ? { ...row, record_revision: 5 } : row,
      ),
      2,
    );
    await act(async () => {
      await localResourceCatalogStoreFor(runtime).refresh();
    });
    await click(button(doc, "是的，重新索引"));
    assert.deepEqual(
      submitted.map((request) => [
        request.force,
        request.stage1_structure_only,
        request.selections,
      ]),
      [
        [false, true, []],
        [false, true, []],
        [
          true,
          true,
          [
            {
              entry_id: "entry-514",
              expected_revision: 4,
              target_item_ids: [],
            },
          ],
        ],
      ],
    );
    assert.match(
      doc.body.textContent ?? "",
      /目录或勾选范围发生变化，没有提交结构判断/u,
    );
  });
});

test("termination and manual save use only the published catalog to mark completed structure", async () => {
  let current = catalog([resource(1, 2)]);
  let catalogReads = 0;
  let activities: ResourceManagerIndexBatchActivity[] = [];
  let canReadStructure = false;
  let finishReviewRead!: () => void;
  const pendingReviewRead = new Promise<void>((resolve) => {
    finishReviewRead = resolve;
  });
  const indexRequests: ResourceManagerStage1IndexRequest[] = [];
  const terminal = {
    batch: { batch_id: "batch-1", status: "completed", created_at_unix_ms: 1 },
    progress: {
      status: "completed",
      control: { state: "active", revision: 2 },
      failed_count: 0,
    },
    run_progress: [],
    batch_frozen_route: null,
    run_checkpoints: [],
    pending_classification_confirmation_total_count: 0,
    pending_classification_confirmations: [],
    execution_route_state: "workbench_managed",
  } as unknown as ResourceManagerIndexBatchActivity;
  const runtime = {
    ...testRuntime(() => {
      catalogReads += 1;
      return current;
    }),
    loadIndexReview: async () => {
      await pendingReviewRead;
      throw new Error("archived review storage unavailable");
    },
    loadIndexActivity: async () => activityResult(activities),
    index: async (input: ResourceManagerStage1IndexRequest) => {
      indexRequests.push(input);
      return {
        batches: [],
        runs: [],
        skipped_current_count: 0,
        skipped_active_count: 0,
        skipped_unavailable_count: 0,
      };
    },
    loadStage1Structure: async () => {
      if (!canReadStructure) throw new Error("read refused");
      return {
        entry_id: "entry-1",
        package_name: "Package 1",
        selected_paths: ["published.txt"],
        nodes: [
          {
            item_id: "item-1",
            relative_path: "published.txt",
            parent_relative_path: ".",
            display_name: "published.txt",
            kind: "file" as const,
            size_bytes: 1,
            selected: true,
            selectable: true,
            icon: {
              fallback_kind: "unknown" as const,
              has_custom_icon: false,
              presentation_revision: 0,
            },
          },
        ],
      };
    },
    replaceStage1Structure: async (
      request: ResourceManagerStage1StructureReplaceRequest,
    ) => {
      assert.deepEqual(request.selected_paths, []);
      current = catalog([resource(1, 2)], current.scope.generation + 1);
      return {
        entry_id: "entry-1",
        selected_paths: [],
        resource_item_count: 0,
        added_item_ids: [],
        removed_item_ids: ["item-1"],
        catalog: current,
      };
    },
  };
  await withStructureView(runtime, async (doc, click) => {
    const row = () => doc.querySelector('[data-resource-entry-id="entry-1"]');
    const complete = () =>
      Boolean(row()?.querySelector('[aria-label="已完成结构判断"]'));
    const packageSelection = () =>
      doc.querySelector<HTMLInputElement>(
        '[aria-label="选择资源包 Package 1"]',
      );
    assert.equal(complete(), false);
    const checkbox = packageSelection();
    assert.ok(checkbox);
    await click(checkbox);
    assert.equal(packageSelection()?.checked, true);

    activities = [terminal];
    const activityStore = resourceIndexActivityStoreFor(runtime, undefined);
    const readsBeforeTerminal = catalogReads;
    await act(async () => activityStore.refresh());
    await act(async () => finishReviewRead());
    assert.ok(
      catalogReads > readsBeforeTerminal,
      "A first-seen terminal task must trigger catalog readback",
    );
    assert.match(doc.body.textContent ?? "", /结构判断任务已结束/u);
    assert.equal(complete(), false);
    assert.equal(packageSelection()?.checked, true);

    // The shared catalog changes even when no live-to-terminal poll is seen.
    current = catalog([resource(1, 5, "published.txt")], 2);
    await act(async () => {
      await localResourceCatalogStoreFor(runtime).refresh();
    });
    assert.equal(complete(), true);
    assert.match(row()?.textContent ?? "", /published.txt/u);

    current = { ...catalog([], 3), credential_read_pending: true };
    await act(async () => {
      await localResourceCatalogStoreFor(runtime).refresh();
    });
    assert.equal(button(doc, "结构判断").disabled, true);
    current = catalog([resource(1, 5, "published.txt")], 4);
    await act(async () => {
      await localResourceCatalogStoreFor(runtime).refresh();
    });
    assert.equal(packageSelection()?.checked, true);
    await click(button(doc, "结构判断"));
    assert.equal(
      doc.querySelector('[aria-labelledby="resource-global-scope-title"]'),
      null,
    );
    await click(button(doc, "是的，重新索引"));
    assert.deepEqual(indexRequests[0]?.selections, [
      { entry_id: "entry-1", expected_revision: 4, target_item_ids: [] },
    ]);

    activities = [
      {
        ...terminal,
        batch: { ...terminal.batch, status: "failed" },
        progress: {
          ...terminal.progress,
          status: "failed",
          failed_count: 1,
          last_feedback_code: "llm.workbench.request_invalid",
        },
      },
    ];
    await act(async () => activityStore.refresh());
    const status =
      doc.querySelector(".resource-manager__workflow [role='status']")
        ?.textContent ?? "";
    assert.match(status, /任务失败：无法确认工作台处理结果/u);
    assert.doesNotMatch(status, /未接纳|等待处理/u);
    assert.equal(complete(), true);

    await click(button(doc, "调整 Package 1 的资源结构"));
    assert.equal(button(doc, "确定").disabled, true);
    await click(button(doc, "关闭资源结构"));

    canReadStructure = true;
    await click(button(doc, "调整 Package 1 的资源结构"));
    const selectedItem = doc.querySelector<HTMLInputElement>(
      '[aria-label="完整资源目录"] input',
    );
    assert.ok(selectedItem?.checked);
    await click(selectedItem);
    await click(button(doc, "确定"));
    await click(button(doc, "确认保存"));
    assert.equal(row()?.getAttribute("data-resource-item-count"), "0");
    assert.equal(complete(), false);
    assert.match(doc.body.textContent ?? "", /结构判断未完成/u);
  });
});
