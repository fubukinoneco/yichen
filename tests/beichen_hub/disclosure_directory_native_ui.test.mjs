import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

const source = readFileSync(new URL("../../core/beichen_hub/native_ui/sequence.js", import.meta.url), "utf8");
const context = vm.createContext({});
vm.runInContext(source + "\nglobalThis.buildTree = buildSequenceCapabilityTree;", context);
const buildTree = (value, query = "") => JSON.parse(JSON.stringify(context.buildTree(value, query)));
const group = (package_id, display_name, parent_package_id = null, directory_order) => ({
  package_id, display_name, parent_package_id, directory_order, description: "Reference group",
});
const tool = (capability_id, display_name, package_id, directory_order, behavior_path = []) => ({
  capability_id, display_name, package_id, directory_order, behavior_path,
  llm_name: capability_id.replaceAll(".", "_"), definition_hash: "a".repeat(64),
  execution_package_id: "beichen.tools.authored", canonical_action_ref: "workspace.read",
});

test("native tree consumes projected directory order, membership and renamed paths without changing tool identity", () => {
  const reader = tool("user.tools.reader", "Zulu reader", "user.directory.nested", 0, ["Final Hub", "Nested", "Zulu reader"]);
  const leaf = tool("engineering.fs.read_text", "Alpha leaf", "user.directory.nested", 1, ["Final Hub", "Nested", "Alpha leaf"]);
  const value = { tool_system: { registry: {
    packages: [group("user.directory.other", "Alpha other", null, 1),
      group("user.directory.hub", "Final Hub", null, 0), group("user.directory.nested", "Nested", "user.directory.hub", 2)],
    tools: [leaf, reader, tool("synthetic.other", "Other", "user.directory.other", 2)],
  } }, protocols: [{ protocol_id: "synthetic.ability", protocol_name: "Existing ability", version: "1" }] };
  const tree = buildTree(value);
  assert.deepEqual(tree.filter((node) => node.id.startsWith("user.directory.")).map((node) => node.id),
    ["user.directory.hub", "user.directory.other"]);
  const nested = tree.find((node) => node.id === "user.directory.hub").children[0];
  assert.equal(nested.id, "user.directory.nested");
  assert.deepEqual(nested.tools.map((item) => item.capability_id), ["user.tools.reader", "engineering.fs.read_text"]);
  assert.equal(nested.tools[0].definition_hash, reader.definition_hash);
  assert.equal(nested.tools[0].execution_package_id, "beichen.tools.authored");
  assert.equal(nested.tools[0].canonical_action_ref, "workspace.read");
  assert.deepEqual(tree.find((node) => node.id === "sequence.protocols").protocols, value.protocols);
  const filtered = buildTree(value, "Final Hub");
  assert.ok(filtered.some((node) => node.id === "user.directory.hub"));
  assert.ok(!buildTree(value, "old disclosure label").some((node) => node.id === "user.directory.hub"));
});

test("historical payloads without directory metadata keep existing alphabetical order", () => {
  const value = { tool_system: { registry: {
    packages: [group("user.directory.z", "Zulu"), group("user.directory.a", "Alpha")],
    tools: [tool("user.tools.z", "Zulu tool", "user.directory.a"), tool("user.tools.a", "Alpha tool", "user.directory.a")],
  } } };
  const tree = buildTree(value);
  assert.deepEqual(tree.map((node) => node.id), ["user.directory.a", "user.directory.z"]);
  assert.deepEqual(tree[0].tools.map((item) => item.capability_id), ["user.tools.a", "user.tools.z"]);
});

test("native rendering cannot resurrect a stale saved reference omitted by the registry projection", () => {
  const value = { tool_system: { registry: {
    packages: [group("user.directory.active", "Active", null, 0)],
    tools: [tool("synthetic.live", "Live", "user.directory.active", 0)],
    disclosure_directory: { revision: 4, tools: [{ capability_id: "synthetic.withdrawn", package_id: "user.directory.active" }] },
  } } };
  const tree = buildTree(value);
  assert.deepEqual(tree[0].tools.map((item) => item.capability_id), ["synthetic.live"]);
});
