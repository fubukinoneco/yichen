import assert from "node:assert/strict";
import test from "node:test";

import type {
  SystemFilePickerReadRequest,
  SystemFilePickerRegisterRequest,
  SystemFilePickerRequest,
} from "../../../.tmp/yichen-contracts/index.js";
import {
  createSystemFileByteSource,
  readSystemFile,
  registerDroppedSystemFiles,
  SYSTEM_FILE_BYTE_SOURCE_MAX_RANGE_BYTES,
  SYSTEM_FILE_PICKER_LARGE_SOURCE_MAX_BYTES,
  selectSystemFiles,
} from "../src/tools/system-file-picker.js";

function request(): SystemFilePickerRequest {
  return {
    request_id: "picker-01",
    mode: "files",
    multiple: true,
    recursive: false,
    title: "选择文本",
    filters: [{ name: "Text", extensions: ["md", "txt"] }],
    purpose: "resource.import",
  };
}

test("cancelled native dialog creates no backend path registration", async () => {
  let registered = false;
  const result = await selectSystemFiles(
    request(),
    async () => null,
    async () => {
      registered = true;
      throw new Error("must not register cancellation");
    },
  );
  assert.equal(registered, false);
  assert.deepEqual(result, {
    request_id: "picker-01",
    status: "cancelled",
    selection_id: null,
    items: [],
    expires_at_unix_ms: null,
  });
});

test("selected absolute paths are passed only to the host registration port", async () => {
  const registered: SystemFilePickerRegisterRequest[] = [];
  const result = await selectSystemFiles(
    request(),
    async (options) => {
      assert.equal(options.directory, false);
      assert.equal(options.multiple, true);
      return ["C:\\docs\\a.txt", "C:\\docs\\b.md"];
    },
    async (payload) => {
      registered.push(payload);
      return {
        request_id: payload.request.request_id,
        status: "selected",
        selection_id: "selection-01",
        items: [
          { item_ref: "item-01", display_name: "a.txt", kind: "file" },
          { item_ref: "item-02", display_name: "b.md", kind: "file" },
        ],
        expires_at_unix_ms: 1_750_000_600_000,
      };
    },
  );
  assert.deepEqual(registered[0]?.selected_paths, [
    "C:\\docs\\a.txt",
    "C:\\docs\\b.md",
  ]);
  assert.equal(JSON.stringify(result).includes("C:\\docs"), false);
});

test("invalid file and directory option combinations fail before opening", async () => {
  const invalid = request();
  invalid.mode = "directories";
  let opened = false;
  await assert.rejects(() =>
    selectSystemFiles(invalid, async () => {
      opened = true;
      return null;
    }),
  );
  assert.equal(opened, false);
});

test("dropped paths use the same opaque host registration as dialog selections", async () => {
  const registered: SystemFilePickerRegisterRequest[] = [];
  const result = await registerDroppedSystemFiles(
    request(),
    ["C:\\docs\\drop.png"],
    async (payload) => {
      registered.push(payload);
      return {
        request_id: payload.request.request_id,
        status: "selected",
        selection_id: "selection-drop",
        items: [
          {
            item_ref: "item-drop",
            display_name: "drop.png",
            kind: "file",
          },
        ],
        expires_at_unix_ms: 1_750_000_600_000,
      };
    },
  );

  assert.deepEqual(registered[0]?.selected_paths, ["C:\\docs\\drop.png"]);
  assert.equal(result.items[0]?.item_ref, "item-drop");
  assert.equal(JSON.stringify(result).includes("C:\\docs"), false);
});

test("opaque file references are read in bounded chunks without exposing paths", async () => {
  const requests: Array<{
    reference_id: string;
    offset: number;
    max_bytes: number;
  }> = [];
  const result = await readSystemFile(
    "item-opaque-01",
    { maxBytes: 8 },
    async (payload) => {
      assert.equal(payload.component_scope, null);
      requests.push(payload.read);
      return payload.read.offset === 0
        ? {
            reference_id: payload.read.reference_id,
            offset: 0,
            bytes: [1, 2, 3],
            end_of_file: false,
          }
        : {
            reference_id: payload.read.reference_id,
            offset: 3,
            bytes: [4, 5],
            end_of_file: true,
          };
    },
  );

  assert.deepEqual([...result], [1, 2, 3, 4, 5]);
  assert.deepEqual(
    requests.map(({ offset, max_bytes }) => ({ offset, max_bytes })),
    [
      { offset: 0, max_bytes: 8 },
      { offset: 3, max_bytes: 5 },
    ],
  );
});

test("opaque reads enforce total byte limits and cancellation", async () => {
  await assert.rejects(
    () =>
      readSystemFile("item-limit", { maxBytes: 3 }, async (payload) => ({
        reference_id: payload.read.reference_id,
        offset: payload.read.offset,
        bytes: [1, 2, 3],
        end_of_file: false,
      })),
    /exceeds read limit/,
  );

  const controller = new AbortController();
  controller.abort();
  let called = false;
  await assert.rejects(
    () =>
      readSystemFile(
        "item-aborted",
        { signal: controller.signal },
        async (payload) => {
          called = true;
          return {
            reference_id: payload.read.reference_id,
            offset: payload.read.offset,
            bytes: [],
            end_of_file: true,
          };
        },
      ),
    (error: unknown) =>
      error instanceof DOMException && error.name === "AbortError",
  );
  assert.equal(called, false);
});

test("byte sources provide bounded random access without materializing the file", async () => {
  const requests: SystemFilePickerReadRequest[] = [];
  const source = createSystemFileByteSource(
    "item-large-pdf",
    6,
    { maxBytes: SYSTEM_FILE_PICKER_LARGE_SOURCE_MAX_BYTES },
    async (payload) => {
      requests.push(payload);
      const offset = payload.read.offset;
      const bytes = [10, 11, 12, 13, 14, 15].slice(
        offset,
        offset + Math.min(payload.read.max_bytes, 2),
      );
      return {
        reference_id: payload.read.reference_id,
        offset,
        bytes,
        end_of_file: offset + bytes.length === 6,
      };
    },
  );

  assert.equal(source.sizeBytes, 6);
  assert.equal(source.maxRangeBytes, SYSTEM_FILE_BYTE_SOURCE_MAX_RANGE_BYTES);
  assert.deepEqual([...(await source.readRange(2, 3))], [12, 13, 14]);
  assert.deepEqual([...(await source.readRange(5, 4))], [15]);
  assert.deepEqual([...(await source.readRange(6, 1))], []);
  assert.deepEqual(
    requests.map(({ component_scope, read }) => ({ component_scope, read })),
    [
      {
        component_scope: null,
        read: {
          reference_id: "item-large-pdf",
          offset: 2,
          max_bytes: 3,
        },
      },
      {
        component_scope: null,
        read: {
          reference_id: "item-large-pdf",
          offset: 4,
          max_bytes: 1,
        },
      },
      {
        component_scope: null,
        read: {
          reference_id: "item-large-pdf",
          offset: 5,
          max_bytes: 1,
        },
      },
    ],
  );
});

test("byte sources enforce the strict large-file ceiling and immutable size", async () => {
  assert.throws(
    () =>
      createSystemFileByteSource(
        "item-too-large",
        500 * 1024 * 1024,
        { maxBytes: SYSTEM_FILE_PICKER_LARGE_SOURCE_MAX_BYTES },
        async () => {
          throw new Error("unreachable");
        },
      ),
    /invalid system file byte source request/,
  );
  await assert.rejects(
    () =>
      createSystemFileByteSource(
        "item-range",
        SYSTEM_FILE_PICKER_LARGE_SOURCE_MAX_BYTES,
        { maxBytes: SYSTEM_FILE_PICKER_LARGE_SOURCE_MAX_BYTES },
      ).readRange(0, SYSTEM_FILE_BYTE_SOURCE_MAX_RANGE_BYTES + 1),
    /invalid system file byte range request/,
  );

  const changed = createSystemFileByteSource(
    "item-changed",
    4,
    { maxBytes: 4 },
    async (payload) => ({
      reference_id: payload.read.reference_id,
      offset: payload.read.offset,
      bytes: [1, 2],
      end_of_file: true,
    }),
  );
  await assert.rejects(
    () => changed.readRange(0, 4),
    /selected file changed while it was being read/,
  );
});

test("system dialog selection is single-flight across concurrent callers", async () => {
  let resolveFirst: (value: string[] | null) => void = () => {};
  let opened = 0;
  const first = selectSystemFiles(
    request(),
    () =>
      new Promise<string[] | null>((resolve) => {
        opened += 1;
        resolveFirst = resolve;
      }),
    async () => {
      throw new Error("unreachable register");
    },
  );
  await assert.rejects(
    () =>
      selectSystemFiles(
        request(),
        async () => {
          opened += 1;
          return null;
        },
        async () => {
          throw new Error("unreachable register");
        },
      ),
    /system_file_picker\.busy/,
  );
  resolveFirst(null);
  const firstResult = await first;
  assert.equal(firstResult.status, "cancelled");
  assert.equal(opened, 1);

  const after = await selectSystemFiles(
    request(),
    async () => ["C:\\docs\\after.txt"],
    async (payload) => ({
      request_id: payload.request.request_id,
      status: "selected",
      selection_id: "selection-after",
      items: [
        {
          item_ref: "item-after",
          display_name: "after.txt",
          kind: "file",
        },
      ],
      expires_at_unix_ms: 1_750_000_600_000,
    }),
  );
  assert.equal(after.items[0]?.item_ref, "item-after");
});
