import { AlertTriangle, Inbox } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";

import type {
  ResourceReviewCursor,
  ResourceReviewDetail,
  ResourceReviewDraftPayload,
  ResourceReviewEventCursor,
  ResourceReviewEventPage,
  ResourceReviewHeader,
  ResourceReviewInvalidEntry,
  ResourceReviewListFilter,
  ResourceReviewPage,
  ResourceReviewStage,
  ResourceStage2InformationReviewDraft,
} from "../../../../../.tmp/yichen-contracts/index.js";
import { DesktopRuntimeError } from "../../platform/ipc-client.js";
import type { ResourceManagerRuntimePort } from "../../platform/resource-manager-runtime.js";
import { ResourceReviewEventsView } from "./resource-review-events-view.js";
import {
  type ResourceReviewDirectoryEntry,
  ResourceReviewQueueView,
  resourceReviewDefaultFilter,
  resourceReviewQuarantineBlockedReason,
} from "./resource-review-queue-view.js";
import {
  type ResourceStage2ReviewDetail,
  ResourceStage2ReviewView,
  resourceStage2ReviewNormalizeDraft,
  resourceStage2ReviewRedCellCount,
  resourceStage2ReviewWorkingDraft,
} from "./resource-stage2-review-view.js";
import "./resource-review-controller.css";

const REVIEW_CLAIM_LEASE_MS = 15 * 60 * 1_000;
const REVIEW_DRAFT_AUTOSAVE_MS = 1_200;
const REVIEW_EVENT_PAGE_SIZE = 50;
const REVIEW_DRAFT_RECOVERY_PREFIX = "yichen.resource-review-draft.v1";

export async function resourceReviewBatchQuerySha256(
  filter: ResourceReviewListFilter,
  stage: ResourceReviewStage,
): Promise<string> {
  const canonical = JSON.stringify({
    stages: [stage],
    states: [...filter.states].sort(),
    resource_id: filter.resource_id,
    item_id: filter.item_id,
    classification_id: filter.classification_id,
    pipeline_id: filter.pipeline_id,
    claimed_by: filter.claimed_by,
    has_anomaly: filter.has_anomaly,
  });
  const subtle = globalThis.crypto?.subtle;
  if (!subtle) throw new Error("resource.review.batch_digest_unavailable");
  const digest = new Uint8Array(
    await subtle.digest("SHA-256", new TextEncoder().encode(canonical)),
  );
  return [...digest].map((byte) => byte.toString(16).padStart(2, "0")).join("");
}

function isResourceReviewConflict(error: unknown): boolean {
  return (
    error instanceof DesktopRuntimeError &&
    (error.code === "resource.review.revision_conflict" ||
      error.code === "resource.review.state_conflict")
  );
}

type ResourceReviewDraftRecovery = Readonly<{
  schema_version: 1;
  review_id: string;
  candidate_sha256: string;
  base_draft_revision: number;
  saved_at_unix_ms: number;
  payload: ResourceReviewDraftPayload;
}>;

export type ResourceReviewControllerProps = Readonly<{
  runtime: ResourceManagerRuntimePort;
  stage: "stage2";
  resourceDirectory?: readonly ResourceReviewDirectoryEntry[];
  currentActorId?: string | null;
  onDirtyChange?: (dirty: boolean) => void;
  onMutation?: () => void | Promise<void>;
}>;

export function resourceReviewDraftRecoveryKey(
  header: Pick<ResourceReviewHeader, "review_id" | "candidate_sha256">,
): string {
  return `${REVIEW_DRAFT_RECOVERY_PREFIX}:${header.review_id}:${header.candidate_sha256}`;
}

function readResourceReviewDraftRecovery(
  header: ResourceReviewHeader,
): ResourceReviewDraftRecovery | null {
  if (typeof window === "undefined") return null;
  try {
    const raw = window.localStorage.getItem(
      resourceReviewDraftRecoveryKey(header),
    );
    if (raw === null) return null;
    const parsed = JSON.parse(raw) as Partial<ResourceReviewDraftRecovery>;
    if (
      parsed.schema_version !== 1 ||
      parsed.review_id !== header.review_id ||
      parsed.candidate_sha256 !== header.candidate_sha256 ||
      typeof parsed.base_draft_revision !== "number" ||
      parsed.payload === null ||
      typeof parsed.payload !== "object"
    ) {
      return null;
    }
    return parsed as ResourceReviewDraftRecovery;
  } catch {
    return null;
  }
}

function writeResourceReviewDraftRecovery(
  header: ResourceReviewHeader,
  payload: ResourceReviewDraftPayload,
): void {
  if (typeof window === "undefined") return;
  try {
    const recovery: ResourceReviewDraftRecovery = {
      schema_version: 1,
      review_id: header.review_id,
      candidate_sha256: header.candidate_sha256,
      base_draft_revision: header.draft_revision,
      saved_at_unix_ms: Date.now(),
      payload,
    };
    window.localStorage.setItem(
      resourceReviewDraftRecoveryKey(header),
      JSON.stringify(recovery),
    );
  } catch {
    // Server draft CAS remains authoritative when local recovery is unavailable.
  }
}

function clearResourceReviewDraftRecovery(header: ResourceReviewHeader): void {
  if (typeof window === "undefined") return;
  try {
    window.localStorage.removeItem(resourceReviewDraftRecoveryKey(header));
  } catch {
    // A failed cleanup must not change the review decision.
  }
}

export function resourceReviewMergePage<T extends { entries: unknown[] }>(
  current: T | null,
  next: T,
  key: (entry: T["entries"][number]) => string,
): T {
  if (current === null) return next;
  const entries = [...current.entries, ...next.entries];
  const seen = new Set<string>();
  return {
    ...next,
    entries: entries.filter((entry) => {
      const entryKey = key(entry);
      if (seen.has(entryKey)) return false;
      seen.add(entryKey);
      return true;
    }),
  };
}

export function resourceReviewFullCas(header: ResourceReviewHeader) {
  return {
    expected_revision: header.revision,
    expected_draft_revision: header.draft_revision,
    expected_decision_revision: header.decision_revision,
    expected_publication_revision: header.publication_revision,
  } as const;
}

export function resourceReviewEditLockReason(
  header: ResourceReviewHeader,
  currentActorId: string | null,
  nowUnixMs = Date.now(),
): string | null {
  if (header.state !== "pending") return null;
  if (header.claimed_by === null)
    return "请先领取审核记录，再编辑或执行审核决定。";
  if (
    header.claim_expires_at_unix_ms === null ||
    header.claim_expires_at_unix_ms <= nowUnixMs
  ) {
    return "审核领取已过期，请重新领取后继续编辑。";
  }
  if (currentActorId === null || header.claimed_by !== currentActorId) {
    return `审核记录已由 ${header.claimed_by} 领取。`;
  }
  return null;
}

export function resourceStage2NeedsAutomaticLease(
  header: ResourceReviewHeader,
  nowUnixMs = Date.now(),
): boolean {
  return (
    header.stage === "stage2" &&
    header.state === "pending" &&
    (header.claimed_by === null ||
      header.claim_expires_at_unix_ms === null ||
      header.claim_expires_at_unix_ms <= nowUnixMs)
  );
}

export function resourceStage2EditLockReason(
  header: ResourceReviewHeader,
  currentActorId: string | null,
  nowUnixMs = Date.now(),
): string | null {
  return resourceReviewEditLockReason(header, currentActorId, nowUnixMs) ===
    null
    ? null
    : "当前审核记录正在处理中，请稍后刷新。";
}

export async function resourceStage2SaveThenPublish<T>(
  dirty: boolean,
  header: ResourceReviewHeader,
  save: () => Promise<ResourceReviewHeader | null>,
  publish: (publishHeader: ResourceReviewHeader) => Promise<T>,
): Promise<T | null> {
  const publishHeader = dirty ? await save() : header;
  return publishHeader === null ? null : publish(publishHeader);
}

function isStage2Detail(
  detail: ResourceReviewDetail,
): detail is ResourceStage2ReviewDetail {
  return detail.payload.kind === "stage2_information";
}

function reviewFailureMessage(action: string, error: unknown): string {
  return error instanceof DesktopRuntimeError
    ? `${action}失败（${error.code}）`
    : `${action}失败`;
}

function updateHeaderInPage(
  page: ResourceReviewPage | null,
  header: ResourceReviewHeader,
): ResourceReviewPage | null {
  if (page === null) return null;
  return {
    ...page,
    entries: page.entries.map((entry) =>
      entry.review_id === header.review_id ? header : entry,
    ),
  };
}

export function ResourceReviewController({
  runtime,
  stage,
  resourceDirectory = [],
  currentActorId: authenticatedActorId = null,
  onDirtyChange,
  onMutation,
}: ResourceReviewControllerProps) {
  const [filter, setFilter] = useState<ResourceReviewListFilter>(() =>
    resourceReviewDefaultFilter(stage),
  );
  const [page, setPage] = useState<ResourceReviewPage | null>(null);
  const [selectedDetail, setSelectedDetail] =
    useState<ResourceReviewDetail | null>(null);
  const [stage2Draft, setStage2Draft] =
    useState<ResourceStage2InformationReviewDraft | null>(null);
  const [draftDirty, setDraftDirty] = useState(false);
  const [events, setEvents] = useState<ResourceReviewEventPage | null>(null);
  const [claimedActorId, setClaimedActorId] = useState<string | null>(null);
  const [queueLoading, setQueueLoading] = useState(false);
  const [detailLoading, setDetailLoading] = useState(false);
  const [eventsLoading, setEventsLoading] = useState(false);
  const [busyReviewId, setBusyReviewId] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [eventsError, setEventsError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const selectedReviewIdRef = useRef<string | null>(null);
  const draftDirtyRef = useRef(false);
  const draftChangeVersionRef = useRef(0);
  const resumeRefreshInFlightRef = useRef(false);
  const autoSaveAttemptRef = useRef<string | null>(null);
  const currentActorId = authenticatedActorId ?? claimedActorId;

  useEffect(() => {
    draftDirtyRef.current = draftDirty;
  }, [draftDirty]);

  useEffect(() => {
    onDirtyChange?.(draftDirty);
  }, [draftDirty, onDirtyChange]);

  useEffect(
    () => () => {
      onDirtyChange?.(false);
    },
    [onDirtyChange],
  );

  useEffect(() => {
    if (!draftDirty || typeof window === "undefined") return;
    const preventUnsafeClose = (event: BeforeUnloadEvent) => {
      event.preventDefault();
      event.returnValue = "";
    };
    window.addEventListener("beforeunload", preventUnsafeClose);
    return () => window.removeEventListener("beforeunload", preventUnsafeClose);
  }, [draftDirty]);

  useEffect(() => {
    setFilter((current) =>
      current.stages.length === 1 && current.stages[0] === stage
        ? current
        : resourceReviewDefaultFilter(stage),
    );
    selectedReviewIdRef.current = null;
    setSelectedDetail(null);
    setStage2Draft(null);
    setDraftDirty(false);
    setEvents(null);
  }, [stage]);

  useEffect(() => {
    let active = true;
    setQueueLoading(true);
    setError(null);
    void runtime
      .listResourceReviews({ ...filter, stages: [stage], before: null })
      .then((loaded) => {
        if (!active) return;
        setPage(loaded);
      })
      .catch((loadError: unknown) => {
        if (active) setError(reviewFailureMessage("审核队列读取", loadError));
      })
      .finally(() => {
        if (active) setQueueLoading(false);
      });
    return () => {
      active = false;
    };
  }, [filter, runtime, stage]);

  async function refreshQueue(): Promise<void> {
    setQueueLoading(true);
    setError(null);
    try {
      const loaded = await runtime.listResourceReviews({
        ...filter,
        stages: [stage],
        before: null,
      });
      setPage(loaded);
    } catch (loadError) {
      setError(reviewFailureMessage("审核队列读取", loadError));
    } finally {
      setQueueLoading(false);
    }
  }

  async function loadMore(cursor: ResourceReviewCursor): Promise<void> {
    if (queueLoading) return;
    setQueueLoading(true);
    setError(null);
    try {
      const loaded = await runtime.listResourceReviews({
        ...filter,
        stages: [stage],
        before: cursor,
      });
      setPage((current) =>
        current === null
          ? loaded
          : {
              ...resourceReviewMergePage(
                current,
                loaded,
                (entry) => entry.review_id,
              ),
              invalid_entries: [
                ...(current.invalid_entries ?? []),
                ...(loaded.invalid_entries ?? []),
              ].filter(
                (entry, index, entries) =>
                  entries.findIndex(
                    (candidate) => candidate.invalid_id === entry.invalid_id,
                  ) === index,
              ),
            },
      );
    } catch (loadError) {
      setError(reviewFailureMessage("审核队列分页读取", loadError));
    } finally {
      setQueueLoading(false);
    }
  }

  function installDetail(detail: ResourceReviewDetail): void {
    selectedReviewIdRef.current = detail.header.review_id;
    setSelectedDetail(detail);
    setPage((current) => updateHeaderInPage(current, detail.header));
    const recovered = readResourceReviewDraftRecovery(detail.header);
    if (isStage2Detail(detail)) {
      const recoveredDraft =
        recovered?.payload.kind === "stage2_information"
          ? recovered.payload.payload
          : null;
      setStage2Draft(
        recoveredDraft === null
          ? resourceStage2ReviewWorkingDraft(detail)
          : resourceStage2ReviewNormalizeDraft(recoveredDraft),
      );
      setDraftDirty(
        recoveredDraft !== null || detail.payload.payload.draft === null,
      );
    }
  }

  async function loadEvents(reviewId: string): Promise<void> {
    setEventsLoading(true);
    setEventsError(null);
    try {
      const loaded = await runtime.listResourceReviewEvents({
        review_id: reviewId,
        page_size: REVIEW_EVENT_PAGE_SIZE,
        after: null,
      });
      if (selectedReviewIdRef.current === reviewId) setEvents(loaded);
    } catch (loadError) {
      if (selectedReviewIdRef.current === reviewId) {
        setEventsError(reviewFailureMessage("审核事件读取", loadError));
      }
    } finally {
      if (selectedReviewIdRef.current === reviewId) setEventsLoading(false);
    }
  }

  function refreshEventsIfSelected(reviewId: string): void {
    if (selectedReviewIdRef.current === reviewId) void loadEvents(reviewId);
  }

  async function flushDraftBeforeSelectionChange(): Promise<boolean> {
    if (!draftDirtyRef.current || selectedDetail === null) return true;
    if (isStage2Detail(selectedDetail) && stage2Draft !== null) {
      return (await saveStage2Draft(stage2Draft)) !== null;
    }
    return false;
  }

  async function select(header: ResourceReviewHeader): Promise<void> {
    if (
      selectedReviewIdRef.current !== null &&
      selectedReviewIdRef.current !== header.review_id &&
      draftDirtyRef.current
    ) {
      const saved = await flushDraftBeforeSelectionChange();
      if (
        !saved &&
        !window.confirm(
          selectedDetail !== null && isStage2Detail(selectedDetail)
            ? "当前单格修改未能保存到服务端，已保留在本机恢复区。仍要切换审核记录吗？"
            : "当前草稿未能保存到服务端，已保留在本机恢复区。仍要切换审核记录吗？",
        )
      ) {
        return;
      }
    }
    draftChangeVersionRef.current += 1;
    autoSaveAttemptRef.current = null;
    selectedReviewIdRef.current = header.review_id;
    setDetailLoading(true);
    setSelectedDetail(null);
    setStage2Draft(null);
    setDraftDirty(false);
    setError(null);
    setNotice(null);
    setEvents(null);
    try {
      let detail = await runtime.loadResourceReviewDetail({
        review_id: header.review_id,
      });
      if (selectedReviewIdRef.current !== header.review_id) return;
      if (detail.header.stage !== stage) {
        throw new Error("resource.review.stage_mismatch");
      }
      if (
        isStage2Detail(detail) &&
        resourceStage2NeedsAutomaticLease(detail.header)
      ) {
        const leasedHeader = await runtime.claimResourceReview({
          review_id: detail.header.review_id,
          expected_revision: detail.header.revision,
          lease_duration_ms: REVIEW_CLAIM_LEASE_MS,
        });
        setClaimedActorId(leasedHeader.claimed_by);
        detail = { ...detail, header: leasedHeader };
      }
      installDetail(detail);
      void loadEvents(header.review_id);
    } catch (loadError) {
      if (selectedReviewIdRef.current === header.review_id) {
        setError(reviewFailureMessage("审核详情读取", loadError));
      }
    } finally {
      if (selectedReviewIdRef.current === header.review_id) {
        setDetailLoading(false);
      }
    }
  }

  async function loadMoreEvents(
    cursor: ResourceReviewEventCursor,
  ): Promise<void> {
    if (selectedDetail === null || eventsLoading) return;
    const reviewId = selectedDetail.header.review_id;
    setEventsLoading(true);
    setEventsError(null);
    try {
      const loaded = await runtime.listResourceReviewEvents({
        review_id: reviewId,
        page_size: REVIEW_EVENT_PAGE_SIZE,
        after: cursor,
      });
      if (selectedReviewIdRef.current === reviewId) {
        setEvents((current) =>
          resourceReviewMergePage(current, loaded, (entry) => entry.event_id),
        );
      }
    } catch (loadError) {
      if (selectedReviewIdRef.current === reviewId) {
        setEventsError(reviewFailureMessage("审核事件分页读取", loadError));
      }
    } finally {
      if (selectedReviewIdRef.current === reviewId) setEventsLoading(false);
    }
  }

  function installActionDetail(
    reviewId: string,
    detail: ResourceReviewDetail,
  ): void {
    setPage((current) => updateHeaderInPage(current, detail.header));
    if (selectedReviewIdRef.current === reviewId) installDetail(detail);
  }

  const rebasePreservedDraft = useCallback(
    async (
      staleDetail: ResourceReviewDetail,
    ): Promise<ResourceReviewDetail | null> => {
      try {
        const refreshed = await runtime.loadResourceReviewDetail({
          review_id: staleDetail.header.review_id,
        });
        if (
          selectedReviewIdRef.current !== staleDetail.header.review_id ||
          refreshed.header.candidate_sha256 !==
            staleDetail.header.candidate_sha256 ||
          refreshed.payload.kind !== staleDetail.payload.kind
        ) {
          return null;
        }
        setPage((current) => updateHeaderInPage(current, refreshed.header));
        setSelectedDetail(refreshed);
        return refreshed;
      } catch {
        return null;
      }
    },
    [runtime],
  );

  async function saveStage2Draft(
    draft: ResourceStage2InformationReviewDraft,
  ): Promise<ResourceReviewHeader | null> {
    const detail = selectedDetail;
    if (detail === null || !isStage2Detail(detail) || busyReviewId !== null)
      return null;
    const nextRevision = detail.header.draft_revision + 1;
    const changeVersion = draftChangeVersionRef.current;
    writeResourceReviewDraftRecovery(detail.header, {
      kind: "stage2_information",
      payload: draft,
    });
    setBusyReviewId(detail.header.review_id);
    setError(null);
    setNotice(null);
    try {
      const savedHeader = await runtime.saveResourceReviewDraft({
        review_id: detail.header.review_id,
        candidate_sha256: detail.header.candidate_sha256,
        expected_draft_revision: detail.header.draft_revision,
        draft_revision: nextRevision,
        payload: {
          kind: "stage2_information",
          payload: {
            ...draft,
            expected_pending_revision: detail.header.pending_revision,
            draft_revision: nextRevision,
          },
        },
      });
      if (selectedReviewIdRef.current === detail.header.review_id) {
        setPage((current) => updateHeaderInPage(current, savedHeader));
        setSelectedDetail((current) =>
          current?.header.review_id === savedHeader.review_id
            ? { ...current, header: savedHeader }
            : current,
        );
        if (draftChangeVersionRef.current === changeVersion) {
          setDraftDirty(false);
          clearResourceReviewDraftRecovery(detail.header);
        }
        setNotice("当前单格修改已保存");
      }
      refreshEventsIfSelected(detail.header.review_id);
      return savedHeader;
    } catch (saveError) {
      const rebased = isResourceReviewConflict(saveError)
        ? await rebasePreservedDraft(detail)
        : null;
      setError(
        `${reviewFailureMessage("第二阶段单格保存", saveError)}${
          rebased === null ? "" : "；服务端修订已刷新，本机修改已保留"
        }`,
      );
      return null;
    } finally {
      setBusyReviewId(null);
    }
  }

  async function closeReview(
    kind: "return" | "reject",
    header: ResourceReviewHeader,
    reasonCode: string,
    note: string,
  ): Promise<void> {
    if (busyReviewId !== null) return;
    if (
      kind === "reject" &&
      !window.confirm(
        "确认将此审核对象排除出索引？这是终态排除，不是退回修改；需要继续修改时请使用退回操作。",
      )
    ) {
      return;
    }
    setBusyReviewId(header.review_id);
    setError(null);
    setNotice(null);
    try {
      const request = {
        review_id: header.review_id,
        ...resourceReviewFullCas(header),
        reason_code: reasonCode,
        note,
      };
      const closed =
        kind === "return"
          ? await runtime.returnResourceReview(request)
          : await runtime.rejectResourceReview(request);
      installActionDetail(header.review_id, closed);
      if (selectedReviewIdRef.current === header.review_id) {
        setDraftDirty(false);
      }
      clearResourceReviewDraftRecovery(header);
      await onMutation?.();
      setNotice(kind === "return" ? "审核记录已退回" : "审核对象已排除");
      refreshEventsIfSelected(header.review_id);
      void refreshQueue();
    } catch (closeError) {
      setError(
        reviewFailureMessage(
          kind === "return" ? "审核退回" : "审核排除",
          closeError,
        ),
      );
    } finally {
      setBusyReviewId(null);
    }
  }

  async function publish(header: ResourceReviewHeader): Promise<void> {
    if (busyReviewId !== null || header.state === "integrity_blocked") return;
    setBusyReviewId(header.review_id);
    setError(null);
    setNotice(null);
    try {
      const published = await runtime.publishResourceReview({
        review_id: header.review_id,
        ...resourceReviewFullCas(header),
      });
      installActionDetail(header.review_id, published);
      setDraftDirty(false);
      clearResourceReviewDraftRecovery(header);
      await onMutation?.();
      setNotice("审核发布完成");
      void refreshQueue();
      refreshEventsIfSelected(header.review_id);
    } catch (publishError) {
      setError(reviewFailureMessage("审核发布", publishError));
    } finally {
      setBusyReviewId(null);
    }
  }

  async function approveStage2(
    detail: ResourceStage2ReviewDetail,
    draft: ResourceStage2InformationReviewDraft,
    dirty: boolean,
  ): Promise<void> {
    if (resourceStage2ReviewRedCellCount(detail, draft) > 0) return;
    await resourceStage2SaveThenPublish(
      dirty,
      detail.header,
      () => saveStage2Draft(draft),
      publish,
    );
  }

  async function quarantine(entry: ResourceReviewInvalidEntry): Promise<void> {
    if (busyReviewId !== null) return;
    const blockedReason = resourceReviewQuarantineBlockedReason(entry);
    if (blockedReason !== null) {
      setError(
        blockedReason === "publication_uncertain"
          ? "发布状态尚未确定，禁止隔离；请先完成对账"
          : "活动记录定位字段缺失，禁止提交隔离请求",
      );
      return;
    }
    const confirmed = window.confirm(
      "此操作只会从活动审核队列移除这条异常记录，不会发布任何索引。最小诊断事件会保留。确认继续？",
    );
    if (!confirmed) return;
    setBusyReviewId(entry.invalid_id);
    setError(null);
    setNotice(null);
    try {
      const quarantineRequest = {
        source: entry.source,
        invalid_id: entry.invalid_id,
        record_label: entry.record_label,
        expected_revision: entry.expected_revision,
        record_fingerprint_sha256: entry.record_fingerprint_sha256,
      } as Parameters<
        ResourceManagerRuntimePort["quarantineResourceReview"]
      >[0] & { record_label: string | null };
      await runtime.quarantineResourceReview(quarantineRequest);
      await refreshQueue();
      await onMutation?.();
      setNotice("系统诊断记录已从活动队列隔离，诊断事件已保留");
    } catch (quarantineError) {
      setError(reviewFailureMessage("系统诊断记录隔离", quarantineError));
    } finally {
      setBusyReviewId(null);
    }
  }

  const selectedHeader = selectedDetail?.header ?? null;
  const selectedDirectoryEntry =
    selectedHeader === null
      ? undefined
      : resourceDirectory.find(
          (entry) => entry.resource_id === selectedHeader.resource_id,
        );
  const selectedDirectoryItem =
    selectedHeader?.item_id === null || selectedHeader?.item_id === undefined
      ? undefined
      : selectedDirectoryEntry?.items.find(
          (item) => item.item_id === selectedHeader.item_id,
        );
  const editLockedReason = selectedHeader
    ? resourceStage2EditLockReason(selectedHeader, currentActorId)
    : null;
  const ownsClaim =
    selectedHeader !== null &&
    selectedHeader.state === "pending" &&
    currentActorId !== null &&
    selectedHeader.claimed_by === currentActorId &&
    editLockedReason === null;

  useEffect(() => {
    if (
      !draftDirty ||
      !ownsClaim ||
      busyReviewId !== null ||
      selectedDetail === null ||
      !isStage2Detail(selectedDetail) ||
      stage2Draft === null
    ) {
      return;
    }
    const detail = selectedDetail;
    const draftForKey = stage2Draft;
    const draftPayload = (
      nextRevision: number,
    ): ResourceReviewDraftPayload => ({
      kind: "stage2_information",
      payload: {
        ...draftForKey,
        expected_pending_revision: detail.header.pending_revision,
        draft_revision: nextRevision,
      },
    });
    const attemptKey = `${detail.header.review_id}:${detail.header.draft_revision}:${JSON.stringify(draftForKey)}`;
    if (autoSaveAttemptRef.current === attemptKey) return;

    const timer = window.setTimeout(() => {
      autoSaveAttemptRef.current = attemptKey;
      const nextRevision = detail.header.draft_revision + 1;
      const changeVersion = draftChangeVersionRef.current;
      const payload = draftPayload(nextRevision);
      writeResourceReviewDraftRecovery(detail.header, payload);
      setBusyReviewId(detail.header.review_id);
      setError(null);
      setNotice(null);
      void runtime
        .saveResourceReviewDraft({
          review_id: detail.header.review_id,
          candidate_sha256: detail.header.candidate_sha256,
          expected_draft_revision: detail.header.draft_revision,
          draft_revision: nextRevision,
          payload,
        })
        .then((savedHeader) => {
          if (selectedReviewIdRef.current !== detail.header.review_id) return;
          setPage((current) => updateHeaderInPage(current, savedHeader));
          setSelectedDetail((current) =>
            current?.header.review_id === savedHeader.review_id
              ? { ...current, header: savedHeader }
              : current,
          );
          if (draftChangeVersionRef.current === changeVersion) {
            setDraftDirty(false);
            clearResourceReviewDraftRecovery(detail.header);
          }
          setNotice("当前单格修改已自动保存");
          void runtime
            .listResourceReviewEvents({
              review_id: detail.header.review_id,
              page_size: REVIEW_EVENT_PAGE_SIZE,
              after: null,
            })
            .then((loaded) => {
              if (selectedReviewIdRef.current === detail.header.review_id) {
                setEvents(loaded);
              }
            });
        })
        .catch(async (saveError: unknown) => {
          if (selectedReviewIdRef.current === detail.header.review_id) {
            const rebased = isResourceReviewConflict(saveError)
              ? await rebasePreservedDraft(detail)
              : null;
            if (selectedReviewIdRef.current !== detail.header.review_id) return;
            if (rebased !== null) {
              autoSaveAttemptRef.current = `${rebased.header.review_id}:${rebased.header.draft_revision}:${JSON.stringify(draftForKey)}`;
            }
            setError(
              `${reviewFailureMessage("第二阶段单格自动保存", saveError)}${
                rebased === null
                  ? "；本机修改已保留"
                  : "；服务端修订已刷新，本机修改已保留"
              }`,
            );
          }
        })
        .finally(() => {
          setBusyReviewId((current) =>
            current === detail.header.review_id ? null : current,
          );
        });
    }, REVIEW_DRAFT_AUTOSAVE_MS);
    return () => window.clearTimeout(timer);
  }, [
    busyReviewId,
    draftDirty,
    ownsClaim,
    rebasePreservedDraft,
    runtime,
    selectedDetail,
    stage2Draft,
  ]);

  useEffect(() => {
    if (typeof document === "undefined" || typeof window === "undefined")
      return;
    let disposed = false;
    const reloadVisibleState = async () => {
      if (
        document.visibilityState === "hidden" ||
        resumeRefreshInFlightRef.current
      ) {
        return;
      }
      resumeRefreshInFlightRef.current = true;
      setQueueLoading(true);
      try {
        const loaded = await runtime.listResourceReviews({
          ...filter,
          stages: [stage],
          before: null,
        });
        if (disposed) return;
        setPage(loaded);
        const selectedReviewId = selectedReviewIdRef.current;
        if (selectedReviewId === null || draftDirtyRef.current) return;
        const detail = await runtime.loadResourceReviewDetail({
          review_id: selectedReviewId,
        });
        if (
          disposed ||
          selectedReviewIdRef.current !== selectedReviewId ||
          draftDirtyRef.current
        ) {
          return;
        }
        setSelectedDetail(detail);
        setPage((current) => updateHeaderInPage(current, detail.header));
        if (isStage2Detail(detail)) {
          setStage2Draft(resourceStage2ReviewWorkingDraft(detail));
          setDraftDirty(detail.payload.payload.draft === null);
        }
        void runtime
          .listResourceReviewEvents({
            review_id: selectedReviewId,
            page_size: REVIEW_EVENT_PAGE_SIZE,
            after: null,
          })
          .then((loadedEvents) => {
            if (!disposed && selectedReviewIdRef.current === selectedReviewId) {
              setEvents(loadedEvents);
            }
          })
          .catch((loadError: unknown) => {
            if (!disposed && selectedReviewIdRef.current === selectedReviewId) {
              setEventsError(reviewFailureMessage("重新加载审核事件（热重载）", loadError));
            }
          });
      } catch (loadError) {
        if (!disposed) {
          setError(reviewFailureMessage("重新加载审核队列（热重载）", loadError));
        }
      } finally {
        resumeRefreshInFlightRef.current = false;
        if (!disposed) setQueueLoading(false);
      }
    };
    const onFocus = () => void reloadVisibleState();
    const onVisibilityChange = () => {
      if (document.visibilityState === "visible") void reloadVisibleState();
    };
    window.addEventListener("focus", onFocus);
    document.addEventListener("visibilitychange", onVisibilityChange);
    return () => {
      disposed = true;
      window.removeEventListener("focus", onFocus);
      document.removeEventListener("visibilitychange", onVisibilityChange);
    };
  }, [filter, runtime, stage]);

  return (
    <section
      className="resource-review-controller"
      aria-label="第二阶段统一审核"
    >
      {notice ? (
        <div className="resource-review-controller__notice" role="status">
          {notice}
        </div>
      ) : null}

      <ResourceReviewQueueView
        page={page}
        filter={filter}
        resourceDirectory={resourceDirectory}
        fixedStage={stage}
        stage2SimpleMode={stage === "stage2"}
        currentActorId={currentActorId}
        selectedReviewId={selectedHeader?.review_id ?? null}
        loading={queueLoading}
        busyReviewId={busyReviewId}
        error={error}
        onFilterChange={(next) => {
          setFilter({ ...next, stages: [stage], before: null });
        }}
        onRefresh={refreshQueue}
        onLoadMore={loadMore}
        onSelect={(header) => void select(header)}
        onQuarantine={quarantine}
      />

      <div className="resource-review-controller__workarea">
        <main>
          {detailLoading ? (
            <div className="resource-review-controller__empty" role="status">
              正在读取审核详情...
            </div>
          ) : selectedDetail === null ? (
            <div className="resource-review-controller__empty">
              <Inbox size={22} aria-hidden="true" />
              <strong>选择一条审核记录</strong>
              <span>打开资源项后可直接修改并批准。</span>
            </div>
          ) : selectedDetail.header.stage !== stage ? (
            <div className="resource-review-controller__error" role="alert">
              <AlertTriangle size={18} aria-hidden="true" />
              审核详情阶段与当前工作区不一致。
            </div>
          ) : stage === "stage2" &&
            isStage2Detail(selectedDetail) &&
            stage2Draft ? (
            <ResourceStage2ReviewView
              detail={selectedDetail}
              packageName={selectedDirectoryEntry?.package_name ?? null}
              itemDisplayName={selectedDirectoryItem?.display_name ?? null}
              itemContainingGroup={
                selectedDirectoryItem?.containing_group ?? null
              }
              draft={stage2Draft}
              draftDirty={draftDirty}
              loadError={error ?? ""}
              busy={busyReviewId === selectedDetail.header.review_id}
              editLockedReason={editLockedReason}
              onDraftChange={(draft) => {
                draftChangeVersionRef.current += 1;
                setStage2Draft(draft);
                setDraftDirty(true);
                writeResourceReviewDraftRecovery(selectedDetail.header, {
                  kind: "stage2_information",
                  payload: draft,
                });
              }}
              {...(ownsClaim
                ? {
                    onReturn: (reason: string) =>
                      closeReview(
                        "return",
                        selectedDetail.header,
                        "review.return_for_revision",
                        reason,
                      ),
                    onReject: (reason: string) =>
                      closeReview(
                        "reject",
                        selectedDetail.header,
                        "review.reject",
                        reason,
                      ),
                    onApprove: (draft: ResourceStage2InformationReviewDraft) =>
                      approveStage2(selectedDetail, draft, draftDirty),
                  }
                : {})}
            />
          ) : (
            <div className="resource-review-controller__error" role="alert">
              <AlertTriangle size={18} aria-hidden="true" />
              审核载荷类型与当前工作区不一致。
            </div>
          )}
        </main>

        <aside>
          <ResourceReviewEventsView
            page={events}
            loading={eventsLoading}
            error={eventsError}
            onLoadMore={loadMoreEvents}
          />
        </aside>
      </div>
    </section>
  );
}
