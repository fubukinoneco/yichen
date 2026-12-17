import type {
  ResourceManagerLogicFolder,
  ResourceManagerLogicPackageSummary,
  ResourceManagerResourceInfo,
  ResourceManagerResourceItem,
} from "../../../../../.tmp/yichen-contracts/index.js";

export type LocalResourceRowTone = "normal" | "pending" | "stale" | "danger";

export type LocalResourceRowStatus = Readonly<{
  label: string;
  tone: LocalResourceRowTone;
}>;

export function localOverviewFolderLabels(
  folders: readonly ResourceManagerLogicFolder[],
  packages: readonly ResourceManagerLogicPackageSummary[],
): ReadonlyMap<number, string> {
  const definitions = new Map(folders.map((folder) => [folder.folder_id, folder]));
  const paths = new Map<number, string | null>();

  function pathFor(folderId: number): string | null {
    if (paths.has(folderId)) return paths.get(folderId) ?? null;
    const parts: string[] = [];
    const seen = new Set<number>();
    let next: number | null = folderId;
    while (next !== null) {
      const folder: ResourceManagerLogicFolder | undefined = definitions.get(next);
      if (folder === undefined || seen.has(next)) {
        paths.set(folderId, null);
        return null;
      }
      seen.add(next);
      parts.push(folder.name);
      next = folder.parent_folder_id;
    }
    const label = parts.reverse().join(" / ");
    paths.set(folderId, label);
    return label;
  }

  const labels = new Map<number, string>();
  for (const item of packages) {
    const label = item.folder_id === null ? "未分类" : pathFor(item.folder_id);
    if (label !== null) labels.set(item.resource_id, label);
  }
  return labels;
}

export function localOverviewDiskFolder(
  resource: Pick<ResourceManagerResourceInfo, "absolute_folder_path" | "source_issue">,
  item: Pick<ResourceManagerResourceItem, "boundary_kind" | "source_refs"> | null,
): string | null {
  const root = resource.absolute_folder_path;
  if (resource.source_issue !== null || /\p{Cc}/u.test(root)) return null;
  const windows = /^[A-Za-z]:[\\/]/u.test(root) || /^\\\\[^\\]+\\[^\\]+/u.test(root);
  if (!windows && !root.startsWith("/")) return null;
  const separator = windows ? "\\" : "/";
  const packagePath = windows ? root.replaceAll("/", separator) : root;
  if (item === null) return packagePath;
  if (item.boundary_kind !== "single_file" && item.boundary_kind !== "directory") return null;

  // The source label and containing group are display metadata, not paths.
  const refs = item.source_refs.filter(({ role }) => role === "resource_boundary");
  const ref = refs.length === 1 ? refs[0]?.relative_ref : undefined;
  if (ref === undefined) return null;
  if (ref === ".") return item.boundary_kind === "directory" ? packagePath : null;
  const parts = ref.split("/");
  if (parts.some((part) => part === "" || part === "." || part === ".." || /[:\\\p{Cc}]/u.test(part) ||
    (windows && /[<>"|?*]|[. ]$/u.test(part)))) return null;
  if (item.boundary_kind === "single_file") parts.pop();
  if (parts.length === 0) return packagePath;
  return `${packagePath}${packagePath.endsWith(separator) ? "" : separator}${parts.join(separator)}`;
}

function stage2Admissions(resource: ResourceManagerResourceInfo) {
  return resource.stage2_admissions ?? [];
}

export function localResourceRowStatus(
  resource: ResourceManagerResourceInfo,
  itemId: string | null = null,
): LocalResourceRowStatus {
  if (
    resource.source_issue !== null ||
    resource.status === 5 ||
    resource.status === 6 ||
    resource.index_execution?.last_feedback_code ===
      "resource.index_document_invalid"
  ) {
    return { label: "资源项存在错误", tone: "danger" };
  }
  if (resource.status === 3 || resource.update_detected === true) {
    return { label: "资源项过期", tone: "stale" };
  }
  if (
    itemId === null
      ? resource.information_indexed
      : resource.items.find((item) => item.item_id === itemId)
          ?.information_indexed === true
  ) {
    return { label: "信息索引完成", tone: "normal" };
  }

  const admissions = stage2Admissions(resource);
  if (itemId !== null) {
    switch (
      admissions.find((admission) => admission.item_id === itemId)?.status
    ) {
      case "eligible":
        return { label: "事实索引完成", tone: "normal" };
      case "historical_terminal":
        return {
          label: "历史事实可读，不能进入信息索引",
          tone: "pending",
        };
      case "publication_invalid":
        return { label: "事实发布记录无效", tone: "danger" };
      case "identity_incomplete":
        return { label: "事实身份未完成", tone: "pending" };
      case "classification_unresolved":
        return { label: "事实分类未完成", tone: "pending" };
      case "facts_not_published":
        return { label: "未索引", tone: "pending" };
      default:
        return { label: "索引资格待刷新", tone: "pending" };
    }
  }

  const eligibleItemCount = admissions.filter(
    (admission) => admission.status === "eligible",
  ).length;
  if (
    admissions.some((admission) => admission.status === "publication_invalid")
  ) {
    return { label: "事实发布记录无效", tone: "danger" };
  }
  if (eligibleItemCount > 0) {
    return eligibleItemCount === resource.items.length
      ? { label: "事实索引完成", tone: "normal" }
      : { label: "部分资源项已完成", tone: "pending" };
  }
  if (
    admissions.some((admission) => admission.status === "historical_terminal")
  ) {
    return {
      label: "历史事实可读，不能进入信息索引",
      tone: "pending",
    };
  }
  if (
    admissions.some((admission) => admission.status === "identity_incomplete")
  ) {
    return { label: "事实身份未完成", tone: "pending" };
  }
  if (
    admissions.some(
      (admission) => admission.status === "classification_unresolved",
    )
  ) {
    return { label: "事实分类未完成", tone: "pending" };
  }
  if (
    resource.index_stage.receipts.facts !== null ||
    resource.index_stage.fact_snapshot !== null
  ) {
    return { label: "索引资格待刷新", tone: "pending" };
  }
  return { label: "未索引", tone: "pending" };
}
