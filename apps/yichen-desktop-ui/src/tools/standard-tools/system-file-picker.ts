import {
  createSystemFileByteSource,
  enumerateSystemDirectory,
  readSystemFile,
  releaseSystemFileReferences,
  renewSystemFileReferences,
  saveSystemFile,
  saveSystemResourceFile,
  selectSystemFiles,
} from "../system-file-picker.js";
import type { StandardFilePickerTool } from "./types.js";

export const standardFilePickerTool: StandardFilePickerTool = Object.freeze({
  kind: "adapter",
  packageId: "yichen.system_file_picker",
  toolIds: Object.freeze([
    "yichen.system_file_picker.enumerate",
    "yichen.system_file_picker.prepare_asset_reference",
    "yichen.system_file_picker.read",
    "yichen.system_file_picker.release",
    "yichen.system_file_picker.renew",
    "yichen.system_file_picker.save_destination",
    "yichen.system_file_picker.save_resource_data",
    "yichen.system_file_picker.select",
  ]),
  version: "0.3.3",
  featureSlices: Object.freeze([
    "file_picker.directories",
    "file_picker.enumerate",
    "file_picker.files",
    "file_picker.files_and_directories",
    "file_picker.multiple",
    "file_picker.prepare_asset_reference",
    "file_picker.read_bytes",
    "file_picker.recursive",
    "file_picker.release",
    "file_picker.renew",
    "file_picker.save_destination",
    "file_picker.save_resource_data",
  ]),
  select: selectSystemFiles,
  createByteSource: createSystemFileByteSource,
  enumerateDirectory: enumerateSystemDirectory,
  readFile: readSystemFile,
  releaseReferences: releaseSystemFileReferences,
  renewReferences: renewSystemFileReferences,
  saveFile: saveSystemFile,
  saveResourceFile: saveSystemResourceFile,
});

export function requireStandardFilePickerTool(): StandardFilePickerTool {
  return standardFilePickerTool;
}

export type { StandardFilePickerTool } from "./types.js";
