import type { componentUserDataRuntime } from "../../../../yichen-desktop-ui/src/platform/component-user-data-runtime.js";
import type { componentLlmWorkbenchRuntime } from "../../../../yichen-desktop-ui/src/platform/component-llm-workbench-runtime.js";
import type { AnnotationScope, AnnotationStoreHandle } from "../../../../yichen-desktop-ui/src/tools/annotation-store/index.js";
import type * as Files from "../../../../yichen-desktop-ui/src/tools/system-file-picker.js";

export type ComponentToolScope = Readonly<{ componentId: string; instanceId: string }>;
export type ComponentStagedFileProvider = Partial<Pick<typeof Files,
  "selectComponentSystemFiles" | "enumerateComponentSystemDirectory" |
  "createComponentSystemFileByteSource" | "readComponentSystemFile" |
  "prepareComponentSystemFileAssetReference" | "saveComponentSystemFile" |
  "releaseComponentSystemFileReferences" | "renewComponentSystemFileReferences"
>>;

// These are existing SDK ports, not a second wire protocol or tool registry.
export type ComponentToolProviders = Readonly<{
  userData?: Partial<typeof componentUserDataRuntime>;
  annotations?: Readonly<{ createStore(scope: AnnotationScope): AnnotationStoreHandle }>;
  workbench?: Partial<typeof componentLlmWorkbenchRuntime>;
  stagedFiles?: ComponentStagedFileProvider;
}>;
export type ComponentToolBinding = Readonly<{
  scope: ComponentToolScope;
  providers: ComponentToolProviders;
  assertSupported: (registeredToolId: string) => void;
}>;

export function createComponentToolDispatcher(binding: ComponentToolBinding) {
  const scope = Object.freeze({
    componentId: binding.scope.componentId,
    instanceId: binding.scope.instanceId,
  });
  const providers = Object.freeze({
    userData: Object.freeze({ ...binding.providers.userData }),
    annotations: Object.freeze({ ...binding.providers.annotations }),
    workbench: Object.freeze({ ...binding.providers.workbench }),
    stagedFiles: Object.freeze({ ...binding.providers.stagedFiles }),
  });
  const assertSupported = binding.assertSupported;
  let active = true;
  const check = (candidate: ComponentToolScope) => {
    if (!active) throw new Error("component.tool_port_retired");
    if (candidate.componentId !== scope.componentId || candidate.instanceId !== scope.instanceId) {
      throw new Error("component.tool_scope_invalid");
    }
  };
  return Object.freeze({
    scope, providers,
    authorize(candidate: ComponentToolScope, registeredToolId: string) {
      check(candidate);
      assertSupported(registeredToolId);
    },
    async settle<T>(operation: Promise<T>): Promise<T> {
      const result = await operation;
      check(scope);
      return result;
    },
    retire() { active = false; },
  });
}

export type ComponentToolDispatcher = ReturnType<typeof createComponentToolDispatcher>;
let bound: ComponentToolDispatcher | undefined;

export function bindComponentToolProviders(binding: ComponentToolBinding): ComponentToolDispatcher {
  if (bound !== undefined) throw new Error("component.tool_port_already_bound");
  bound = createComponentToolDispatcher(binding);
  return bound;
}

export function componentToolDispatcher(): ComponentToolDispatcher {
  if (bound === undefined) throw new Error("component.tool_port_unbound");
  return bound;
}

export function requireToolCallback<T>(callback: T | undefined): T {
  if (callback === undefined) throw new Error("component.tool_unsupported");
  return callback;
}
