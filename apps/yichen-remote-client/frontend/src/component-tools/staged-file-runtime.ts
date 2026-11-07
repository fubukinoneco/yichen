import type * as Original from "../../../../yichen-desktop-ui/src/tools/system-file-picker.js";
import { componentToolDispatcher, requireToolCallback } from "./dispatcher.js";
import { registerSelectedDocumentSource } from "../../../../yichen-desktop-ui/src/tools/document-reader/selected-source.js";
export type * from "../../../../yichen-desktop-ui/src/tools/system-file-picker.js";

export const SYSTEM_FILE_PICKER_READ_MAX_BYTES = 33_554_432;
export const SYSTEM_FILE_PICKER_LARGE_SOURCE_MAX_BYTES = 500 * 1024 * 1024 - 1;
export const SYSTEM_FILE_BYTE_SOURCE_MAX_RANGE_BYTES = 1_048_576;

function authorize(scope: Original.ComponentFilePickerScope, operation: string) {
  const port = componentToolDispatcher();
  port.authorize({ componentId: scope.component_id, instanceId: scope.instance_id }, operation);
  return { port, scope: Object.freeze({ component_id: port.scope.componentId, instance_id: port.scope.instanceId }) };
}

export const selectComponentSystemFiles: typeof Original.selectComponentSystemFiles = (request, candidate) => {
  const { port, scope } = authorize(candidate, "yichen.system_file_picker.select");
  return port.settle(requireToolCallback(port.providers.stagedFiles.selectComponentSystemFiles)(request, scope));
};
export const enumerateComponentSystemDirectory: typeof Original.enumerateComponentSystemDirectory = (reference, candidate, options) => {
  const { port, scope } = authorize(candidate, "yichen.system_file_picker.enumerate");
  return port.settle(requireToolCallback(port.providers.stagedFiles.enumerateComponentSystemDirectory)(reference, scope, options));
};
export const readComponentSystemFile: typeof Original.readComponentSystemFile = (reference, candidate, options) => {
  const { port, scope } = authorize(candidate, "yichen.system_file_picker.read");
  return port.settle(requireToolCallback(port.providers.stagedFiles.readComponentSystemFile)(reference, scope, options));
};
export const createComponentSystemFileByteSource: typeof Original.createComponentSystemFileByteSource = (reference, size, candidate, options) => {
  const { port, scope } = authorize(candidate, "yichen.system_file_picker.read");
  const source = requireToolCallback(port.providers.stagedFiles.createComponentSystemFileByteSource)(reference, size, scope, options);
  return registerSelectedDocumentSource(Object.freeze<Original.SystemFileByteSource>({
    sizeBytes: source.sizeBytes, maxRangeBytes: source.maxRangeBytes,
    readRange(offset, length, readOptions) {
      port.authorize(port.scope, "yichen.system_file_picker.read");
      return port.settle(source.readRange(offset, length, readOptions));
    },
  }), { referenceId: reference, sizeBytes: source.sizeBytes, maxRangeBytes: source.maxRangeBytes,
    maxBytes: options?.maxBytes ?? SYSTEM_FILE_PICKER_READ_MAX_BYTES, renewBeforeRead: false });
};
export const prepareComponentSystemFileAssetReference: typeof Original.prepareComponentSystemFileAssetReference = (asset, reference, candidate) => {
  const { port, scope } = authorize(candidate, "yichen.system_file_picker.prepare_asset_reference");
  return port.settle(requireToolCallback(port.providers.stagedFiles.prepareComponentSystemFileAssetReference)(asset, reference, scope));
};
export const saveComponentSystemFile: typeof Original.saveComponentSystemFile = (request, candidate) => {
  const { port, scope } = authorize(candidate, "yichen.system_file_picker.save_destination");
  return port.settle(requireToolCallback(port.providers.stagedFiles.saveComponentSystemFile)(request, scope));
};
// The local resource-data destination is not a remote standard-tool capability.
export const saveComponentSystemResourceFile: typeof Original.saveComponentSystemResourceFile = async () => {
  throw new Error("component.tool_unsupported");
};
export const releaseComponentSystemFileReferences: typeof Original.releaseComponentSystemFileReferences = (references, candidate) => {
  const { port, scope } = authorize(candidate, "yichen.system_file_picker.release");
  return port.settle(requireToolCallback(port.providers.stagedFiles.releaseComponentSystemFileReferences)(references, scope));
};
export const renewComponentSystemFileReferences: typeof Original.renewComponentSystemFileReferences = (references, candidate) => {
  const { port, scope } = authorize(candidate, "yichen.system_file_picker.renew");
  return port.settle(requireToolCallback(port.providers.stagedFiles.renewComponentSystemFileReferences)(references, scope));
};

// Original unscoped exports exist for registration imports, never for owner access.
const unscoped = (): never => { throw new Error("component.tool_scope_required"); };
export const selectSystemFiles: typeof Original.selectSystemFiles = unscoped;
export const registerDroppedSystemFiles: typeof Original.registerDroppedSystemFiles = unscoped;
export const saveSystemFile: typeof Original.saveSystemFile = unscoped;
export const saveSystemResourceFile: typeof Original.saveSystemResourceFile = unscoped;
export const readSystemFile: typeof Original.readSystemFile = unscoped;
export const createSystemFileByteSource: typeof Original.createSystemFileByteSource = unscoped;
export const enumerateSystemDirectory: typeof Original.enumerateSystemDirectory = unscoped;
export const releaseSystemFileReferences: typeof Original.releaseSystemFileReferences = unscoped;
export const renewSystemFileReferences: typeof Original.renewSystemFileReferences = unscoped;
