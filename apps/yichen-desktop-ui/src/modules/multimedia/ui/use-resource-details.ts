import { useEffect, useState } from "react";
import { resourceKey, type InstanceSnapshot } from "../contracts.js";
import type { MultimediaResourceDetail, MultimediaResourceDetailsPort } from "../resource-details.js";
import type { ResourceInspection } from "./types.js";

export function formatResourceUpdatedAt(value: number | null): string {
  return value !== null && Number.isSafeInteger(value) && value > 0 && value <= 8_640_000_000_000_000
    ? new Date(value).toLocaleString("zh-CN", { hour12: false }) : "未知";
}

export function inspectionResource(instance: InstanceSnapshot, inspection?: ResourceInspection | null) {
  const current = instance.current;
  // A catalog/history row is not a resolved source or a grant to acquire one.
  return current && (!inspection || resourceKey(current.ref) === resourceKey(inspection.ref)) ? current : null;
}

export function useResourceDetails(instance: InstanceSnapshot, port?: MultimediaResourceDetailsPort | undefined, current = instance.current) {
  const key = current ? JSON.stringify([instance.id, instance.generation ?? 0, resourceKey(current.ref), current.revision]) : "";
  const [request, refresh] = useState(0);
  const [state, setState] = useState<{ key: string; loading: boolean; value: MultimediaResourceDetail | null; error: string | null }>(
    { key: "", loading: false, value: null, error: null });
  useEffect(() => {
    const controller = new AbortController();
    if (!current || !current.revision.trim() || !port || current.ref.kind === "preview") {
      setState({ key, loading: false, value: null, error: null });
      return () => controller.abort();
    }
    setState({ key, loading: true, value: null, error: null });
    void Promise.resolve().then(() => port.load(current, controller.signal)).then(value => {
      if (controller.signal.aborted) return;
      if (resourceKey(value.ref) !== resourceKey(current.ref) || value.sourceRevision !== current.revision) {
        setState({ key, loading: false, value: null, error: "资源资料与所选来源不一致，请刷新重试" });
      } else setState({ key, loading: false, value, error: null });
    }, () => {
      if (!controller.signal.aborted) setState({ key, loading: false, value: null, error: "资源资料未能读取，请刷新重试" });
    });
    return () => controller.abort();
  }, [key, port, request]);
  return { ...(state.key === key ? state : { key, loading: false, value: null, error: null }),
    refresh: () => refresh(value => value + 1),
    connected: Boolean(current?.revision.trim() && current.ref.kind !== "preview" && port),
  };
}
