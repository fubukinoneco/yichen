import type { ComponentLlmWorkbenchScope } from "./component-llm-workbench-runtime.js";
import type { ComponentWorkbenchPrivateTools } from "./private-tool-composition-runtime.js";

type Provider = Readonly<{
  forScope: (
    scope: ComponentLlmWorkbenchScope,
  ) => ComponentWorkbenchPrivateTools;
}>;

/** Keep the original scope object. Native remains responsible for each owner/epoch proof. */
export function createLazyPrivateToolScope(
  scope: ComponentLlmWorkbenchScope,
  load: () => Promise<Provider>,
): ComponentWorkbenchPrivateTools {
  // Do not keep a resolved handle across native identity or backend lifecycle changes.
  const local = async () => (await load()).forScope(scope);
  return Object.freeze({
    prepare: async (request) => (await local()).prepare(request),
    recoverPrepare: async (key) => (await local()).recoverPrepare(key),
    releaseUnused: async (key) => (await local()).releaseUnused(key),
  });
}
