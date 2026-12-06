import assert from "node:assert/strict";
import test from "node:test";

import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";

import type {
  ResourceManagerStage2ReviewCellSaveRequest,
  ResourceManagerStage2ReviewCellSaveResult,
  ResourceManagerStage2ReviewSheetApproveResult,
  ResourceManagerStage2ReviewSheetLoadResult,
} from "../../../.tmp/yichen-contracts/index.js";
import {
  RESOURCE_MANAGER_STAGE2_OPERATION_IDS,
  resourceManagerRuntime,
} from "../src/platform/resource-manager-runtime.js";

test("Stage 2 sheet runtime uses only the dedicated typed commands", async () => {
  assert.equal(
    RESOURCE_MANAGER_STAGE2_OPERATION_IDS.reviewSheetLoad,
    "resource.manager_stage2_review_sheet_load",
  );
  assert.equal(
    RESOURCE_MANAGER_STAGE2_OPERATION_IDS.reviewCellSave,
    "resource.manager_stage2_review_cell_save",
  );
  assert.equal(
    RESOURCE_MANAGER_STAGE2_OPERATION_IDS.reviewSheetApprove,
    "resource.manager_stage2_review_sheet_approve",
  );

  const previousWindow = globalThis.window;
  Object.defineProperty(globalThis, "window", {
    value: globalThis,
    configurable: true,
  });
  const seen: Array<
    Readonly<{ command: string; operation: string; payload: unknown }>
  > = [];
  mockIPC((command, input) => {
    const envelope = (input as { request: Record<string, unknown> }).request;
    seen.push({
      command,
      operation: String(envelope.command),
      payload: envelope.payload,
    });
    const data =
      command === "resource_manager_stage2_review_sheet_load"
        ? ({
            rows: [],
            truncated: false,
          } as ResourceManagerStage2ReviewSheetLoadResult)
        : command === "resource_manager_stage2_review_cell_save"
          ? ({
              review: {},
              sources: [],
            } as unknown as ResourceManagerStage2ReviewCellSaveResult)
          : ({ rows: [] } as ResourceManagerStage2ReviewSheetApproveResult);
    return {
      protocol_version: envelope.protocol_version,
      trace: envelope.trace,
      command_id: envelope.command_id,
      outcome: { status: "succeeded", data },
    };
  });

  const request = {
    session_id: 41,
    field_id: "review",
    decision: {
      field_id: "review",
      decision: "replace",
      replacement_values: ["完整引用"],
      replacement_source_refs: [],
      reason: "",
    },
    replacement_sources: [
      { url: "https://example.com/review", title: "原始评论" },
    ],
  } as ResourceManagerStage2ReviewCellSaveRequest;

  try {
    await resourceManagerRuntime.loadStage2ReviewSheet();
    await resourceManagerRuntime.saveStage2ReviewCell(request);
    await resourceManagerRuntime.approveStage2ReviewSheet();

    assert.deepEqual(
      seen.map(({ command, operation }) => ({ command, operation })),
      [
        {
          command: "resource_manager_stage2_review_sheet_load",
          operation: "resource.manager_stage2_review_sheet_load",
        },
        {
          command: "resource_manager_stage2_review_cell_save",
          operation: "resource.manager_stage2_review_cell_save",
        },
        {
          command: "resource_manager_stage2_review_sheet_approve",
          operation: "resource.manager_stage2_review_sheet_approve",
        },
      ],
    );
    assert.deepEqual(seen[0]?.payload, {});
    assert.deepEqual(seen[1]?.payload, request);
    assert.deepEqual(seen[2]?.payload, {});
    const payload = seen[1]?.payload as Record<string, unknown>;
    assert.equal("expected_revision" in payload, false);
    assert.equal("claim" in payload, false);
    assert.equal("review_id" in payload, false);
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
