import type { FrameworkOutputDeliveryState } from "./framework-conversation-state.js";

export function FrameworkOutputDeliveryNotice({
  complete,
  contentComplete,
  deliveryStatus,
  errorCode,
}: FrameworkOutputDeliveryState) {
  if (complete) return null;
  const failed = deliveryStatus === "failed";
  const uncertain = deliveryStatus === "publication_uncertain";
  const label = failed
    ? "回复送达失败。"
    : uncertain
      ? "回复送达未确认。"
      : deliveryStatus === "delivered"
        ? "回复内容尚未完整加载。"
        : contentComplete
          ? "完整投递未确认。"
          : "已显示部分内容，完整投递未确认。";
  return (
    <small
      className="conversation-module__output-delivery"
      data-delivery-status={deliveryStatus ?? "unconfirmed"}
      role={failed || uncertain ? "alert" : "status"}
    >
      {label}
      {(failed || uncertain) && !contentComplete ? "已显示部分内容。" : null}
      {errorCode ? `（${errorCode}）` : null}
    </small>
  );
}
