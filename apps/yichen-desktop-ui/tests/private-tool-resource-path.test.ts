import assert from "node:assert/strict";
import test from "node:test";
import { privateToolResourcePath } from "../src/platform/private-tool-resource-path.js";

const directory = {
  kind: "directory" as const,
  relative_path: "instances/original/namespace",
};
test("component-relative resource paths expand one declared namespace, never a caller-provided root", () => {
  assert.equal(
    privateToolResourcePath(directory, "head-0.json", "read"),
    "instances/original/namespace/head-0.json",
  );
  assert.equal(
    privateToolResourcePath(directory, "chunks/value.bin", "atomic_replace"),
    "instances/original/namespace/chunks/value.bin",
  );
  assert.equal(
    privateToolResourcePath(directory, "", "list"),
    "instances/original/namespace",
  );
  for (const path of [
    "instances/original/namespace/head-0.json",
    "INSTANCES/ORIGINAL/NAMESPACE/head-0.json",
    "../other",
    "/other",
    "C:/other",
    "other\\file",
    "\u0085other",
    "part/../other",
  ])
    assert.throws(
      () => privateToolResourcePath(directory, path, "read"),
      /resource_path_invalid/,
    );
  assert.throws(
    () =>
      privateToolResourcePath(
        { ...directory, relative_path: "../forged-root" },
        "head-0.json",
        "read",
      ),
    /resource_path_invalid/,
  );
});

test("component-relative File empty SDK paths select the exact file while Directory ordinary root IO is denied", () => {
  const file = {
    kind: "file" as const,
    relative_path: "instances/original/input.txt",
  };
  assert.equal(privateToolResourcePath(file, "", "read"), file.relative_path);
  assert.equal(
    privateToolResourcePath(file, "", "atomic_replace"),
    file.relative_path,
  );
  for (const operation of ["read", "atomic_replace", "delete"] as const)
    assert.throws(
      () => privateToolResourcePath(directory, "", operation),
      /resource_path_invalid/,
    );
  assert.throws(
    () => privateToolResourcePath(file, "child", "read"),
    /resource_path_invalid/,
  );
  assert.throws(
    () => privateToolResourcePath(file, "", "list"),
    /resource_path_invalid/,
  );
});
