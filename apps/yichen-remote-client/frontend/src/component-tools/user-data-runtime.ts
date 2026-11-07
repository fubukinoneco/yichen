import type { componentUserDataRuntime as Original } from "../../../../yichen-desktop-ui/src/platform/component-user-data-runtime.js";
import { componentToolDispatcher, requireToolCallback } from "./dispatcher.js";
export type * from "../../../../yichen-desktop-ui/src/platform/component-user-data-runtime.js";

export const componentUserDataRuntime: typeof Original = Object.freeze<typeof Original>({
  list(scope, path) {
    const port = componentToolDispatcher();
    port.authorize(scope, "yichen.component_user_data.list");
    return port.settle(requireToolCallback(port.providers.userData.list)(port.scope, path));
  },
  read(scope, path) {
    const port = componentToolDispatcher();
    port.authorize(scope, "yichen.component_user_data.read");
    return port.settle(requireToolCallback(port.providers.userData.read)(port.scope, path));
  },
  atomicReplace(scope, path, bytes) {
    const port = componentToolDispatcher();
    port.authorize(scope, "yichen.component_user_data.atomic_replace");
    return port.settle(requireToolCallback(port.providers.userData.atomicReplace)(port.scope, path, bytes));
  },
  delete(scope, path) {
    const port = componentToolDispatcher();
    port.authorize(scope, "yichen.component_user_data.delete");
    return port.settle(requireToolCallback(port.providers.userData.delete)(port.scope, path));
  },
});
