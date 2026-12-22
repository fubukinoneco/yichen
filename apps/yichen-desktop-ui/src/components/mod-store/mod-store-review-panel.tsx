import { Check, FileDown, FileSearch, Play, RotateCw, Save, X } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import type { ModPendingInstallRecord } from "../../../../../.tmp/yichen-contracts/index.js";
import { effectAttributes } from "../../design/effects.js";
import {
  createModStoreConfirmationRequest,
  type ModStoreActivateRequest,
  type ModStoreActivationReceipt,
  type ModStoreConfirmationCursor,
  type ModStoreConfirmRequest,
  type ModStoreLocalConfirmation,
  type ModStoreReviewCursor,
  type ModStoreReviewMaterial,
  type ModStoreReviewPersisted,
  type ModStoreReviewRun,
  type ModStoreUnsuccessfulReviewFinish,
  type ModStoreSavedReview,
  modStoreFeatureKey,
  modStoreInstallationRuntime,
  modStoreOwnedArchiveRuntime,
  modStoreReviewRuntime,
  ownedArchiveKind,
  reviewGrantReleaseLabel,
  type ModStoreOwnedArchiveView,
  reviewTaskSummary,
  submitModStoreReview,
  unsuccessfulModStoreReviewReason,
} from "../../platform/mod-store-review-runtime.js";
import "./mod-store-review.css";

type ReviewView = ModStoreReviewRun & {
  snapshot?: unknown;
  notice?: string;
  error?: string;
  persisted?: ModStoreReviewPersisted;
  unsuccessfulFinish?: ModStoreUnsuccessfulReviewFinish;
  submitAttempted?: boolean;
};

const loanPhaseLabels = {
  borrowed: "已借出", admission_pending: "等待原任务绑定", active: "使用中", cancelled: "已取消",
  releasing: "归还中", release_failed: "归还失败", released: "已归还",
} as const;

export function ModStoreReviewPanel({
  records,
  onInstalled,
  onExportPackage,
  fileOperationBusy,
}: {
  records: readonly ModPendingInstallRecord[];
  onInstalled: () => Promise<void>;
  onExportPackage?: (record: ModPendingInstallRecord) => Promise<void>;
  fileOperationBusy?: boolean;
}) {
  const [runs, setRuns] = useState<readonly ReviewView[]>([]);
  const [loaded, setLoaded] = useState(false);
  const [listError, setListError] = useState(false);
  const [busy, setBusy] = useState<string | null>(null);
  const gate = useRef(false);
  const mounted = useRef(true);

  useEffect(() => {
    mounted.current = true;
    let active = true;
    void modStoreReviewRuntime
      .list()
      .then((values) => {
        if (active) {
          setRuns(values);
          setLoaded(true);
        }
      })
      .catch(() => {
        if (active) setListError(true);
      });
    // Closing the projection never cancels, releases, or retries its original Run.
    return () => {
      active = false;
      mounted.current = false;
    };
  }, []);

  function update(run: ModStoreReviewRun, fields: Partial<ReviewView>) {
    if (!mounted.current) return;
    setRuns((values) => {
      const found = values.some((value) => value.run_ref === run.run_ref);
      return found
        ? values.map((value) =>
            value.run_ref === run.run_ref ? { ...value, ...fields } : value,
          )
        : [...values, { ...run, ...fields }];
    });
  }

  async function action(key: string, execute: () => Promise<void>) {
    if (gate.current) return;
    gate.current = true;
    setBusy(key);
    try {
      await execute();
    } finally {
      gate.current = false;
      if (mounted.current) setBusy(null);
    }
  }

  async function refreshList() {
    await action("list", async () => {
      try {
        const values = await modStoreReviewRuntime.list();
        if (mounted.current) {
          setRuns((old) =>
            values.map(
              (value) =>
                old.find((entry) => entry.run_ref === value.run_ref) ?? value,
            ),
          );
          setLoaded(true);
          setListError(false);
        }
      } catch {
        if (mounted.current) setListError(true);
      }
    });
  }

  async function start(record: ModPendingInstallRecord) {
    await action(record.pending_id, async () => {
      let run: ModStoreReviewRun | null = null;
      let attempted = false;
      try {
        run = await modStoreReviewRuntime.capture(record.pending_id);
        update(run, { notice: "正在准备只读审查" });
        const original = run;
        const snapshot = await submitModStoreReview(run.run_ref, () => {
          attempted = true;
          update(original, { submitAttempted: true });
        });
        const summary = reviewTaskSummary(snapshot);
        update(run, {
          snapshot,
          notice:
            summary.admission === "admitted"
              ? "任务已受理，本次仅审查"
              : summary.admission === "rejected"
                ? "本次提交未受理，原审查仍保留"
                : "提交结果未确认，原审查仍保留",
        });
      } catch {
        if (run)
          update(run, {
            error: attempted
              ? "提交结果未确认。请读取原任务状态；未取消或重新提交。"
              : "审查准备未完成。原审查仍保留，可显式放弃尚未提交的准备。",
            notice: "本次仅审查",
          });
        else if (mounted.current) setListError(true);
      }
    });
  }

  async function operate(
    run: ReviewView,
    operation: "get" | "persist" | "release" | "finish",
  ) {
    if (
      operation === "finish" &&
      unsuccessfulModStoreReviewReason(run.snapshot) === null
    )
      return;
    await action(run.run_ref, async () => {
      try {
        if (operation === "get") {
          const snapshot = await modStoreReviewRuntime.get(run.run_ref);
          update(run, {
            snapshot,
            error: "",
            notice: "已读取原任务状态，本次未执行安装",
          });
        } else if (operation === "persist") {
          const persisted = await modStoreReviewRuntime.persist(run.run_ref);
          update(run, {
            persisted,
            error: "",
            notice: "审查材料已保存并读回，本操作未执行安装",
          });
        } else if (operation === "finish") {
          const result = await modStoreReviewRuntime.finishUnsuccessful(
            run.run_ref,
          );
          if (result.released && mounted.current) {
            setRuns((values) =>
              values.filter((value) => value.run_ref !== run.run_ref),
            );
          } else {
            update(run, {
              unsuccessfulFinish: result,
              error: "",
            });
          }
        } else {
          const released = await modStoreReviewRuntime.releaseUnsubmitted(
            run.run_ref,
          );
          if (released && mounted.current)
            setRuns((values) =>
              values.filter((value) => value.run_ref !== run.run_ref),
            );
          else update(run, { error: "尚未确认完整归还，原审查仍保留。" });
        }
      } catch {
        update(run, {
          error:
            operation === "finish"
              ? "结束本次未通过审查的结果未确认，原审查仍保留；未取消任务或批准安装。"
              : operation === "release"
                ? "未获准放弃准备，原审查仍保留。已尝试提交的任务不能由此取消。"
                : operation === "persist"
                  ? "保存或归还未确认，原审查仍保留；请读取原任务状态。"
                  : "无法读取原任务状态，原审查仍保留；不代表任务已取消。",
        });
      }
    });
  }

  return (
    <section
      className="mod-store-review"
      aria-label="扩展仓库审查"
      aria-busy={busy !== null}
    >
      <div className="mod-store-review-heading">
        <strong>安装审查</strong>
        <button
          type="button"
          aria-label="刷新原审查列表"
          data-tooltip="刷新原审查列表"
          disabled={busy !== null}
          onClick={() => void refreshList()}
          {...effectAttributes("press_feedback")}
        >
          <RotateCw size={16} aria-hidden="true" />
        </button>
      </div>
      {listError && (
        <p role="alert">无法读取或获取原审查，请刷新列表。未取消任何任务。</p>
      )}
      {!loaded && !listError && <p role="status">正在读取原审查</p>}
      {records.map((record) => (
        <div className="mod-store-row" key={record.pending_id}>
          <div>
            <strong>{record.package.display_name}</strong>
            <small>{record.package.package_kind === "component" ? "组件" : record.package.package_kind === "conversation_plugin" ? "对话插件" : "北辰中枢（AI）工具包（序轨协议）"} · {record.status}</small>
          </div>
          {onExportPackage && (record.package.package_kind === "component" || record.package.package_kind === "conversation_plugin") &&
            <button type="button" aria-label={`导出分发 ZIP：${record.package.display_name}`} data-tooltip="导出分发 ZIP"
              disabled={fileOperationBusy || busy !== null} onClick={() => void onExportPackage(record)} {...effectAttributes("press_feedback")}>
              <FileDown size={16} aria-hidden="true" />
            </button>}
          <button
            type="button"
            disabled={
              !loaded ||
              listError ||
              busy !== null ||
              record.status !== "needs_llm_review" ||
              runs.some((run) => run.pending_id === record.pending_id)
            }
            onClick={() => void start(record)}
            {...effectAttributes("press_feedback")}
          >
            <FileSearch size={16} aria-hidden="true" />
            审查
          </button>
        </div>
      ))}
      {runs.map((run) => {
        const task = reviewTaskSummary(run.snapshot);
        const unsuccessful = unsuccessfulModStoreReviewReason(run.snapshot);
        const saved = run.persisted;
        return (
          <article className="mod-store-review-run" key={run.run_ref}>
            <strong>
              {records.find((record) => record.pending_id === run.pending_id)
                ?.package.display_name ?? run.pending_id}
            </strong>
            <small className="mod-store-review-ref">{run.run_ref}</small>
            <p role="status">{run.notice ?? "原审查已保留，提交状态待核对"}</p>
            {task.lifecycle && (
              <p>
                Task：{task.lifecycle}
                {unsuccessful && unsuccessful !== "submission_rejected"
                  ? ` · ${unsuccessful}`
                  : ""}
              </p>
            )}
            {task.executionRef && (
              <small className="mod-store-review-ref">
                {task.executionRef}
              </small>
            )}
            {task.failureCodes.length > 0 && (
              <p>审查错误码：<code>{task.failureCodes.join("、")}</code></p>
            )}
            {saved?.preview && (
              <dl>
                <dt>已保存材料对应组件</dt>
                <dd>
                  {saved.preview.component_id} ·{" "}
                  {saved.preview.component_version}
                </dd>
                <dt>提供方</dt>
                <dd>{saved.preview.provider_id}</dd>
                <dt>包 SHA-256</dt>
                <dd>{saved.preview.zip_sha256}</dd>
                <dt>版本摘要</dt>
                <dd>{saved.preview.version_digest}</dd>
                <dt>权限摘要</dt>
                <dd>{saved.preview.permissions_digest}</dd>
                <dt>请求能力</dt>
                <dd>
                  {saved.preview.requested_features
                    .map(
                      ({ feature, required }) =>
                        `${feature.package_id} / ${feature.feature_slice}${required ? "（必需）" : "（可选）"}`,
                    )
                    .join("、") || "无"}
                </dd>
              </dl>
            )}
            {saved?.archive !== undefined ? <dl>
              <dt>已保存审阅</dt><dd>{saved.archive.package_id} · {saved.archive.version}</dd>
              <dt>包 SHA-256</dt><dd>{saved.archive.zip_sha256}</dd>
              <dt>内容摘要</dt><dd>{saved.archive.owner_content_sha256}</dd>
            </dl> : null}
            <p>{run.unsuccessfulFinish
              ? `${run.unsuccessfulFinish.finish_disposition === "terminal_report_dropped" ? "原未通过报告已确认丢弃" : "已确认原提交未受理"}。${reviewGrantReleaseLabel(run.unsuccessfulFinish)}。原审查保留，不代表安装批准。`
              : saved ? `${reviewGrantReleaseLabel(saved)}；审查不等于安装或激活` : "原授权尚未确认归还"}</p>
            {run.unsuccessfulFinish?.original_loan && <p>
              原工具借用状态：{loanPhaseLabels[run.unsuccessfulFinish.original_loan.phase]}；原生工具尝试：{run.unsuccessfulFinish.original_loan.attempt_count}
            </p>}
            {run.unsuccessfulFinish?.archive_material_coverage && <p>
              完整读取的文本成员：{run.unsuccessfulFinish.archive_material_coverage.text_members_covered}/{run.unsuccessfulFinish.archive_material_coverage.text_members_required}；
              手册：{run.unsuccessfulFinish.archive_material_coverage.handbook_covered ? "已完整覆盖" : "未完整覆盖"}
            </p>}
            {run.error && <p role="alert">{run.error}</p>}
            {unsuccessful && !saved?.released && (
              <p>
                结束本次未通过审查时，如有未通过报告将予以丢弃，不表示安装批准。
              </p>
            )}
            {!saved?.released && (
              <div className="mod-store-review-actions">
                <button
                  type="button"
                  disabled={busy !== null}
                  onClick={() => void operate(run, "get")}
                  {...effectAttributes("press_feedback")}
                >
                  <RotateCw size={16} aria-hidden="true" />
                  读取状态
                </button>
                <button
                  type="button"
                  disabled={busy !== null || unsuccessful !== null}
                  onClick={() => void operate(run, "persist")}
                  {...effectAttributes("press_feedback")}
                >
                  <Save size={16} aria-hidden="true" />
                  保存审查材料并归还
                </button>
                <button
                  type="button"
                  disabled={busy !== null || run.submitAttempted === true}
                  onClick={() => void operate(run, "release")}
                  {...effectAttributes("press_feedback")}
                >
                  <X size={16} aria-hidden="true" />
                  放弃未提交准备
                </button>
                {unsuccessful && (
                  <button
                    type="button"
                    disabled={busy !== null}
                    onClick={() => void operate(run, "finish")}
                    {...effectAttributes("press_feedback")}
                  >
                    <X size={16} aria-hidden="true" />
                    结束未通过的本次审查
                  </button>
                )}
              </div>
            )}
          </article>
        );
      })}
      <SavedReviewInstallation records={records.filter((record) => record.package.package_kind === "component")} onInstalled={onInstalled} />
      <OwnedArchiveInstallation records={records.filter((record) => ownedArchiveKind(record.package.package_kind))}
        onInstalled={onInstalled} />
    </section>
  );
}

function OwnedArchiveInstallation({ records, onInstalled }: {
  records: readonly ModPendingInstallRecord[]; onInstalled: () => Promise<void>;
}) {
  const [current, setCurrent] = useState<Readonly<{ pendingId: string; title: string; view: ModStoreOwnedArchiveView }> | null>(null);
  const [unknown, setUnknown] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const gate = useRef(false);
  const mounted = useRef(true);
  useEffect(() => { mounted.current = true; return () => { mounted.current = false; }; }, []);

  async function perform(pendingId: string, title: string, reviewId: string | null) {
    if (gate.current || (unknown !== null && (reviewId !== null || pendingId !== unknown))) return;
    gate.current = true;
    setBusy(true);
    setError(null);
    try {
      const view = reviewId === null ? await modStoreOwnedArchiveRuntime.status(pendingId)
        : await modStoreOwnedArchiveRuntime.deliver(pendingId, reviewId);
      if (!mounted.current) return;
      if (view.state !== "cancelled") setCurrent({ pendingId, title, view });
      setUnknown(view.state === "unknown" ? pendingId : null);
      if (view.state === "registered") {
        try { await onInstalled(); }
        catch { if (mounted.current) setError("登记已确认，但列表刷新失败。"); }
      }
    } catch {
      if (mounted.current) {
        if (reviewId !== null) setUnknown(pendingId);
        setError(reviewId === null ? "暂时无法读取原审阅或交付回执。" : "交付未确认。只核对原操作，不重复登记。");
      }
    } finally {
      gate.current = false;
      if (mounted.current) setBusy(false);
    }
  }

  if (records.length === 0 && current === null) return null;
  return <div className="mod-store-review-run" aria-label="对话插件和北辰中枢（AI）工具包（序轨协议）交付" aria-busy={busy}>
    {records.map((record) => <div key={record.pending_id} className="mod-store-row">
      <strong>{record.package.display_name}</strong>
      <button type="button" disabled={busy || (unknown !== null && unknown !== record.pending_id)}
        onClick={() => void perform(record.pending_id, record.package.display_name, null)}>
        <FileSearch size={16} aria-hidden="true" />查看审阅与交付
      </button>
    </div>)}
    {error === null ? null : <p role="alert">{error}</p>}
    {current === null ? null : <>
      <strong>{current.title}</strong>
      {current.view.receipt !== null ? <p role="status">已登记 · {current.view.receipt.owner_record_ref}
        {current.view.receipt.active ? "" : current.view.receipt.package_kind === "conversation_plugin" ? " · 未启用" : " · 尚未载入目录"}</p> : null}
      {current.view.state === "review" && current.view.reviews.length === 0 ? <p>尚无已保存审阅</p> : null}
      {current.view.reviews.map((review) => <article key={review.review_id}>
        <strong>{review.binding.package_id} · {review.binding.version}</strong>
        <pre className="mod-store-review-summary">{review.result_summary ?? "暂无审阅说明"}</pre>
        <p className="mod-store-review-ref">{review.binding.zip_sha256}</p>
        <button type="button" disabled={busy || unknown !== null || !review.accepted_ack_stored}
          onClick={() => void perform(current.pendingId, current.title, review.review_id)}>
          <Check size={16} aria-hidden="true" />确认本机交付
        </button>
      </article>)}
      {unknown === null ? null : <button type="button" disabled={busy} onClick={() => void perform(unknown, current.title, null)}>
        <RotateCw size={16} aria-hidden="true" />核对原交付
      </button>}
    </>}
  </div>;
}

function SavedReviewInstallation({
  records,
  onInstalled,
}: {
  records: readonly ModPendingInstallRecord[];
  onInstalled: () => Promise<void>;
}) {
  const [pendingId, setPendingId] = useState("");
  const [reviews, setReviews] = useState<readonly ModStoreSavedReview[]>([]);
  const [cursor, setCursor] = useState<ModStoreReviewCursor | null>(null);
  const [material, setMaterial] = useState<ModStoreReviewMaterial | null>(null);
  const [ack, setAck] = useState(false);
  const [checked, setChecked] = useState<ReadonlySet<string>>(new Set());
  const [consent, setConsent] = useState(false);
  const [confirmRequest, setConfirmRequest] =
    useState<ModStoreConfirmRequest | null>(null);
  const [confirmation, setConfirmation] =
    useState<ModStoreLocalConfirmation | null>(null);
  const [activation, setActivation] = useState<ModStoreActivateRequest | null>(
    null,
  );
  const [activationSubmitted, setActivationSubmitted] = useState(false);
  const [receipt, setReceipt] = useState<ModStoreActivationReceipt | null>(
    null,
  );
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const gate = useRef(false);
  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);

  async function perform(operation: () => Promise<void>, message: string) {
    if (gate.current) return;
    gate.current = true;
    setBusy(true);
    setError(null);
    try {
      await operation();
    } catch {
      if (mounted.current) setError(message);
    } finally {
      gate.current = false;
      if (mounted.current) setBusy(false);
    }
  }

  async function loadReviews(id: string, after: ModStoreReviewCursor | null) {
    await perform(async () => {
      const page = await modStoreInstallationRuntime.savedReviews(id, after);
      if (!mounted.current) return;
      setPendingId(id);
      setReviews(page.reviews);
      setCursor(page.next_cursor);
    }, "已保存审查读取失败，请显式重试。原任务不受影响。");
  }

  async function readMaterial(
    review: ModStoreSavedReview,
    afterConfirmation: ModStoreConfirmationCursor | null = null,
  ) {
    await perform(async () => {
      const result = await modStoreInstallationRuntime.reviewMaterial(
        pendingId,
        review.review_id,
        afterConfirmation,
      );
      if (!mounted.current) return;
      setMaterial(result);
      resetInstallation();
      setAck(review.accepted_ack_stored);
    }, "无法读取原审查材料，未授予安装许可。");
  }

  function resetInstallation() {
    setAck(false);
    setChecked(new Set());
    setConsent(false);
    setConfirmRequest(null);
    setConfirmation(null);
    setActivation(null);
    setActivationSubmitted(false);
    setReceipt(null);
  }

  function finishInstallation() {
    if (gate.current || receipt === null) return;
    resetInstallation();
    setPendingId("");
    setMaterial(null);
    setReviews([]);
    setCursor(null);
    setError(null);
  }

  async function confirm() {
    if (gate.current || !material || !ack || !consent) return;
    const request =
      confirmRequest ??
      createModStoreConfirmationRequest(
        material,
        ack,
        consent,
        checked,
        `mod-confirm:${crypto.randomUUID()}`,
      );
    setConfirmRequest(request);
    await perform(async () => {
      const result = await modStoreInstallationRuntime.confirmLocal(request);
      if (mounted.current) setConfirmation(result);
    }, "本机确认结果未确认。权限选择已保留，仅可沿原请求核对，不代表已安装。");
  }

  async function activate() {
    if (gate.current || !confirmation || !material || !ack) return;
    const request: ModStoreActivateRequest = activation ?? {
      contract_version: 1,
      confirmation_id: confirmation.confirmation_id,
    };
    setActivation(request);
    setActivationSubmitted(true);
    await perform(async () => {
      const result =
        await modStoreInstallationRuntime.activateConfirmed(request);
      if (!mounted.current) return;
      if (!matchesReceipt(result, confirmation, material))
        throw new Error("mod_store.activation_receipt_mismatch");
      setReceipt(result);
      try {
        await onInstalled();
      } catch {
        if (mounted.current)
          setError(
            "已取得原激活回执，但目录刷新失败。请重新打开仓库核对，不必重新安装。",
          );
      }
    }, "激活结果未确认。原激活编号已保留，请沿同一编号核对，不要重新发起安装。");
  }

  function matchesReceipt(result: ModStoreActivationReceipt | null, confirmed: ModStoreLocalConfirmation, original: ModStoreReviewMaterial) {
    return !!result?.activation_id && result.confirmation_id === confirmed.confirmation_id &&
      result.component_id === original.preview.component_id && result.component_version === original.preview.component_version &&
      result.version_digest === confirmed.version_digest && result.version_digest === original.preview.version_digest &&
      Number.isSafeInteger(result.generation) && result.generation >= 1;
  }

  const selectionLocked = busy || confirmRequest !== null || activationSubmitted;
  const locked = selectionLocked || confirmation !== null;
  return (
    <section
      className="mod-store-saved-reviews"
      aria-label="已保存审查与安装"
      aria-busy={busy}
    >
      <strong>已保存审查</strong>
      <div className="mod-store-review-actions">
        <select
          aria-label="选择候选组件的审查历史"
          value={pendingId}
          disabled={selectionLocked}
          onChange={(event) => {
            const id = event.target.value;
            resetInstallation();
            setPendingId(id);
            setMaterial(null);
            setReviews([]);
            setCursor(null);
            if (id) void loadReviews(id, null);
          }}
        >
          <option value="">选择候选组件</option>
          {records.map((record) => (
            <option key={record.pending_id} value={record.pending_id}>
              {record.package.display_name}
            </option>
          ))}
        </select>
        <button
          type="button"
          disabled={!pendingId || selectionLocked}
          onClick={() => void loadReviews(pendingId, null)}
          {...effectAttributes("press_feedback")}
        >
          <RotateCw size={16} aria-hidden="true" />
          读取历史
        </button>
        {cursor && (
          <button
            type="button"
            disabled={selectionLocked}
            onClick={() => void loadReviews(pendingId, cursor)}
            {...effectAttributes("press_feedback")}
          >
            下一页
          </button>
        )}
      </div>
      {pendingId && reviews.length === 0 && !busy && (
        <p>当前页没有已保存审查</p>
      )}
      {reviews.map((review) => (
        <div className="mod-store-row" key={review.review_id}>
          <div>
            <strong>
              {new Date(review.collected_at_unix_ms).toLocaleString()}
            </strong>
            <small>
              {review.accepted_ack_stored
                ? "原 ACK 已保存"
                : "材料已保存，原 ACK 未确认"}
            </small>
          </div>
          <button
            type="button"
            disabled={selectionLocked}
            onClick={() => void readMaterial(review)}
            {...effectAttributes("press_feedback")}
          >
            <FileSearch size={16} aria-hidden="true" />
            查看摘要与权限
          </button>
        </div>
      ))}
      {material && (
        <section
          className="mod-store-review-material"
          aria-label="原审查摘要与本机确认"
        >
          <strong>
            {material.preview.component_id} ·{" "}
            {material.preview.component_version}
          </strong>
          <small className="mod-store-review-ref">
            {material.material.review_id} · {material.pending_status}
          </small>
          <h3>原审查摘要</h3>
          <p className="mod-store-review-summary">
            {material.result_summary ?? "原报告未提供审查摘要"}
          </p>
          <dl>
            <dt>提供方</dt>
            <dd>{material.preview.provider_id}</dd>
            <dt>包 SHA-256</dt>
            <dd>{material.preview.zip_sha256}</dd>
            <dt>版本摘要</dt>
            <dd>{material.preview.version_digest}</dd>
            <dt>权限摘要</dt>
            <dd>{material.preview.permissions_digest}</dd>
          </dl>
          <fieldset disabled={locked || !ack}>
            <legend>安装权限</legend>
            {material.preview.requested_features.map(
              ({ feature, required }) => (
                <label key={modStoreFeatureKey(feature)}>
                  <input
                    type="checkbox"
                    checked={
                      required || checked.has(modStoreFeatureKey(feature))
                    }
                    disabled={required || locked || !ack}
                    onChange={(event) => {
                      const selected = new Set(checked);
                      if (event.target.checked)
                        selected.add(modStoreFeatureKey(feature));
                      else selected.delete(modStoreFeatureKey(feature));
                      setChecked(selected);
                    }}
                  />
                  <span>
                    {feature.package_id} / {feature.feature_slice} ·{" "}
                    {required ? "必需" : "可选"}
                  </span>
                </label>
              ),
            )}
            {material.preview.requested_features.length === 0 && (
              <p>未请求附加能力</p>
            )}
          </fieldset>
          {!ack && (
            <p role="status">原 ACK 尚未确认，当前材料不能用于本机安装确认。</p>
          )}
          <label className="mod-store-install-consent">
            <input
              type="checkbox"
              checked={consent}
              disabled={locked || !ack}
              onChange={(event) => setConsent(event.target.checked)}
            />
            <span>
              我已核对原审查摘要、组件版本与以上权限，明确同意在本机安装。
            </span>
          </label>
          <div className="mod-store-review-actions">
            {!confirmation && (
              <button
                type="button"
                disabled={busy || !ack || !consent}
                onClick={() => void confirm()}
                {...effectAttributes("press_feedback")}
              >
                <Check size={16} aria-hidden="true" />
                {confirmRequest ? "按原请求核对本机确认" : "确认本机安装权限"}
              </button>
            )}
            {confirmation && !receipt && (
              <button
                type="button"
                disabled={busy || !ack}
                onClick={() => void activate()}
                {...effectAttributes("press_feedback")}
              >
                <Play size={16} aria-hidden="true" />
                {activation ? "按原编号核对激活" : "安装并激活"}
              </button>
            )}
            {receipt && (
              <button type="button" disabled={busy} onClick={finishInstallation} {...effectAttributes("press_feedback")}>
                <Check size={16} aria-hidden="true" />
                完成本次安装
              </button>
            )}
          </div>
          {confirmation && (
            <p>
              本机确认已保存；
              {receipt ? "原激活回执已取得" : "尚未取得激活回执"}
            </p>
          )}
          {activation && (
            <small className="mod-store-review-ref">
              原确认：{activation.confirmation_id}
            </small>
          )}
          {receipt && (
            <p role="status">
              原激活回执：{receipt.component_id} · {receipt.component_version}
              ，代次 {receipt.generation}
            </p>
          )}
          {material.confirmations.length > 0 && <strong>原本机确认记录</strong>}
          {material.confirmations.map((saved) => {
            const verified = saved.receipt?.activation_id === saved.activation_id && matchesReceipt(saved.receipt, saved.confirmation, material);
            return (
            <div
              className="mod-store-row"
              key={saved.confirmation.confirmation_id}
            >
              <div>
                <strong>
                  {new Date(
                    saved.confirmation.confirmed_at_unix_ms,
                  ).toLocaleString()}
                </strong>
                <small>{verified ? "已有原激活回执" : "激活未确认"}</small>
                <small className="mod-store-review-ref">
                  {saved.activation_id}
                </small>
              </div>
              <button
                type="button"
                disabled={selectionLocked}
                onClick={() => {
                  setConfirmation(saved.confirmation);
                  setActivation({
                    contract_version: 1,
                    confirmation_id: saved.confirmation.confirmation_id,
                  });
                  setReceipt(verified ? saved.receipt : null);
                  setConsent(false);
                  setChecked(
                    new Set(
                      saved.confirmation.approved_features.map(
                        modStoreFeatureKey,
                      ),
                    ),
                  );
                }}
                {...effectAttributes("press_feedback")}
              >
                <FileSearch size={16} aria-hidden="true" />
                查看原确认
              </button>
            </div>
          ); })}
          {material.next_confirmation_cursor && (
            <button
              type="button"
              disabled={selectionLocked}
              onClick={() => {
                const selected = reviews.find(
                  (review) => review.review_id === material.material.review_id,
                );
                if (selected)
                  void readMaterial(
                    selected,
                    material.next_confirmation_cursor,
                  );
              }}
              {...effectAttributes("press_feedback")}
            >
              下一页确认记录
            </button>
          )}
        </section>
      )}
      {error && <p role="alert">{error}</p>}
    </section>
  );
}
