import type {
  ComponentContentDocument,
  ComponentContentPatchEnvelope,
  ComponentContentState,
  ComponentInstanceCommand,
  ComponentInstanceCommandAckResult,
  ComponentInstanceCommandPullResult,
  InstanceRuntimeEntry,
  InstanceStatusDraft,
  YichenDiagnosticCode,
} from "../../../../.tmp/yichen-contracts/index.js";
import type {
  ComponentAuthorRuntimePort,
  ComponentInstanceResource,
  ComponentInstanceResourceLease,
} from "./component-authoring-api.js";

export type ComponentAuthorRuntimeBackend = Readonly<{
  status: (instanceId: string) => Promise<InstanceRuntimeEntry>;
  publishStatus: (
    instanceId: string,
    expectedRuntimeRevision: number,
    status: InstanceStatusDraft,
  ) => Promise<InstanceRuntimeEntry>;
  content: (instanceId: string) => Promise<ComponentContentState>;
  publishContent: (
    componentId: string,
    instanceId: string,
    expectedRevision: number,
    document: ComponentContentDocument,
    appliedPatchIds: ReadonlyArray<string>,
  ) => Promise<ComponentContentState>;
  rejectContentPatch: (
    componentId: string,
    instanceId: string,
    expectedRevision: number,
    patchId: string,
    cause: string,
  ) => Promise<ComponentContentState>;
  pullCommands: (
    instanceId: string,
    limit: number,
  ) => Promise<ComponentInstanceCommandPullResult>;
  acknowledgeCommand: (
    instanceId: string,
    commandId: string,
  ) => Promise<ComponentInstanceCommandAckResult>;
  subscribeCommands: (
    listener: (command: ComponentInstanceCommand) => void,
  ) => Promise<() => void>;
  subscribeContentPatches: (
    listener: (patch: ComponentContentPatchEnvelope) => void,
  ) => Promise<() => void>;
  writeFile: ComponentAuthorRuntimePort["writeFile"];
}>;

export type ComponentAuthorRuntimeServices = Readonly<{
  registerProjectionHandoff: (
    componentId: string,
    instanceId: string,
    handler: Parameters<
      ComponentAuthorRuntimePort["registerProjectionHandoff"]
    >[0],
  ) => () => void;
  acquireInstanceResource: <T>(
    componentId: string,
    instanceId: string,
    resourceId: string,
    create: () => ComponentInstanceResource<T>,
  ) => ComponentInstanceResourceLease<T>;
  acquireInstanceService: <T>(
    componentId: string,
    instanceId: string,
    serviceId: string,
    create: () => ComponentInstanceResource<T>,
  ) => ComponentInstanceResourceLease<T>;
}>;

export type ComponentAuthorRuntimeDiagnosticInput = Readonly<{
  code: YichenDiagnosticCode;
  componentId?: string;
  instanceId?: string;
  causeCode?: string;
  traceId?: string;
}>;

export type ComponentAuthorRuntimeDiagnostics = Readonly<{
  diagnosticTraceId: (error: unknown) => string | undefined;
  notifyYichenDiagnostic: (
    input: ComponentAuthorRuntimeDiagnosticInput,
  ) => void;
  recordYichenDiagnostic: (
    input: ComponentAuthorRuntimeDiagnosticInput,
  ) => Promise<void>;
  recordYichenDiagnosticWithoutNotification: (
    input: ComponentAuthorRuntimeDiagnosticInput,
  ) => Promise<void>;
}>;

export type ComponentAuthorRuntimeDependencies = Readonly<{
  backend: ComponentAuthorRuntimeBackend;
  services: ComponentAuthorRuntimeServices;
  diagnostics: ComponentAuthorRuntimeDiagnostics;
}>;

/** Assembles the existing scoped port without selecting a realm or authority. */
export function createComponentAuthorRuntimePortCore(
  componentId: string,
  instanceId: string,
  dependencies: ComponentAuthorRuntimeDependencies,
): ComponentAuthorRuntimePort {
  const { backend } = dependencies;
  const {
    acquireInstanceResource: acquireComponentInstanceResource,
    acquireInstanceService: acquireComponentInstanceService,
    registerProjectionHandoff: registerComponentProjectionHandoff,
  } = dependencies.services;
  const {
    diagnosticTraceId,
    notifyYichenDiagnostic,
    recordYichenDiagnostic,
    recordYichenDiagnosticWithoutNotification,
  } = dependencies.diagnostics;
  const assertRuntimeEntry = (entry: InstanceRuntimeEntry) => {
    if (
      entry.instance.owner_kind !== "component" ||
      entry.instance.owner_id !== componentId ||
      entry.instance.instance_id !== instanceId
    ) {
      throw new Error("Component runtime returned an out-of-scope instance");
    }
    return entry;
  };
  const scopedContent = (state: ComponentContentState) => {
    if (
      state.snapshot !== null &&
      (state.snapshot.component_id !== componentId ||
        state.snapshot.instance_id !== instanceId)
    ) {
      throw new Error("Component runtime returned out-of-scope content");
    }
    if (
      state.pending_patches.some(
        (patch) =>
          patch.component_id !== componentId ||
          patch.instance_id !== instanceId,
      )
    ) {
      throw new Error(
        "Component runtime returned out-of-scope content patches",
      );
    }
    return state;
  };
  const isScopedCommand = (command: ComponentInstanceCommand) =>
    command.component_id === componentId && command.instance_id === instanceId;
  const scopedCommands = (
    result: ComponentInstanceCommandPullResult,
  ): ComponentInstanceCommandPullResult => {
    if (result.commands.some((command) => !isScopedCommand(command))) {
      throw new Error("Component runtime returned out-of-scope commands");
    }
    // Do not compare expected_revision with live status here: the broker
    // already checked it at admission and commands remain durable afterward.
    return result;
  };

  return Object.freeze({
    componentId,
    instanceId,
    reportDiagnostic: (causeCode) => {
      if (!isScopedAuthorDiagnosticCause(componentId, causeCode)) {
        return Promise.reject(
          new Error("component.author_diagnostic_cause_invalid"),
        );
      }
      return recordYichenDiagnosticWithoutNotification({
        code: "component.author_operation_failed",
        componentId,
        instanceId,
        causeCode,
      });
    },
    registerProjectionHandoff: (handler) => {
      try {
        return registerComponentProjectionHandoff(
          componentId,
          instanceId,
          handler,
        );
      } catch (error) {
        void recordYichenDiagnostic({
          code: "component.handoff_failed",
          componentId,
          instanceId,
          causeCode: "component.handoff_registration_failed",
        });
        throw error;
      }
    },
    acquireInstanceResource: (resourceId, create) =>
      acquireComponentInstanceResource(
        componentId,
        instanceId,
        resourceId,
        create,
      ),
    acquireInstanceService: (serviceId, create) =>
      acquireComponentInstanceService(
        componentId,
        instanceId,
        serviceId,
        create,
      ),
    getStatus: async () => {
      const entry = await callComponentBackend(
        "component.status_read_failed",
        componentId,
        instanceId,
        () => backend.status(instanceId),
      );
      return validateComponentResult(
        "component.status_read_failed",
        componentId,
        instanceId,
        () => assertRuntimeEntry(entry),
      );
    },
    publishStatus: async (expectedRuntimeRevision, status) => {
      const entry = await callComponentBackend(
        "component.status_publish_failed",
        componentId,
        instanceId,
        () =>
          backend.publishStatus(instanceId, expectedRuntimeRevision, status),
      );
      return validateComponentResult(
        "component.status_publish_failed",
        componentId,
        instanceId,
        () => assertRuntimeEntry(entry),
      );
    },
    getContent: async () => {
      const content = await callComponentBackend(
        "component.content_read_failed",
        componentId,
        instanceId,
        () => backend.content(instanceId),
      );
      return validateComponentResult(
        "component.content_read_failed",
        componentId,
        instanceId,
        () => scopedContent(content),
      );
    },
    publishContent: async (
      expectedRevision,
      document,
      appliedPatchIds = [],
    ) => {
      const content = await callComponentBackend(
        "component.content_publish_failed",
        componentId,
        instanceId,
        () =>
          backend.publishContent(
            componentId,
            instanceId,
            expectedRevision,
            document,
            appliedPatchIds,
          ),
      );
      return validateComponentResult(
        "component.content_publish_failed",
        componentId,
        instanceId,
        () => scopedContent(content),
      );
    },
    rejectContentPatch: async (patchId, expectedRevision, cause) => {
      if (!isScopedAuthorDiagnosticCause(componentId, cause)) {
        return Promise.reject(
          new Error("component.content_patch_rejection_cause_invalid"),
        );
      }
      const content = await callComponentBackend(
        "component.content_publish_failed",
        componentId,
        instanceId,
        () =>
          backend.rejectContentPatch(
            componentId,
            instanceId,
            expectedRevision,
            patchId,
            cause,
          ),
      );
      return validateComponentResult(
        "component.content_publish_failed",
        componentId,
        instanceId,
        () => scopedContent(content),
      );
    },
    subscribeContentPatches: (listener) =>
      callFrontendComponentBoundary(
        "component.content_read_failed",
        componentId,
        instanceId,
        "component.content_patch_subscription_failed",
        () =>
          backend.subscribeContentPatches((patch) => {
            if (
              patch.component_id === componentId &&
              patch.instance_id === instanceId
            ) {
              listener(patch);
            }
          }),
      ),
    pullCommands: async (limit = 32) => {
      const result = await callComponentBackend(
        "component.command_pull_failed",
        componentId,
        instanceId,
        () => backend.pullCommands(instanceId, limit),
      );
      return validateComponentResult(
        "component.command_pull_failed",
        componentId,
        instanceId,
        () => scopedCommands(result),
      );
    },
    acknowledgeCommand: async (commandId) => {
      const result = await callComponentBackend(
        "component.command_ack_failed",
        componentId,
        instanceId,
        () => backend.acknowledgeCommand(instanceId, commandId),
      );
      return validateComponentResult(
        "component.command_ack_failed",
        componentId,
        instanceId,
        () => {
          if (result.acknowledged_command_id !== commandId) {
            throw new Error(
              "Component runtime acknowledged an out-of-scope command",
            );
          }
          return result;
        },
      );
    },
    subscribeCommandHints: (listener) =>
      callFrontendComponentBoundary(
        "component.command_pull_failed",
        componentId,
        instanceId,
        "component.command_hint_subscription_failed",
        () =>
          backend.subscribeCommands((command) => {
            if (isScopedCommand(command)) listener();
          }),
      ),
    writeFile: (request) =>
      callComponentBackend(
        "component.author_operation_failed",
        componentId,
        instanceId,
        () => backend.writeFile(request),
      ),
  });

  async function callComponentBackend<T>(
    code: YichenDiagnosticCode,
    componentId: string,
    instanceId: string,
    operation: () => Promise<T>,
  ): Promise<T> {
    try {
      return await operation();
    } catch (error) {
      if (!isRecoverableStatusRevisionConflict(code, error)) {
        const traceId = diagnosticTraceId(error);
        notifyYichenDiagnostic({
          code,
          componentId,
          instanceId,
          ...(traceId === undefined ? {} : { traceId }),
        });
      }
      throw error;
    }
  }

  function isRecoverableStatusRevisionConflict(
    diagnosticCode: YichenDiagnosticCode,
    error: unknown,
  ): boolean {
    if (diagnosticCode !== "component.status_publish_failed") return false;
    if (error === null || typeof error !== "object") return false;
    try {
      return (
        Reflect.get(error, "code") ===
        "component.instance_status_revision_conflict"
      );
    } catch {
      return false;
    }
  }

  function validateComponentResult<T>(
    code: YichenDiagnosticCode,
    componentId: string,
    instanceId: string,
    validate: () => T,
  ): T {
    try {
      return validate();
    } catch (error) {
      void recordYichenDiagnostic({ code, componentId, instanceId });
      throw error;
    }
  }

  async function callFrontendComponentBoundary<T>(
    code: YichenDiagnosticCode,
    componentId: string,
    instanceId: string,
    causeCode: string,
    operation: () => Promise<T>,
  ): Promise<T> {
    try {
      return await operation();
    } catch (error) {
      const traceId = diagnosticTraceId(error);
      void recordYichenDiagnostic({
        code,
        componentId,
        instanceId,
        causeCode,
        ...(traceId === undefined ? {} : { traceId }),
      });
      throw error;
    }
  }
}

function isScopedAuthorDiagnosticCause(
  componentId: string,
  causeCode: string,
): boolean {
  return (
    causeCode.length <= 128 &&
    causeCode.startsWith(`${componentId}.`) &&
    /^[a-z0-9_]+(?:\.[a-z0-9_]+)+$/u.test(causeCode)
  );
}
