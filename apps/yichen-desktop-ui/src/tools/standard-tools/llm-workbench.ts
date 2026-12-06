import {
  type ComponentLlmWorkbenchHandle,
  componentLlmWorkbenchRuntime,
} from "../../platform/component-llm-workbench-runtime.js";
import type { StandardLlmWorkbenchTool } from "./types.js";

const privateToolsForScope = componentLlmWorkbenchRuntime.privateTools;

export const standardLlmWorkbenchTool: StandardLlmWorkbenchTool = Object.freeze(
  {
    kind: "llm_workbench",
    packageId: "yichen.workbench",
    toolIds: Object.freeze([
      "yichen.workbench.task_cancel",
      "yichen.workbench.task_get",
      "yichen.workbench.task_list",
      "yichen.workbench.task_submit",
      "yichen.workbench.task_terminal_report_ack",
      "yichen.workbench.task_terminal_report_pull",
    ]),
    version: "0.2.0",
    featureSlices: Object.freeze([
      "llm.task.cancel",
      "llm.task.get",
      "llm.task.list",
      "llm.task.submit",
      "llm.task.terminal_report.ack",
      "llm.task.terminal_report.pull",
    ]),
    forScope: (scope): ComponentLlmWorkbenchHandle =>
      Object.freeze({
        ...(scope.sourcePersonId === undefined &&
        privateToolsForScope !== undefined
          ? {
              privateTools: privateToolsForScope(scope),
            }
          : {}),
        ...(componentLlmWorkbenchRuntime.subscribeReadiness === undefined
          ? {}
          : {
              subscribeReadiness: (
                listener: Parameters<
                  NonNullable<ComponentLlmWorkbenchHandle["subscribeReadiness"]>
                >[0],
              ) =>
                componentLlmWorkbenchRuntime.subscribeReadiness!(
                  scope,
                  listener,
                ),
            }),
        taskSubmit: (request) =>
          componentLlmWorkbenchRuntime.taskSubmit(scope, request),
        taskGet: (request) =>
          componentLlmWorkbenchRuntime.taskGet(scope, request),
        taskList: (filters) =>
          componentLlmWorkbenchRuntime.taskList(scope, filters),
        taskCancel: (request) =>
          componentLlmWorkbenchRuntime.taskCancel(scope, request),
        terminalReportPull: (request) =>
          componentLlmWorkbenchRuntime.terminalReportPull(scope, request),
        terminalReportAck: (request) =>
          componentLlmWorkbenchRuntime.terminalReportAck(scope, request),
      }),
  },
);

export function requireStandardLlmWorkbenchTool(): StandardLlmWorkbenchTool {
  return standardLlmWorkbenchTool;
}

export type { StandardLlmWorkbenchTool } from "./types.js";
