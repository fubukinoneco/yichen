import type {
  CommandEnvelope,
  CommandResponseEnvelope,
} from "../../../../.tmp/yichen-contracts/index.js";
import {
  createCommand,
  normalizeInvokeError,
  unwrapResponse,
} from "./ipc-client.js";
import type {
  ComponentWorkbenchPrivateToolsRegistration,
  NativeModulePrivateToolLoanCapture,
  PrivateToolCompositionPorts,
} from "./private-tool-composition-runtime.js";
import {
  PRIVATE_TOOL_CALL_EVENT,
  type PrivateToolHostDiagnostic,
  type PrivateToolJson,
  type PrivateToolResultReceipt,
} from "./private-tool-host-runtime.js";
import { createPrivateToolOwner } from "./private-tool-owner-runtime.js";
import { privateToolResourcePath } from "./private-tool-resource-path.js";
import type { PrivateToolWorkerAsset } from "./private-tool-worker-contract.js";
import {
  createPrivateToolWorkerHandler,
  type PrivateToolWorkerExecutionPorts,
} from "./private-tool-worker-runtime.js";

export const PRIVATE_TOOL_LOAN_CHANGED_EVENT =
  "yichen://private-tool-loan-state-changed";

export type PrivateToolDesktopBridge = Readonly<{
  listen: (
    event: string,
    listener: (payload: unknown) => Promise<void>,
  ) => Promise<() => void>;
  command: <T>(
    tauriCommand: string,
    protocolCommand: string,
    payload: unknown,
  ) => Promise<T>;
  invokeEnvelope: <T>(
    tauriCommand: string,
    request: CommandEnvelope<unknown>,
  ) => Promise<CommandResponseEnvelope<T>>;
  onDiagnostic?: (diagnostic: PrivateToolHostDiagnostic) => void;
}>;

/** Scope is sent only to prepare/submit; native reconstructs every authority. */
export function createPrivateToolDesktopPorts(
  bridge: PrivateToolDesktopBridge,
  options: Readonly<{
    createWorker?: PrivateToolWorkerExecutionPorts["createWorker"];
  }> = {},
): PrivateToolCompositionPorts {
  const createWorker = options.createWorker;
  const resource: PrivateToolWorkerExecutionPorts["resource"] = (
    call,
    request,
  ) =>
    bridge.command<PrivateToolJson>(
      "private_tool_host_resource",
      "llm.workbench.private_tools.resource",
      {
        contract_version: 1,
        call,
        ...request,
      },
    );
  const measured = (request: unknown) =>
    bridge.command<unknown>(
      "private_tool_host_measurement",
      "llm.workbench.private_tools.measurement",
      {
        contract_version: 1,
        request,
      },
    );
  const measurement: PrivateToolWorkerExecutionPorts["measurement"] = {
    begin: (call) => measured({ operation: "begin", call }),
    complete: (call, outcome) =>
      measured({ operation: "complete", call, outcome }),
    reconcile: (call) => measured({ operation: "reconcile", call }),
  };
  return {
    owner: (loanId, resources) =>
      createPrivateToolOwner(loanId, resources, {
        command: bridge.command,
        listen: (listener) =>
          bridge.listen(PRIVATE_TOOL_LOAN_CHANGED_EVENT, async (payload) => {
            if (
              payload !== null &&
              typeof payload === "object" &&
              !Array.isArray(payload) &&
              Object.keys(payload).length === 1 &&
              typeof (payload as { loan_id?: unknown }).loan_id === "string"
            )
              await listener((payload as { loan_id: string }).loan_id);
          }),
      }),
    ...(createWorker === undefined
      ? {}
      : {
          worker: {
            module: (loanId: string) =>
              bridge.command<PrivateToolWorkerAsset>(
                "private_tool_host_worker_module",
                "llm.workbench.private_tools.worker_module",
                { contract_version: 1, loan_id: loanId },
              ),
            createHandler: (
              binding,
              asset,
              resources,
              documents,
              nativeResources,
            ) => {
              const roots = new Map(
                nativeResources.map((item) => [item.resource_ref, item]),
              );
              const scopedResource: PrivateToolWorkerExecutionPorts["resource"] =
                async (call, request) => {
                  const root = roots.get(request.resource_ref);
                  if (root === undefined)
                    throw new Error(
                      "llm.workbench.private_tool.resource_path_invalid",
                    );
                  return resource(call, {
                    ...request,
                    relative_path: privateToolResourcePath(
                      root,
                      request.relative_path,
                      request.operation,
                    ),
                  });
                };
              return createPrivateToolWorkerHandler(binding, asset, resources, {
                createWorker,
                measurement,
                resource: scopedResource,
                document: async (call, request) => {
                  const document = documents.find(
                    (item) => item.resource_ref === request.resource_ref,
                  );
                  if (document === undefined)
                    throw new Error(
                      "private_tool_worker.document_owner_required",
                    );
                  const jsonObject = (
                    value: PrivateToolJson,
                  ): Readonly<{ [key: string]: PrivateToolJson }> => {
                    if (
                      value === null ||
                      typeof value !== "object" ||
                      Array.isArray(value)
                    )
                      throw new Error(
                        "private_tool_worker.invalid_resource_result",
                      );
                    return value as Readonly<{
                      [key: string]: PrivateToolJson;
                    }>;
                  };
                  const invoke = (
                    operation: "read" | "list" | "atomic_replace",
                    path: string,
                    bytes?: readonly number[],
                  ) =>
                    scopedResource(call, {
                      operation,
                      resource_ref: request.resource_ref,
                      relative_path: path,
                      ...(bytes === undefined ? {} : { bytes }),
                    }).then(jsonObject);
                  return document.operate(
                    {
                      read: async (path) => {
                        const value = (await invoke("read", path)).bytes;
                        if (value === null) return null;
                        if (
                          !Array.isArray(value) ||
                          value.length > 240 * 1024 ||
                          !value.every(
                            (byte) =>
                              typeof byte === "number" &&
                              Number.isInteger(byte) &&
                              byte >= 0 &&
                              byte <= 255,
                          )
                        )
                          throw new Error(
                            "private_tool_worker.invalid_resource_result",
                          );
                        return Uint8Array.from(value as number[]);
                      },
                      list: async (path) => {
                        const value = (await invoke("list", path)).entries;
                        if (!Array.isArray(value) || value.length > 512)
                          throw new Error(
                            "private_tool_worker.invalid_resource_result",
                          );
                        return value.map((entry) => {
                          const item = jsonObject(entry);
                          if (
                            typeof item.name !== "string" ||
                            (item.kind !== "file" &&
                              item.kind !== "directory") ||
                            !(
                              item.size_bytes === null ||
                              (typeof item.size_bytes === "number" &&
                                Number.isSafeInteger(item.size_bytes) &&
                                item.size_bytes >= 0)
                            )
                          )
                            throw new Error(
                              "private_tool_worker.invalid_resource_result",
                            );
                          return {
                            name: item.name,
                            kind: item.kind,
                            size_bytes: item.size_bytes,
                          };
                        });
                      },
                      atomicReplace: async (path, bytes) => {
                        if (
                          (await invoke("atomic_replace", path, bytes))
                            .applied !== true
                        )
                          throw new Error(
                            "private_tool_worker.resource_write_unconfirmed",
                          );
                      },
                    },
                    request,
                  );
                },
              });
            },
          },
          moduleReadonly: {
            captureLoan: (loanId: string) =>
              bridge.command<NativeModulePrivateToolLoanCapture>(
                "private_tool_host_module_readonly_execution",
                "llm.workbench.private_tools.module_readonly_execution",
                { contract_version: 1, loan_id: loanId },
              ),
            execution: {
              createWorker,
              measurement,
              readonlyInput: (call, request) =>
                bridge.command<PrivateToolJson>(
                  "private_tool_host_resource",
                  "llm.workbench.private_tools.resource",
                  { contract_version: 1, call, ...request },
                ),
              resource: async () => {
                throw new Error("private_tool_worker.readonly_input_required");
              },
              document: async () => {
                throw new Error("private_tool_worker.readonly_input_required");
              },
            },
          },
        }),
    host: {
      listenCalls: (listener) =>
        bridge.listen(PRIVATE_TOOL_CALL_EVENT, listener),
      listenLoanChanges: (listener) =>
        bridge.listen(PRIVATE_TOOL_LOAN_CHANGED_EVENT, async (payload) => {
          if (
            payload === null ||
            typeof payload !== "object" ||
            Array.isArray(payload)
          )
            return;
          const value = payload as Record<string, unknown>;
          if (
            Object.keys(value).length !== 1 ||
            typeof value.loan_id !== "string"
          )
            return;
          await listener(value.loan_id);
        }),
      claimCall: (call) =>
        bridge.command(
          "private_tool_host_claim",
          "llm.workbench.private_tools.claim",
          { contract_version: 1, call },
        ),
      readLoanStatus: (_scope, loanId) =>
        bridge.command(
          "private_tool_host_status",
          "llm.workbench.private_tools.status",
          { contract_version: 1, loan_id: loanId },
        ),
      submitResult: (_scope, submission) =>
        bridge.command<PrivateToolResultReceipt>(
          "private_tool_host_result",
          "llm.workbench.private_tools.result",
          { contract_version: 1, submission },
        ),
      ...(bridge.onDiagnostic === undefined
        ? {}
        : { onDiagnostic: bridge.onDiagnostic }),
    },
    createPreparation: (scope, request) => {
      // Keep this exact command ID even if the prepare response is lost.
      const command = createCommand(
        "component.llm_workbench.private_tools.prepare",
        {
          contract_version: 1,
          component_id: scope.componentId,
          instance_id: scope.instanceId,
          ...request,
        },
      );
      let result: Promise<ComponentWorkbenchPrivateToolsRegistration> | null =
        null;
      return {
        run: () => {
          result ??= bridge
            .invokeEnvelope<ComponentWorkbenchPrivateToolsRegistration>(
              "component_llm_workbench_private_tools_prepare",
              command,
            )
            .then((response) => unwrapResponse(response, command.command_id))
            .catch((error: unknown) => {
              throw normalizeInvokeError(error, command.trace.trace_id);
            });
          return result;
        },
        recover: async () => {
          const response = await bridge.command<unknown>(
            "private_tool_host_prepare_recover",
            "llm.workbench.private_tools.prepare_recover",
            {
              contract_version: 1,
              component_id: scope.componentId,
              instance_id: scope.instanceId,
              prepare_command_id: command.command_id,
            },
          );
          if (
            response === null ||
            typeof response !== "object" ||
            Array.isArray(response)
          )
            throw new Error(
              "llm.workbench.private_tool.invalid_prepare_receipt",
            );
          const value = response as Record<string, unknown>;
          if (value.state === "absent" && Object.keys(value).length === 1)
            return null;
          if (
            value.state !== "prepared" ||
            Object.keys(value).length !== 2 ||
            !Object.hasOwn(value, "registration")
          )
            throw new Error(
              "llm.workbench.private_tool.invalid_prepare_receipt",
            );
          // Full registration and lifecycle are checked by the original host runtime.
          return value.registration as ComponentWorkbenchPrivateToolsRegistration;
        },
      };
    },
    submit: (scope, loanId, request) =>
      bridge.command(
        "component_llm_workbench_private_task_submit",
        "component.llm_workbench.private_tools.task_submit",
        {
          contract_version: 1,
          component_id: scope.componentId,
          instance_id: scope.instanceId,
          loan_id: loanId,
          request,
        },
      ),
    releaseUnused: (_scope, loanId) =>
      bridge.command(
        "private_tool_host_release_unused",
        "llm.workbench.private_tools.release_unused",
        { contract_version: 1, loan_id: loanId },
      ),
  };
}
