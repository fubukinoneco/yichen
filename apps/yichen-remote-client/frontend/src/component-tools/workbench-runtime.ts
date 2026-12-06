import type { componentLlmWorkbenchRuntime as Original } from "../../../../yichen-desktop-ui/src/platform/component-llm-workbench-runtime.js";
import { componentToolDispatcher, requireToolCallback } from "./dispatcher.js";
export type * from "../../../../yichen-desktop-ui/src/platform/component-llm-workbench-runtime.js";

export const componentLlmWorkbenchRuntime: typeof Original = Object.freeze<typeof Original>({
  taskSubmit(scope, request) {
    const port = componentToolDispatcher();
    port.authorize(scope, "yichen.workbench.task_submit");
    return port.settle(requireToolCallback(port.providers.workbench.taskSubmit)(port.scope, request));
  },
  taskGet(scope, request) {
    const port = componentToolDispatcher();
    port.authorize(scope, "yichen.workbench.task_get");
    return port.settle(requireToolCallback(port.providers.workbench.taskGet)(port.scope, request));
  },
  taskList(scope, filters = {}) {
    const port = componentToolDispatcher();
    port.authorize(scope, "yichen.workbench.task_list");
    return port.settle(requireToolCallback(port.providers.workbench.taskList)(port.scope, { ...filters, limit: filters.limit ?? 25 }));
  },
  taskCancel(scope, request) {
    const port = componentToolDispatcher();
    port.authorize(scope, "yichen.workbench.task_cancel");
    return port.settle(requireToolCallback(port.providers.workbench.taskCancel)(port.scope, request));
  },
  terminalReportPull(scope, request = {}) {
    const port = componentToolDispatcher();
    port.authorize(scope, "yichen.workbench.task_terminal_report_pull");
    return port.settle(requireToolCallback(port.providers.workbench.terminalReportPull)(port.scope, request));
  },
  terminalReportAck(scope, request) {
    const port = componentToolDispatcher();
    port.authorize(scope, "yichen.workbench.task_terminal_report_ack");
    return port.settle(requireToolCallback(port.providers.workbench.terminalReportAck)(port.scope, request));
  },
});
