import type { ComponentAuthorRuntimePort } from "./component-authoring-api.js";
import type { createLocalComponentBundleRpcClient } from "./component-local-bundle-rpc-client.js";
import type { ComponentNativeToolPort } from "../../../yichen-remote-client/frontend/src/component-tool-native-provider.js";
import { componentUserDataRuntime } from "../../../yichen-remote-client/frontend/src/component-tools/user-data-runtime.js";
import { bindLocalComponentBundleTools } from "./component-local-bundle-contract.js";

/** Keep the no-scope SDK facade attached to the captured, authorized provider. */
export function bindLocalComponentEntryTools(
  runtime: ComponentAuthorRuntimePort,
  client: ReturnType<typeof createLocalComponentBundleRpcClient>,
  native: ComponentNativeToolPort,
): void {
  const scope = Object.freeze({ componentId: runtime.componentId, instanceId: runtime.instanceId });
  bindLocalComponentBundleTools({
    runtime,
    userData: Object.freeze({
      list: path => componentUserDataRuntime.list(scope, path),
      read: path => componentUserDataRuntime.read(scope, path),
      atomicReplace: (path, bytes) => componentUserDataRuntime.atomicReplace(scope, path, bytes),
      delete: path => componentUserDataRuntime.delete(scope, path),
    }),
    workbench: client.workbench(native),
    documents: client.documents,
  });
}
