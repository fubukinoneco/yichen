import { invoke } from "@tauri-apps/api/core";
import { remoteComponentRuntime } from "./remote-component-runtime.js";

export type BlankComponentInfo = Readonly<{
  component_id: string;
  name: string;
  data_path: string;
}>;

export const blankComponentRuntime = {
  create(name: string, requestId: string): Promise<BlankComponentInfo> {
    if (remoteComponentRuntime.active) return Promise.reject(Error("component.blank_local_only"));
    return invoke("component_blank_create", { name, requestId });
  },
  info(componentId: string, bindingId: string, revision: number): Promise<BlankComponentInfo> {
    if (remoteComponentRuntime.active) return Promise.reject(Error("component.blank_local_only"));
    return invoke("component_blank_info", { componentId, bindingId, revision });
  },
};
