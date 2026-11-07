import type { ComponentAuthorRuntimePort } from "./component-authoring-api.js";
import type { ComponentLlmWorkbenchHandle } from "../platform/component-llm-workbench-runtime.js";
import {
  assertComponentStandardToolFeature,
  requireComponentStandardToolAuthorization,
} from "./component-standard-tool-authority.js";
import { localComponentBundleTools } from "./component-local-bundle-contract.js";
import { ensureLocalComponentDocuments } from "./component-local-bundle-user-data.js";

export type * from "./component-standard-tools/llm-workbench.js";

/** Standard facade over the captured broker, not an independent AI entry. */
export function requireStandardLlmWorkbenchTool(runtime: ComponentAuthorRuntimePort): ComponentLlmWorkbenchHandle {
  const tool = localComponentBundleTools(runtime).workbench;
  const authorization = requireComponentStandardToolAuthorization(runtime, "yichen.workbench", [
    "llm.task.cancel", "llm.task.get", "llm.task.list", "llm.task.submit",
    "llm.task.terminal_report.ack", "llm.task.terminal_report.pull",
  ]);
  return Object.freeze({
    ...(tool.privateTools === undefined ? {} : {
      privateTools: Object.freeze({
        prepare: async (request: Parameters<NonNullable<ComponentLlmWorkbenchHandle["privateTools"]>["prepare"]>[0]) => {
          assertComponentStandardToolFeature(authorization, "llm.task.submit");
          if (Object.hasOwn(request, "handlers") || typeof request.module_ref !== "string")
            throw new Error("component.local_bundle.installed_worker_required");
          await ensureLocalComponentDocuments(runtime, request.document_resources?.map(value => value.namespace) ?? []);
          return tool.privateTools!.prepare(request);
        },
        // U51: only the original receipt before any AI submission, within the
        // same native-proven running session. The broker enforces this boundary.
        recoverPrepare: (key: string) => {
          assertComponentStandardToolFeature(authorization, "llm.task.submit");
          return tool.privateTools!.recoverPrepare(key);
        },
        releaseUnused: (key: string) => {
          assertComponentStandardToolFeature(authorization, "llm.task.submit");
          return tool.privateTools!.releaseUnused(key);
        },
      }),
    }),
    taskSubmit: request => { assertComponentStandardToolFeature(authorization, "llm.task.submit"); return tool.taskSubmit(request); },
    taskGet: request => { assertComponentStandardToolFeature(authorization, "llm.task.get"); return tool.taskGet(request); },
    taskList: request => { assertComponentStandardToolFeature(authorization, "llm.task.list"); return tool.taskList(request); },
    taskCancel: request => { assertComponentStandardToolFeature(authorization, "llm.task.cancel"); return tool.taskCancel(request); },
    terminalReportPull: request => { assertComponentStandardToolFeature(authorization, "llm.task.terminal_report.pull"); return tool.terminalReportPull(request); },
    terminalReportAck: request => { assertComponentStandardToolFeature(authorization, "llm.task.terminal_report.ack"); return tool.terminalReportAck(request); },
    ...(tool.subscribeReadiness === undefined ? {} : {
      subscribeReadiness: (listener: Parameters<NonNullable<ComponentLlmWorkbenchHandle["subscribeReadiness"]>>[0]) => {
        assertComponentStandardToolFeature(authorization, "llm.task.list");
        return tool.subscribeReadiness!(listener);
      },
    }),
  });
}
