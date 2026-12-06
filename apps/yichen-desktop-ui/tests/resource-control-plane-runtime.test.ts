import assert from "node:assert/strict";
import test from "node:test";

import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";

import type {
  ResourceControlPlaneDetail,
  ResourceControlPlaneListRequest,
  ResourceControlPlanePage,
  ResourceControlPlaneTaskListRequest,
  ResourceControlPlaneTaskPage,
} from "../../../.tmp/yichen-contracts/index.js";
import {
  RESOURCE_MANAGER_CONTROL_PLANE_OPERATION_IDS,
  resourceManagerRuntime,
} from "../src/platform/resource-manager-runtime.js";

test("control-plane runtime uses the frozen list, detail, and task-list commands", async () => {
  assert.deepEqual(RESOURCE_MANAGER_CONTROL_PLANE_OPERATION_IDS, {
    list: "resource.manager_control_plane_list",
    detail: "resource.manager_control_plane_detail",
    taskList: "resource.manager_control_plane_task_list",
  });

  const previousWindow = globalThis.window;
  Object.defineProperty(globalThis, "window", {
    value: globalThis,
    configurable: true,
  });
  const seen: Array<
    Readonly<{ command: string; operation: string; payload: unknown }>
  > = [];
  const summary = {
    owner_id: "owner-a",
    resource_id: 41,
    projection_revision: 7,
  } as ResourceControlPlaneDetail["summary"];
  const page = {
    entries: [summary],
    next_cursor: null,
  } as ResourceControlPlanePage;
  const detail = {
    summary,
    rollup: {} as ResourceControlPlaneDetail["rollup"],
    tasks: [],
  } satisfies ResourceControlPlaneDetail;
  const taskPage = {
    entries: [],
    next_cursor: null,
  } as ResourceControlPlaneTaskPage;

  mockIPC((command, input) => {
    const envelope = (input as { request: Record<string, unknown> }).request;
    seen.push({
      command,
      operation: String(envelope.command),
      payload: envelope.payload,
    });
    const data =
      command === "resource_manager_control_plane_list"
        ? page
        : command === "resource_manager_control_plane_detail"
          ? detail
          : taskPage;
    return {
      protocol_version: envelope.protocol_version,
      trace: envelope.trace,
      command_id: envelope.command_id,
      outcome: { status: "succeeded", data },
    };
  });

  const listRequest: ResourceControlPlaneListRequest = {
    owner_id: "owner-a",
    filter: {
      resource_id: null,
      complete: false,
      action_required: null,
      review_states: [],
      review_slots: [],
      task_states: [],
      task_stages: [],
      page_size: 50,
      before: null,
    },
  };
  const detailRequest = { owner_id: "owner-a", resource_id: 41 } as const;
  const taskRequest: ResourceControlPlaneTaskListRequest = {
    owner_id: "owner-a",
    resource_id: null,
    states: ["running"],
    stages: ["stage3"],
    attention: [],
    page_size: 50,
    before: null,
  };

  try {
    assert.equal(
      (await resourceManagerRuntime.listControlPlane(listRequest)).entries[0]
        ?.resource_id,
      41,
    );
    assert.equal(
      (await resourceManagerRuntime.loadControlPlaneDetail(detailRequest))
        ?.summary.resource_id,
      41,
    );
    assert.equal(
      (await resourceManagerRuntime.listControlPlaneTasks(taskRequest)).entries
        .length,
      0,
    );
    assert.deepEqual(seen, [
      {
        command: "resource_manager_control_plane_list",
        operation: RESOURCE_MANAGER_CONTROL_PLANE_OPERATION_IDS.list,
        payload: listRequest,
      },
      {
        command: "resource_manager_control_plane_detail",
        operation: RESOURCE_MANAGER_CONTROL_PLANE_OPERATION_IDS.detail,
        payload: detailRequest,
      },
      {
        command: "resource_manager_control_plane_task_list",
        operation: RESOURCE_MANAGER_CONTROL_PLANE_OPERATION_IDS.taskList,
        payload: taskRequest,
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
