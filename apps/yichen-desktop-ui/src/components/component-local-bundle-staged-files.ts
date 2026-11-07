import type * as Original from "../tools/system-file-picker.js";
import { componentToolDispatcher } from "../../../yichen-remote-client/frontend/src/component-tools/dispatcher.js";
import { saveLocalComponentResource } from "./component-local-bundle-resource-save.js";

export * from "../../../yichen-remote-client/frontend/src/component-tools/staged-file-runtime.js";

/** Local resource-data saves retain the original scoped standard-tool path. */
export const saveComponentSystemResourceFile: typeof Original.saveComponentSystemResourceFile = (request, candidate) => {
  if (candidate === null) throw new Error("component.tool_scope_required");
  const port = componentToolDispatcher();
  port.authorize({ componentId: candidate.component_id, instanceId: candidate.instance_id }, "yichen.system_file_picker.save_resource_data");
  return port.settle(saveLocalComponentResource(request));
};

export const saveSystemResourceFile: typeof Original.saveSystemResourceFile = () => {
  throw new Error("component.tool_scope_required");
};
