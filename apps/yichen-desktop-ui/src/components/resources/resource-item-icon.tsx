import {
  Archive,
  CircleHelp,
  Clapperboard,
  FileText,
  Music2,
} from "lucide-react";
import {
  type CSSProperties,
  useEffect,
  useMemo,
  useRef,
  useState,
} from "react";

import type { ResourceManagerItemIconDescriptor as ResourceManagerItemIconDescriptorContract } from "../../../../../.tmp/yichen-contracts/index.js";
import type {
  ResourceManagerLocalItemIconPreviewRequest,
  ResourceManagerLocalItemIconPreviewResult,
  ResourceManagerRuntimePort,
} from "../../platform/resource-manager-runtime.js";
import "./resource-item-icon.css";

export const RESOURCE_ITEM_ICON_FALLBACK_KINDS = [
  "music",
  "video",
  "text",
  "archive",
  "unknown",
] as const satisfies readonly ResourceItemIconFallbackKind[];

export type ResourceItemIconFallbackKind =
  ResourceManagerItemIconDescriptorContract["fallback_kind"];
export type ResourceItemIconDescriptor =
  ResourceManagerItemIconDescriptorContract;

type ResourceItemIconSource = Readonly<{
  icon: ResourceItemIconDescriptor;
}>;

type IconPreviewRuntimeState = {
  failed: Set<string>;
  inflight: Map<string, Promise<ResourceManagerLocalItemIconPreviewResult>>;
};

const previewStateByRuntime = new WeakMap<
  ResourceManagerRuntimePort,
  IconPreviewRuntimeState
>();
const MAX_REMEMBERED_PREVIEW_FAILURES = 256;

function previewStateFor(
  runtime: ResourceManagerRuntimePort,
): IconPreviewRuntimeState {
  const existing = previewStateByRuntime.get(runtime);
  if (existing !== undefined) return existing;
  const state: IconPreviewRuntimeState = {
    failed: new Set(),
    inflight: new Map(),
  };
  previewStateByRuntime.set(runtime, state);
  return state;
}

function iconKey(
  entryId: string,
  itemId: string,
  presentationRevision: number,
): string {
  return `${entryId}\0${itemId}\0${presentationRevision}`;
}

function validPresentationRevision(value: unknown): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
}

function isResourceItemIconDescriptor(
  value: unknown,
): value is ResourceItemIconDescriptor {
  if (value === null || typeof value !== "object") return false;
  const candidate = value as Partial<ResourceItemIconDescriptor>;
  return (
    typeof candidate.has_custom_icon === "boolean" &&
    validPresentationRevision(candidate.presentation_revision) &&
    typeof candidate.fallback_kind === "string" &&
    (RESOURCE_ITEM_ICON_FALLBACK_KINDS as readonly string[]).includes(
      candidate.fallback_kind,
    )
  );
}

/**
 * The descriptor is authoritative presentation data from the resource
 * manager. No filename or MIME guessing belongs in this component.
 */
export function resourceItemIconDescriptor(
  source: unknown,
  override?: unknown,
): ResourceItemIconDescriptor {
  const descriptor =
    override ??
    (source !== null && typeof source === "object"
      ? (source as Partial<ResourceItemIconSource>).icon
      : undefined);
  if (isResourceItemIconDescriptor(descriptor)) return descriptor;
  return {
    fallback_kind: "unknown",
    has_custom_icon: false,
    presentation_revision: 0,
  };
}

export function clearResourceItemIconPreviewFailure(
  runtime: ResourceManagerRuntimePort,
  entryId: string,
  itemId: string,
  presentationRevision: number,
): void {
  previewStateFor(runtime).failed.delete(
    iconKey(entryId, itemId, presentationRevision),
  );
}

function rememberPreviewFailure(
  state: IconPreviewRuntimeState,
  key: string,
): void {
  if (state.failed.has(key)) return;
  if (state.failed.size >= MAX_REMEMBERED_PREVIEW_FAILURES) {
    const oldest = state.failed.values().next().value;
    if (oldest !== undefined) state.failed.delete(oldest);
  }
  state.failed.add(key);
}

function isSafeImageMediaType(value: string): boolean {
  return /^image\/[a-z0-9.+-]+$/u.test(value);
}

function isBase64(value: string): boolean {
  return (
    value.length > 0 &&
    value.length <= 16 * 1024 * 1024 * 2 &&
    /^(?:[A-Za-z0-9+/]{4})*(?:[A-Za-z0-9+/]{2}==|[A-Za-z0-9+/]{3}=)?$/u.test(
      value,
    )
  );
}

function loadPreview(
  runtime: ResourceManagerRuntimePort,
  state: IconPreviewRuntimeState,
  key: string,
  request: ResourceManagerLocalItemIconPreviewRequest,
): Promise<ResourceManagerLocalItemIconPreviewResult> {
  const existing = state.inflight.get(key);
  if (existing !== undefined) return existing;
  const pending = runtime
    .previewLocalItemIcon(request)
    .then((result) => {
      if (
        result.presentation_revision !==
          request.expected_presentation_revision ||
        !isSafeImageMediaType(result.media_type) ||
        !isBase64(result.bytes_base64)
      ) {
        throw new Error("resource.manager_item_icon_preview_invalid");
      }
      return result;
    })
    .catch((error: unknown) => {
      rememberPreviewFailure(state, key);
      throw error;
    })
    .finally(() => {
      if (state.inflight.get(key) === pending) state.inflight.delete(key);
    });
  state.inflight.set(key, pending);
  return pending;
}

function fallbackIcon(kind: ResourceItemIconFallbackKind, size: number) {
  const props = {
    size,
    strokeWidth: 1.8,
    "aria-hidden": true,
  } as const;
  switch (kind) {
    case "music":
      return <Music2 {...props} />;
    case "video":
      return <Clapperboard {...props} />;
    case "text":
      return <FileText {...props} />;
    case "archive":
      return <Archive {...props} />;
    case "unknown":
      return <CircleHelp {...props} />;
  }
}

export function ResourceItemIcon({
  descriptor,
  runtime,
  entryId,
  itemId,
  size = 20,
  refreshKey = 0,
  className,
}: Readonly<{
  descriptor: ResourceItemIconDescriptor;
  runtime?: ResourceManagerRuntimePort;
  entryId?: string | null;
  itemId?: string | null;
  size?: number;
  refreshKey?: number;
  className?: string;
}>) {
  const iconElementRef = useRef<HTMLSpanElement | null>(null);
  const key = useMemo(
    () =>
      entryId !== null &&
      entryId !== undefined &&
      itemId !== null &&
      itemId !== undefined
        ? iconKey(entryId, itemId, descriptor.presentation_revision)
        : null,
    [descriptor.presentation_revision, entryId, itemId],
  );
  const [preview, setPreview] = useState<string | null>(null);
  const [failed, setFailed] = useState(false);
  const [isVisible, setIsVisible] = useState(false);

  useEffect(() => {
    const element = iconElementRef.current;
    if (element === null) return;
    if (typeof IntersectionObserver === "undefined") {
      setIsVisible(true);
      return;
    }
    const observer = new IntersectionObserver((entries) => {
      if (entries.some((entry) => entry.isIntersecting)) {
        setIsVisible(true);
        observer.disconnect();
      }
    });
    observer.observe(element);
    return () => observer.disconnect();
  }, []);

  useEffect(() => {
    const state = runtime === undefined ? null : previewStateFor(runtime);
    if (
      key !== null &&
      refreshKey > 0 &&
      runtime !== undefined &&
      entryId !== null &&
      entryId !== undefined &&
      itemId !== null &&
      itemId !== undefined
    ) {
      clearResourceItemIconPreviewFailure(
        runtime,
        entryId,
        itemId,
        descriptor.presentation_revision,
      );
    }
    if (
      key === null ||
      !isVisible ||
      runtime === undefined ||
      entryId === null ||
      entryId === undefined ||
      itemId === null ||
      itemId === undefined ||
      !descriptor.has_custom_icon ||
      state === null ||
      state.failed.has(key)
    ) {
      setPreview(null);
      setFailed(key !== null && state?.failed.has(key) === true);
      return;
    }
    const controller = new AbortController();
    let active = true;
    setPreview(null);
    setFailed(false);
    void loadPreview(runtime, state, key, {
      entry_id: entryId,
      item_id: itemId,
      expected_presentation_revision: descriptor.presentation_revision,
    })
      .then((result) => {
        if (!active || controller.signal.aborted) return;
        setPreview(`data:${result.media_type};base64,${result.bytes_base64}`);
      })
      .catch(() => {
        if (!active || controller.signal.aborted) return;
        setFailed(true);
      });
    return () => {
      active = false;
      controller.abort();
    };
  }, [
    descriptor.has_custom_icon,
    descriptor.presentation_revision,
    entryId,
    itemId,
    isVisible,
    key,
    refreshKey,
    runtime,
  ]);

  const classes = [
    "resource-item-icon",
    `resource-item-icon--${descriptor.fallback_kind}`,
    preview === null ? "" : "resource-item-icon--custom",
    failed ? "resource-item-icon--fallback" : "",
    className ?? "",
  ]
    .filter(Boolean)
    .join(" ");
  return (
    <span
      className={classes}
      aria-hidden="true"
      ref={iconElementRef}
      style={
        {
          "--resource-item-icon-size": `${Math.max(14, size)}px`,
        } as CSSProperties
      }
    >
      {preview === null ? (
        fallbackIcon(descriptor.fallback_kind, Math.max(12, size - 2))
      ) : (
        <img
          src={preview}
          alt=""
          draggable={false}
          onError={() => {
            if (runtime !== undefined && key !== null) {
              rememberPreviewFailure(previewStateFor(runtime), key);
            }
            setPreview(null);
            setFailed(true);
          }}
        />
      )}
    </span>
  );
}
