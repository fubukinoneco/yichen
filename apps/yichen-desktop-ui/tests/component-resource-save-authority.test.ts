import assert from "node:assert/strict";
import test from "node:test";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import type { ComponentAuthorRuntimePort } from "../src/components/component-authoring-api.js";
import { bindComponentStandardToolRequirements } from "../src/components/component-standard-tool-authority.js";
import { requireStandardFilePickerTool } from "../src/components/component-standard-tools/system-file-picker.js";
import type { CommandEnvelope, SystemSaveFileCommandRequest } from "../../../.tmp/yichen-contracts/index.js";

function runtime(slices: string[]) {
  const value = { componentId: "yichen.save_test", instanceId: "instance-save" } as ComponentAuthorRuntimePort;
  return bindComponentStandardToolRequirements(value, value.componentId, [{
    packageId: "yichen.system_file_picker", featureSlices: [...slices].sort(),
  }]);
}

const file = { suggested_name: "result.txt", format: "txt", mime_type: "text/plain", bytes: [97, 98] };

test("manual and resource saving require different existing caller grants", () => {
  const manual = requireStandardFilePickerTool(runtime(["file_picker.save_destination"]));
  const resource = requireStandardFilePickerTool(runtime(["file_picker.save_resource_data"]));
  const denied = /component\.standard_tool_feature_not_authorized/u;
  assert.throws(() => manual.saveResourceFile(file), denied);
  assert.throws(() => resource.saveFile(file), denied);
  const neither = requireStandardFilePickerTool(runtime(["file_picker.read_bytes"]));
  assert.throws(() => neither.saveFile(file), denied);
  assert.throws(() => neither.saveResourceFile(file), denied);
});

test("resource save binds the runtime identity and returns a native receipt without adding a path argument", async () => {
  const before = Object.getOwnPropertyDescriptor(globalThis, "window");
  Object.defineProperty(globalThis, "window", { configurable: true, value: { crypto: globalThis.crypto } });
  const calls: { command: string; request: CommandEnvelope<SystemSaveFileCommandRequest> }[] = [];
  try {
    mockIPC((command, payload) => {
      const request = (payload as { request: CommandEnvelope<SystemSaveFileCommandRequest> }).request;
      calls.push({ command, request });
      if (calls.length === 2) throw "file_picker.resource_save_effect_uncertain";
      return {
        protocol_version: request.protocol_version, trace: request.trace, command_id: request.command_id,
        outcome: { status: "succeeded", data: {
          file: { status: "saved", display_name: "result.txt", size_bytes: 2, failure: null,
            message_key: "system_file_picker.resource_file.saved" },
          relative_path: "resource-data/person/yichen.save_test/digest/result.txt", sha256: "a".repeat(64),
        } },
      };
    });
    const tool = requireStandardFilePickerTool(runtime(["file_picker.save_resource_data"]));
    const receipt = await tool.saveResourceFile(file);
    assert.equal(receipt.file.status, "saved");
    assert.match(receipt.relative_path, /^resource-data\//u);
    assert.deepEqual(calls[0]?.request.payload, {
      component_scope: { component_id: "yichen.save_test", instance_id: "instance-save" }, file,
    });
    assert.equal(calls[0]?.command, "system_file_picker_save_resource_file");
    assert.equal(calls[0]?.request.command, "system_file_picker.save_resource_file");
    await assert.rejects(() => tool.saveResourceFile(file), {
      code: "file_picker.resource_save_effect_uncertain",
    });
    assert.equal(calls.length, 2, "unknown is surfaced once, never automatically replayed");
  } finally {
    clearMocks();
    if (before) Object.defineProperty(globalThis, "window", before);
    else Reflect.deleteProperty(globalThis, "window");
  }
});
