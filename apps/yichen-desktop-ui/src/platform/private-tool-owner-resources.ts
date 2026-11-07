import { privateToolResourcePath } from "./private-tool-resource-path.js";

/** Native-captured historical shape. It is not a grant or a callable capability. */
export type ComponentWorkbenchCapturedOwnerResource = Readonly<{
  resource_ref: string;
  kind: "file" | "directory";
  relative_path: string;
  operations: readonly ("read" | "list" | "atomic_replace" | "delete")[];
}>;

export function isPrivateToolCapturedOwnerResources(
  value: unknown,
): value is readonly ComponentWorkbenchCapturedOwnerResource[] {
  if (!Array.isArray(value) || value.length > 32) return false;
  const refs = new Set<string>();
  for (const item of value) {
    if (
      item === null ||
      typeof item !== "object" ||
      Array.isArray(item) ||
      Object.keys(item).length !== 4 ||
      !["resource_ref", "kind", "relative_path", "operations"].every((key) =>
        Object.hasOwn(item, key),
      ) ||
      typeof item.resource_ref !== "string" ||
      !/^[A-Za-z0-9][A-Za-z0-9._:@-]{0,191}$/u.test(item.resource_ref) ||
      refs.has(item.resource_ref) ||
      (item.kind !== "file" && item.kind !== "directory") ||
      typeof item.relative_path !== "string" ||
      !Array.isArray(item.operations) ||
      item.operations.length < 1 ||
      item.operations.length > 4 ||
      new Set(item.operations).size !== item.operations.length ||
      !item.operations.every(
        (operation: unknown) =>
          typeof operation === "string" &&
          ["read", "list", "atomic_replace", "delete"].includes(operation),
      ) ||
      (item.kind === "file" &&
        (item.operations.includes("list") ||
          item.operations.includes("delete"))) ||
      (item.operations.includes("delete") && !item.operations.includes("read"))
    )
      return false;
    try {
      privateToolResourcePath(item, "", item.kind === "file" ? "read" : "list");
    } catch {
      return false;
    }
    refs.add(item.resource_ref);
  }
  return true;
}
