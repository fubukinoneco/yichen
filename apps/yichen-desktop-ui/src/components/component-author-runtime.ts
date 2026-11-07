import {
  diagnosticTraceId,
  notifyYichenDiagnostic,
  recordYichenDiagnostic,
  recordYichenDiagnosticWithoutNotification,
} from "../diagnostics/yichen-diagnostics.js";
import { componentRuntime } from "../platform/component-runtime.js";
import {
  type ComponentAuthorRuntimeBackend,
  createComponentAuthorRuntimePortCore,
} from "./component-author-runtime-core.js";
import type { ComponentAuthorRuntimePort } from "./component-authoring-api.js";
import {
  acquireComponentInstanceResource,
  acquireComponentInstanceService,
} from "./component-instance-resource-owner.js";
import { registerComponentProjectionHandoff } from "./component-projection-handoff.js";

export function createComponentAuthorRuntimePort(
  componentId: string,
  instanceId: string,
  backend: ComponentAuthorRuntimeBackend = componentRuntime,
  sourcePersonId?: string,
  sourceWorkspaceId?: string,
): ComponentAuthorRuntimePort {
  const runtime = createComponentAuthorRuntimePortCore(componentId, instanceId, {
    backend,
    services: {
      acquireInstanceResource: acquireComponentInstanceResource,
      acquireInstanceService: acquireComponentInstanceService,
      registerProjectionHandoff: registerComponentProjectionHandoff,
    },
    diagnostics: {
      diagnosticTraceId,
      notifyYichenDiagnostic,
      recordYichenDiagnostic,
      recordYichenDiagnosticWithoutNotification,
    },
  });
  return sourcePersonId === undefined && sourceWorkspaceId === undefined ? runtime : Object.freeze({
    ...runtime, sourcePersonId, sourceWorkspaceId,
  });
}
