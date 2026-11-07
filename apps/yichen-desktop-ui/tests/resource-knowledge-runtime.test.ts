import assert from "node:assert/strict";
import test from "node:test";

import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";

import { resourceKnowledgeBatchStartNotice } from "../src/components/resources/resource-knowledge-page.js";
import { resourceKnowledgeSliceRequestIsCurrent } from "../src/components/resources/resource-knowledge-slice-page.js";
import {
  RESOURCE_KNOWLEDGE_OPERATION_IDS,
  resourceManagerRuntime,
} from "../src/platform/resource-manager-runtime.js";

test("database admission reports queued work without claiming completion", () => {
  const notice = resourceKnowledgeBatchStartNotice("index", {
    batch_id: "stage3-batch-1",
    reindex: false,
    packages: [
      {
        selection: {
          source_kind: "local",
          entry_id: "entry-41",
          selected_item_ids: null,
        },
        queued_count: 1,
        targets: [
          {
            source_key: "local:entry-41:item-a",
            source_revision: "revision-1",
            identity: { source_kind: "local", item_id: "item-a" },
            file_name: "思想录.txt",
            disposition: "queued",
            reason_code: null,
          },
          {
            source_key: "local:entry-41:item-b",
            source_revision: "revision-1",
            identity: { source_kind: "local", item_id: "item-b" },
            file_name: "旧条目.txt",
            disposition: "skipped_completed",
            reason_code: "legacy-completed-projection",
          },
          {
            source_key: "local:entry-41:item-c",
            source_revision: "revision-1",
            identity: { source_kind: "local", item_id: "item-c" },
            file_name: "旧条目.bin",
            disposition: "skipped_unsupported_format",
            reason_code: "legacy-unsupported-projection",
          },
        ],
      },
    ],
  });

  assert.match(notice, /数据库索引已受理/);
  assert.match(notice, /已进入任务队列/);
  assert.match(notice, /stage3-batch-1/);
  assert.doesNotMatch(notice, /索引已完成|执行完成/);
  assert.doesNotMatch(notice, /跳过|不支持|重新索引/);
});

test("resource runtime no longer exposes the retired Stage 3 session path", () => {
  for (const retiredMethod of [
    "startStage3",
    "loadStage3Settings",
    "loadStage3Targets",
    "loadStage3Status",
    "cancelStage3",
    "loadStage3ReviewDetail",
    "queryStage3Test",
    "loadStage3OcrCapabilities",
  ]) {
    assert.equal(retiredMethod in resourceManagerRuntime, false);
  }
});

test("late database slice responses are rejected after target or revision changes", () => {
  assert.equal(
    resourceKnowledgeSliceRequestIsCurrent(
      3,
      3,
      '[41,"item-a"]',
      '[41,"item-a"]',
    ),
    true,
  );
  assert.equal(
    resourceKnowledgeSliceRequestIsCurrent(
      2,
      3,
      '[41,"item-a"]',
      '[41,"item-a"]',
    ),
    false,
  );
  assert.equal(
    resourceKnowledgeSliceRequestIsCurrent(
      3,
      3,
      '[41,"item-a"]',
      '[41,"item-b"]',
    ),
    false,
  );
});

test("knowledge runtime uses one formal operation for each public action", async () => {
  const previousWindow = globalThis.window;
  Object.defineProperty(globalThis, "window", {
    value: globalThis,
    configurable: true,
  });
  const seen: Array<
    Readonly<{ command: string; operation: string; payload: unknown }>
  > = [];
  mockIPC((command, input) => {
    const request = (input as { request: Record<string, unknown> }).request;
    seen.push({
      command,
      operation: String(request.command),
      payload: request.payload,
    });
    return {
      protocol_version: request.protocol_version,
      trace: request.trace,
      command_id: request.command_id,
      outcome: { status: "succeeded", data: {} },
    };
  });

  try {
    await resourceManagerRuntime.listKnowledgeEntries({
      workspace_id: "workspace-main",
      source_key: null,
      resource_id: null,
      offset: 0,
      limit: 100,
    });
    await resourceManagerRuntime.searchKnowledge({
      workspace_id: "workspace-main",
      source_key: null,
      resource_id: 41,
      query: "责任",
      mode: "hybrid",
      weights: { direct: 400, semantic: 300, vector: 300 },
      limit: 20,
    });
    await resourceManagerRuntime.startStage3KnowledgeBatch({
      selections: [
        {
          source_kind: "local",
          entry_id: "entry-41",
          selected_item_ids: null,
        },
      ],
      reindex: true,
    });
    await resourceManagerRuntime.loadStage3SliceClassificationCatalog();
    await resourceManagerRuntime.loadStage3SliceClassificationCanvas("novel");
    await resourceManagerRuntime.startStage3SliceClassificationDesign({
      request_id: "design-1",
      classification_name: "访谈记录",
      purpose: "按说话人和主题切片",
      requested_at_unix_ms: 1,
    });
    await resourceManagerRuntime.loadStage3SliceClassificationDesignStatus(
      "design-1",
    );
    await resourceManagerRuntime.deleteStage3SliceClassification({
      classification_id: "interview",
    });

    assert.deepEqual(seen, [
      {
        command: "resource_manager_knowledge_entries_list",
        operation: RESOURCE_KNOWLEDGE_OPERATION_IDS.entriesList,
        payload: {
          workspace_id: "workspace-main",
          source_key: null,
          resource_id: null,
          offset: 0,
          limit: 100,
        },
      },
      {
        command: "resource_manager_knowledge_search",
        operation: RESOURCE_KNOWLEDGE_OPERATION_IDS.search,
        payload: {
          workspace_id: "workspace-main",
          source_key: null,
          resource_id: 41,
          query: "责任",
          mode: "hybrid",
          weights: { direct: 400, semantic: 300, vector: 300 },
          limit: 20,
        },
      },
      {
        command: "resource_manager_stage3_knowledge_batch_start",
        operation: RESOURCE_KNOWLEDGE_OPERATION_IDS.knowledgeBatchStart,
        payload: {
          selections: [
            {
              source_kind: "local",
              entry_id: "entry-41",
              selected_item_ids: null,
            },
          ],
          reindex: true,
        },
      },
      {
        command: "resource_manager_stage3_classification_list",
        operation: RESOURCE_KNOWLEDGE_OPERATION_IDS.sliceClassificationList,
        payload: {},
      },
      {
        command: "resource_manager_stage3_classification_canvas",
        operation: RESOURCE_KNOWLEDGE_OPERATION_IDS.sliceClassificationCanvas,
        payload: { classification_id: "novel" },
      },
      {
        command: "resource_manager_stage3_classification_design_start",
        operation:
          RESOURCE_KNOWLEDGE_OPERATION_IDS.sliceClassificationDesignStart,
        payload: {
          request_id: "design-1",
          classification_name: "访谈记录",
          purpose: "按说话人和主题切片",
          requested_at_unix_ms: 1,
        },
      },
      {
        command: "resource_manager_stage3_classification_design_status",
        operation:
          RESOURCE_KNOWLEDGE_OPERATION_IDS.sliceClassificationDesignStatus,
        payload: { request_id: "design-1" },
      },
      {
        command: "resource_manager_stage3_classification_delete",
        operation: RESOURCE_KNOWLEDGE_OPERATION_IDS.sliceClassificationDelete,
        payload: { classification_id: "interview" },
      },
    ]);
  } finally {
    clearMocks();
    if (previousWindow === undefined) {
      Reflect.deleteProperty(globalThis, "window");
    } else {
      Object.defineProperty(globalThis, "window", {
        value: previousWindow,
        configurable: true,
      });
    }
  }
});
