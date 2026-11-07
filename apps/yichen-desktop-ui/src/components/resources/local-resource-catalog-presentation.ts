import type { ResourceManagerResourceInfo } from "../../../../../.tmp/yichen-contracts/index.js";

export type LocalResourceRowTone = "normal" | "pending" | "stale" | "danger";

export type LocalResourceRowStatus = Readonly<{
  label: string;
  tone: LocalResourceRowTone;
}>;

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
