import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type {
  ComponentCatalogSnapshot,
  ComponentContentDocument,
  ComponentContentPatchEnvelope,
  ComponentContentPatchRejectRequest,
  ComponentContentState,
  ComponentInstanceCommand,
  ComponentInstanceCommandAckResult,
  ComponentInstanceCommandPullResult,
  ComponentInstanceControlAction,
  ComponentInstanceControlResult,
  ComponentInstanceCreateResult,
  ComponentInstanceListResult,
  ComponentInstanceMetadataUpdateResult,
  ComponentViewBinding,
  InstanceRuntimeEntry,
  InstanceStatusDraft,
} from "../../../../.tmp/yichen-contracts/index.js";
import {
  diagnosticTraceId,
  notifyYichenDiagnostic,
  type YichenDiagnosticCode,
} from "../diagnostics/yichen-diagnostics.js";
import { DesktopRuntimeError, invokeDesktopCommand } from "./ipc-client.js";
import { remoteComponentRuntime } from "./remote-component-runtime.js";

const COMPONENT_CONTENT_PATCH_EVENT = "component:content-patch";
const COMPONENT_INSTANCE_COMMAND_EVENT = "component:instance-command";

export type ComponentActivationProjection = Readonly<{
  catalog: ComponentCatalogSnapshot["catalog"];
  revision: number;
  components: ReadonlyArray<Readonly<{
    component_id: string;
    component_version: string;
    display_name: string;
    provider_id: string;
    trust_level: ComponentCatalogSnapshot["components"][number]["trust_level"];
    desired_enabled: boolean;
    effective_enabled: boolean;
    reason: string | null;
  }>>;
}>;

export const componentRuntime = {
  catalog(): Promise<ComponentCatalogSnapshot> {
    if (remoteComponentRuntime.active) return remoteComponentRuntime.catalog();
    return withRuntimeDiagnostics(
      "component.discovery_failed",
      invokeDesktopCommand("component_catalog", "component.catalog", {}),
    );
  },

  activation(): Promise<ComponentActivationProjection> {
    return invokeDesktopCommand("component_activation_list", "component.activation.list", {});
  },

  setActivation(
    snapshot: ComponentActivationProjection, componentId: string, enabled: boolean,
  ): Promise<ComponentActivationProjection> {
    return invokeDesktopCommand("component_activation_set", "component.activation.set", {
      catalog: snapshot.catalog,
      expected_revision: snapshot.revision,
      component_id: componentId,
      enabled,
    });
  },

  create(
    catalog: ComponentCatalogSnapshot["catalog"],
    componentId: string,
    createNew = false,
  ): Promise<ComponentInstanceCreateResult> {
    if (remoteComponentRuntime.active)
      return remoteComponentRuntime.create(catalog, componentId, createNew);
    return withRuntimeDiagnostics(
      "component.instance_create_failed",
      invokeDesktopCommand(
        "component_instance_create",
        "component.instance_create",
        { catalog, component_id: componentId },
      ),
      componentId,
    );
  },

  list(): Promise<ComponentInstanceListResult> {
    if (remoteComponentRuntime.active)
      return Promise.resolve(remoteComponentRuntime.list());
    return withRuntimeDiagnostics(
      "component.discovery_failed",
      invokeDesktopCommand(
        "component_instance_list",
        "component.instance_list",
        {},
      ),
    );
  },

  activateReserved(
    useId: string,
    viewId: string,
    logicalDesktopId: string,
    viewportStyleId: string,
  ): Promise<ComponentViewBinding> {
    return invokeDesktopCommand(
      "resource_manager_use_component_projection",
      "resource.manager_use_component_projection",
      {
        use_id: useId,
        view_id: viewId,
        logical_desktop_id: logicalDesktopId,
        viewport_style_id: viewportStyleId,
      },
    );
  },

  writeFile(
    request: Readonly<{
      target_reference_id: string;
      bytes: ReadonlyArray<number>;
      expected_extension: string;
    }>,
  ): Promise<void> {
    return withRuntimeDiagnostics(
      "component.author_operation_failed",
      invokeDesktopCommand(
        "resource_manager_local_source_write",
        "resource.manager_local_source_write",
        request,
      ).then(() => undefined),
    );
  },

  control(
    instanceId: string,
    expectedRevision: number,
    action: ComponentInstanceControlAction,
  ): Promise<ComponentInstanceControlResult> {
    if (remoteComponentRuntime.isRemoteInstance(instanceId)) {
      if (action !== "destroy")
        return Promise.reject(
          new DesktopRuntimeError(
            "remote.component_control_unsupported",
            "remote-component",
          ),
        );
      return remoteComponentRuntime
        .close(instanceId)
        .then((instance) => ({ instance, released_bindings: [] }));
    }
    return withRuntimeDiagnostics(
      "component.instance_control_failed",
      invokeDesktopCommand(
        "component_instance_control",
        "component.instance_control",
        {
          instance_id: instanceId,
          expected_revision: expectedRevision,
          action,
        },
      ),
      undefined,
      instanceId,
    );
  },

  updateMetadata(
    instanceId: string,
    expectedRevision: number,
    instanceLabel: string | null,
  ): Promise<ComponentInstanceMetadataUpdateResult> {
    if (remoteComponentRuntime.isRemoteInstance(instanceId))
      return Promise.reject(
        new DesktopRuntimeError(
          "remote.component_control_unsupported",
          "remote-component",
        ),
      );
    return withRuntimeDiagnostics(
      "component.instance_control_failed",
      invokeDesktopCommand(
        "component_instance_metadata_update",
        "component.instance_metadata_update",
        {
          instance_id: instanceId,
          expected_revision: expectedRevision,
          instance_label: instanceLabel,
        },
      ),
      undefined,
      instanceId,
    );
  },

  status(instanceId: string): Promise<InstanceRuntimeEntry> {
    if (remoteComponentRuntime.isRemoteInstance(instanceId))
      return remoteComponentRuntime.invokeInstance(
        instanceId,
        "component.instance_status_get",
        { instance_id: instanceId },
        "read_only",
      );
    return invokeDesktopCommand(
      "component_instance_status_get",
      "component.instance_status_get",
      { instance_id: instanceId },
    );
  },

  publishStatus(
    instanceId: string,
    expectedRuntimeRevision: number,
    status: InstanceStatusDraft,
  ): Promise<InstanceRuntimeEntry> {
    if (remoteComponentRuntime.isRemoteInstance(instanceId))
      return remoteComponentRuntime.invokeInstance(
        instanceId,
        "component.instance_status_publish",
        {
          instance_id: instanceId,
          expected_runtime_revision: expectedRuntimeRevision,
          status,
        },
        "mutation",
      );
    return invokeDesktopCommand(
      "component_instance_status_publish",
      "component.instance_status_publish",
      {
        instance_id: instanceId,
        expected_runtime_revision: expectedRuntimeRevision,
        status,
      },
    );
  },

  content(instanceId: string): Promise<ComponentContentState> {
    if (remoteComponentRuntime.isRemoteInstance(instanceId))
      return remoteComponentRuntime.invokeInstance(
        instanceId,
        "component.content_get",
        { contract_version: 1, instance_id: instanceId },
        "read_only",
      );
    return invokeDesktopCommand(
      "component_content_get",
      "component.content_get",
      { contract_version: 1, instance_id: instanceId },
    );
  },

  publishContent(
    componentId: string,
    instanceId: string,
    expectedRevision: number,
    document: ComponentContentDocument,
    appliedPatchIds: ReadonlyArray<string> = [],
  ): Promise<ComponentContentState> {
    if (remoteComponentRuntime.isRemoteInstance(instanceId))
      return remoteComponentRuntime.invokeInstance(
        instanceId,
        "component.content_publish",
        {
          contract_version: 1,
          component_id: componentId,
          instance_id: instanceId,
          expected_revision: expectedRevision,
          document,
          applied_patch_ids: [...appliedPatchIds],
        },
        "mutation",
      );
    return invokeDesktopCommand(
      "component_content_publish",
      "component.content_publish",
      {
        contract_version: 1,
        component_id: componentId,
        instance_id: instanceId,
        expected_revision: expectedRevision,
        document,
        applied_patch_ids: [...appliedPatchIds],
      },
    );
  },

  rejectContentPatch(
    componentId: string,
    instanceId: string,
    expectedRevision: number,
    patchId: string,
    cause: string,
  ): Promise<ComponentContentState> {
    if (remoteComponentRuntime.isRemoteInstance(instanceId))
      return remoteComponentRuntime.invokeInstance(
        instanceId,
        "component.content_patch_reject",
        {
          contract_version: 1,
          component_id: componentId,
          instance_id: instanceId,
          expected_revision: expectedRevision,
          patch_id: patchId,
          cause,
        },
        "mutation",
      );
    const payload: ComponentContentPatchRejectRequest = {
      contract_version: 1,
      component_id: componentId,
      instance_id: instanceId,
      expected_revision: expectedRevision,
      patch_id: patchId,
      cause,
    };
    return invokeDesktopCommand(
      "component_content_patch_reject",
      "component.content_patch_reject",
      payload,
    );
  },

  subscribeContentPatches(
    listener: (patch: ComponentContentPatchEnvelope) => void,
  ): Promise<UnlistenFn> {
    return listen<ComponentContentPatchEnvelope>(
      COMPONENT_CONTENT_PATCH_EVENT,
      (event) => listener(event.payload),
    );
  },

  pullCommands(
    instanceId: string,
    limit = 32,
  ): Promise<ComponentInstanceCommandPullResult> {
    if (remoteComponentRuntime.isRemoteInstance(instanceId))
      return remoteComponentRuntime.invokeInstance(
        instanceId,
        "component.instance_command_pull",
        { contract_version: 1, instance_id: instanceId, limit },
        "read_only",
      );
    // Commands are redelivered until terminal acknowledgement. Their
    // expected_revision records admission and may be older than live status.
    return invokeDesktopCommand(
      "component_instance_command_pull",
      "component.instance_command_pull",
      { contract_version: 1, instance_id: instanceId, limit },
    );
  },

  acknowledgeCommand(
    instanceId: string,
    commandId: string,
  ): Promise<ComponentInstanceCommandAckResult> {
    if (remoteComponentRuntime.isRemoteInstance(instanceId))
      return remoteComponentRuntime.invokeInstance(
        instanceId,
        "component.instance_command_ack",
        { contract_version: 1, instance_id: instanceId, command_id: commandId },
        "mutation",
      );
    // Ack means terminal consumption (successful or permanently failed), not
    // merely that execution was attempted.
    return invokeDesktopCommand(
      "component_instance_command_ack",
      "component.instance_command_ack",
      {
        contract_version: 1,
        instance_id: instanceId,
        command_id: commandId,
      },
    );
  },

  subscribeCommands(
    listener: (command: ComponentInstanceCommand) => void,
  ): Promise<UnlistenFn> {
    return listen<ComponentInstanceCommand>(
      COMPONENT_INSTANCE_COMMAND_EVENT,
      (event) => listener(event.payload),
    );
  },

  activate(
    instanceId: string,
    expectedRevision: number,
    viewId: string,
    logicalDesktopId: string,
    viewportStyleId: string,
  ): Promise<ComponentViewBinding> {
    if (remoteComponentRuntime.isRemoteInstance(instanceId))
      return remoteComponentRuntime.activate(
        instanceId,
        expectedRevision,
        viewId,
        logicalDesktopId,
        viewportStyleId,
      );
    return withRuntimeDiagnostics(
      "component.projection_bind_failed",
      invokeDesktopCommand(
        "component_view_activate",
        "component.view_activate",
        {
          instance_id: instanceId,
          view_id: viewId,
          logical_desktop_id: logicalDesktopId,
          viewport_style_id: viewportStyleId,
          expected_instance_revision: expectedRevision,
        },
      ),
      undefined,
      instanceId,
    );
  },

  release(
    bindingId: string,
    expectedRevision: number,
  ): Promise<ComponentViewBinding> {
    if (remoteComponentRuntime.isRemoteBinding(bindingId))
      return remoteComponentRuntime.release(bindingId, expectedRevision);
    return withRuntimeDiagnostics(
      "component.projection_release_failed",
      invokeDesktopCommand("component_view_release", "component.view_release", {
        binding_id: bindingId,
        expected_binding_revision: expectedRevision,
      }),
    );
  },
};

async function withRuntimeDiagnostics<T>(
  code: YichenDiagnosticCode,
  operation: Promise<T>,
  componentId?: string,
  instanceId?: string,
): Promise<T> {
  try {
    return await operation;
  } catch (error) {
    const traceId = diagnosticTraceId(error);
    notifyYichenDiagnostic({
      code,
      ...(componentId === undefined ? {} : { componentId }),
      ...(instanceId === undefined ? {} : { instanceId }),
      ...(traceId === undefined ? {} : { traceId }),
    });
    throw error;
  }
}
