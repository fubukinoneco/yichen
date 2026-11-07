type Resource = Readonly<{ kind: "file" | "directory"; relative_path: string }>;
type Operation = "read" | "list" | "atomic_replace" | "delete";
const denied = () =>
  new Error("llm.workbench.private_tool.resource_path_invalid");
function canonical(path: string): boolean {
  return (
    path.length <= 1024 &&
    !path.startsWith("/") &&
    !Array.from(path).some((character) => {
      const code = character.charCodeAt(0);
      return (
        character === "\\" ||
        character === ":" ||
        code < 32 ||
        (code >= 127 && code <= 159)
      );
    }) &&
    (path === "" ||
      path
        .split("/")
        .every((part) => part !== "" && part !== "." && part !== ".."))
  );
}

/** SDK/store paths are resource-relative; native always consumes component-relative paths. */
export function privateToolResourcePath(
  resource: Resource,
  path: string,
  operation: Operation,
): string {
  const root = resource.relative_path;
  if (
    typeof root !== "string" ||
    root === "" ||
    typeof path !== "string" ||
    !canonical(root) ||
    !canonical(path)
  )
    throw denied();
  const rootKey = root.toLowerCase(),
    pathKey = path.toLowerCase();
  if (pathKey === rootKey || pathKey.startsWith(`${rootKey}/`)) throw denied();
  if (resource.kind === "file") {
    if (path !== "" || operation === "list" || operation === "delete")
      throw denied();
    return root;
  }
  if (resource.kind !== "directory" || (path === "" && operation !== "list"))
    throw denied();
  const result = path === "" ? root : `${root}/${path}`;
  if (!canonical(result)) throw denied();
  return result;
}
