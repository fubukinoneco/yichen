import { History, LoaderCircle } from "lucide-react";

import type {
  ResourceReviewEventCursor,
  ResourceReviewEventKind,
  ResourceReviewEventPage,
} from "../../../../../.tmp/yichen-contracts/index.js";
import { effectAttributes } from "../../design/effects.js";
import "./resource-review-events-view.css";

const EVENT_LABELS: Readonly<Record<ResourceReviewEventKind, string>> = {
  enqueued: "进入审核",
  claimed: "已领取",
  claim_released: "已释放",
  draft_saved: "草稿已保存",
  returned: "已退回",
  rejected: "已排除",
  publication_claimed: "发布已占用",
  published: "已发布",
  stale: "已过期",
};

export type ResourceReviewEventsViewProps = Readonly<{
  page: ResourceReviewEventPage | null;
  loading?: boolean;
  error?: string | null;
  onLoadMore?: (cursor: ResourceReviewEventCursor) => void | Promise<void>;
}>;

function formatTime(value: number): string {
  if (!Number.isFinite(value) || value <= 0) return "-";
  return new Intl.DateTimeFormat("zh-CN", {
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
    hour12: false,
  }).format(new Date(value));
}

export function ResourceReviewEventsView({
  page,
  loading = false,
  error = null,
  onLoadMore,
}: ResourceReviewEventsViewProps) {
  return (
    <section className="resource-review-events" aria-label="审核事件日志">
      <header>
        <div>
          <History size={17} aria-hidden="true" />
          <h3>审核事件</h3>
        </div>
        <span>{page === null ? "尚未载入" : `${page.entries.length} 条`}</span>
      </header>

      {error ? (
        <p className="resource-review-events__error" role="alert">
          {error}
        </p>
      ) : null}

      <ol>
        {page?.entries.length ? (
          page.entries.map((entry) => (
            <li key={entry.event_id}>
              <div>
                <strong>{EVENT_LABELS[entry.kind]}</strong>
                <span>{entry.actor_id}</span>
              </div>
              <p>
                R{entry.review_revision} · D{entry.draft_revision} · C
                {entry.decision_revision} · P{entry.publication_revision}
              </p>
              <time dateTime={new Date(entry.created_at_unix_ms).toISOString()}>
                {formatTime(entry.created_at_unix_ms)}
              </time>
            </li>
          ))
        ) : (
          <li className="resource-review-events__empty">
            {loading ? "正在读取审核事件..." : "没有审核事件"}
          </li>
        )}
      </ol>

      <footer>
        <span>事件分页由审核服务执行</span>
        <button
          type="button"
          disabled={
            loading || page === null || page.next_cursor === null || !onLoadMore
          }
          onClick={() => {
            if (page?.next_cursor) void onLoadMore?.(page.next_cursor);
          }}
          {...effectAttributes("press_feedback")}
        >
          {loading ? <LoaderCircle size={14} aria-hidden="true" /> : null}
          加载后续事件
        </button>
      </footer>
    </section>
  );
}
