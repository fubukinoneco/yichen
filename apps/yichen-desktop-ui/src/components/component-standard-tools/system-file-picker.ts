import type { LlmToolboxAssetBinding } from "../../../../../.tmp/yichen-contracts/index.js";
import {
  requireStandardFilePickerTool as requireHostFilePickerTool,
  type StandardFilePickerTool,
} from "../../tools/standard-tools/system-file-picker.js";
import {
  createComponentSystemFileByteSource,
  enumerateComponentSystemDirectory,
  prepareComponentSystemFileAssetReference,
  readComponentSystemFile,
  releaseComponentSystemFileReferences,
  renewComponentSystemFileReferences,
  saveComponentSystemFile,
  saveComponentSystemResourceFile,
  selectComponentSystemFiles,
} from "../../tools/system-file-picker.js";
import type { ComponentAuthorRuntimePort } from "../component-authoring-api.js";
import {
  assertComponentStandardToolFeature,
  requireComponentStandardToolAuthorization,
} from "../component-standard-tool-authority.js";

const authorizedTools = new WeakMap<
  ComponentAuthorRuntimePort,
  ComponentStandardFilePickerTool
>();

export type ComponentImagePreviewProps = Readonly<{
  alt: string;
  bytes: Uint8Array | readonly number[] | null;
  className?: string;
  mimeType: string;
}>;

export type ComponentStandardFilePickerTool = StandardFilePickerTool &
  Readonly<{
    ImagePreview: FunctionComponent<ComponentImagePreviewProps>;
    prepareAssetReference(
      assetId: string,
      itemRef: string,
    ): Promise<LlmToolboxAssetBinding>;
  }>;

export function requireStandardFilePickerTool(
  runtime: ComponentAuthorRuntimePort,
): ComponentStandardFilePickerTool {
  const existing = authorizedTools.get(runtime);
  if (existing !== undefined) return existing;
  const hostTool = requireHostFilePickerTool();
  const authorization = requireComponentStandardToolAuthorization(
    runtime,
    hostTool.packageId,
    hostTool.featureSlices,
  );
  const componentScope = Object.freeze({
    component_id: runtime.componentId,
    instance_id: runtime.instanceId,
  });
  const ImagePreview: FunctionComponent<ComponentImagePreviewProps> = (
    props,
  ) => {
    assertComponentStandardToolFeature(authorization, "file_picker.read_bytes");
    return createElement(StandardImagePreview, props);
  };
  const tool: ComponentStandardFilePickerTool = Object.freeze({
    ...hostTool,
    ImagePreview,
    featureSlices: authorization.featureSlices,
    select: (request) => {
      if (!authorization.hasFeatureSlice("file_picker.files_and_directories")) {
        assertComponentStandardToolFeature(
          authorization,
          request.mode === "files"
            ? "file_picker.files"
            : "file_picker.directories",
        );
      }
      if (request.multiple) {
        assertComponentStandardToolFeature(
          authorization,
          "file_picker.multiple",
        );
      }
      if (request.recursive) {
        assertComponentStandardToolFeature(
          authorization,
          "file_picker.recursive",
        );
      }
      return selectComponentSystemFiles(request, componentScope);
    },
    enumerateDirectory: (referenceId, options) => {
      assertComponentStandardToolFeature(
        authorization,
        "file_picker.enumerate",
      );
      return enumerateComponentSystemDirectory(
        referenceId,
        componentScope,
        options,
      );
    },
    createByteSource: (referenceId, sizeBytes, options) => {
      assertComponentStandardToolFeature(
        authorization,
        "file_picker.read_bytes",
      );
      return createComponentSystemFileByteSource(
        referenceId,
        sizeBytes,
        componentScope,
        options,
      );
    },
    readFile: (referenceId, options) => {
      assertComponentStandardToolFeature(
        authorization,
        "file_picker.read_bytes",
      );
      return readComponentSystemFile(referenceId, componentScope, options);
    },
    prepareAssetReference: (assetId, itemRef) => {
      assertComponentStandardToolFeature(
        authorization,
        "file_picker.prepare_asset_reference",
      );
      return prepareComponentSystemFileAssetReference(
        assetId,
        itemRef,
        componentScope,
      );
    },
    saveFile: (request) => {
      assertComponentStandardToolFeature(
        authorization,
        "file_picker.save_destination",
      );
      return saveComponentSystemFile(request, componentScope);
    },
    saveResourceFile: (request) => {
      assertComponentStandardToolFeature(authorization, "file_picker.save_resource_data");
      return saveComponentSystemResourceFile(request, componentScope);
    },
    releaseReferences: (itemRefs) => {
      assertComponentStandardToolFeature(authorization, "file_picker.release");
      return releaseComponentSystemFileReferences(itemRefs, componentScope);
    },
    renewReferences: (itemRefs) => {
      assertComponentStandardToolFeature(authorization, "file_picker.renew");
      return renewComponentSystemFileReferences(itemRefs, componentScope);
    },
  });
  authorizedTools.set(runtime, tool);
  return tool;
}

function StandardImagePreview({
  alt,
  bytes,
  className,
  mimeType,
}: ComponentImagePreviewProps) {
  const [source, setSource] = useState<string | null>(null);
  useEffect(() => {
    setSource(null);
    if (bytes === null || !mimeType.startsWith("image/")) return;
    const data = bytes instanceof Uint8Array ? bytes : Uint8Array.from(bytes);
    if (data.byteLength === 0 || data.byteLength > 20 * 1024 * 1024) return;
    const ownedBytes = Uint8Array.from(data);
    const objectUrl = URL.createObjectURL(
      new Blob([ownedBytes.buffer], { type: mimeType }),
    );
    setSource(objectUrl);
    return () => URL.revokeObjectURL(objectUrl);
  }, [bytes, mimeType]);
  if (source === null) return null;
  return createElement("img", { alt, className, src: source });
}

export type {
  SystemFilePickerRequest,
  SystemFilePickerSelection,
  SystemSaveFileRequest,
  SystemSaveFileResult,
} from "../../../../../.tmp/yichen-contracts/index.js";
export type { StandardFilePickerTool };

import {
  createElement,
  type FunctionComponent,
  useEffect,
  useState,
} from "react";
