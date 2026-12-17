"""Shared model-facing search results. Continuations never call a provider."""

from collections import OrderedDict
from collections.abc import Hashable, Mapping, Sequence
from copy import deepcopy
from dataclasses import dataclass
import secrets
import threading
import time

from .providers import project_model_search_snippet


SEARCH_FETCH_LIMIT = 20
PAGE_SIZE = 5
MAX_MISSED_SEARCHES = 3
SEARCH_STRATEGY_GUIDANCE = (
    "默认一次取至多20条，每页5条（最多4页）；limit 限制整批，不是首屏条数。"
    "按 pagination 判断实际总数及是否还有下一页；"
    "未命中或资料不足可用 snapshot_id 和 page 读取同批下一页，不重搜。"
    "找到相关结果后由你决定读页、继续找或转做其他工作。"
    "若这一批仍无有用结果，换角度和检索词，并用 after_miss 引用上一批。"
    "同一问题连续三组检索词均无果时，如实报告此检索方法未找到，不再重复检索；主任务可继续。"
)
NO_MATCH_FEEDBACK = "同一问题已连续三组检索词未找到有用结果。请报告此检索方法未找到；可用已有材料继续主任务。"


class SearchPageNotice(ValueError):
    def __init__(self, code: str, feedback: str):
        super().__init__(code)
        self.code = code
        self.feedback = feedback


@dataclass(frozen=True)
class _Snapshot:
    key: str
    until: float
    attempt: int
    rows: tuple
    metadata: dict


class SearchPages:
    """One bounded, temporary result set per caller-owned research scope."""

    def __init__(self, *, capacity=128, ttl_seconds=900, clock=time.monotonic):
        if capacity < 1 or ttl_seconds <= 0:
            raise ValueError("invalid search page cache bounds")
        self._capacity, self._ttl, self._clock = capacity, ttl_seconds, clock
        self._snapshots = OrderedDict()
        self._lock = threading.Lock()

    def _prune(self):
        now = self._clock()
        while self._snapshots and next(iter(self._snapshots.values())).until <= now:
            self._snapshots.popitem(last=False)

    def _lookup(self, scope, key):
        self._prune()
        value = self._snapshots.get(scope)
        if value is None or not isinstance(key, str) or value.key != key:
            raise SearchPageNotice("search.snapshot_unavailable", "这份检索结果已失效或不属于当前任务；没有重新访问搜索引擎。")
        return value

    def begin(self, scope: Hashable, after_miss=None) -> int:
        if scope is None or scope == "":
            raise ValueError("search pages require a caller-owned scope")
        if after_miss is None:
            return 1
        with self._lock:
            attempt = self._lookup(scope, after_miss).attempt
        if attempt >= MAX_MISSED_SEARCHES:
            raise SearchPageNotice("search.no_match", NO_MATCH_FEEDBACK)
        return attempt + 1

    def first(self, scope: Hashable, rows: Sequence[Mapping], attempt=1, *, metadata=None):
        if not 1 <= attempt <= MAX_MISSED_SEARCHES:
            raise ValueError("invalid search attempt")
        visible = []
        for row in rows[:SEARCH_FETCH_LIMIT]:
            item = deepcopy(dict(row))
            for key in ("snippet", "body", "search_excerpt"):
                if isinstance(item.get(key), str):
                    item[key] = project_model_search_snippet(item[key])
            visible.append(item)
        with self._lock:
            self._prune()
            snapshot = _Snapshot(secrets.token_hex(16), self._clock() + self._ttl, attempt,
                                 tuple(visible), deepcopy(dict(metadata or {})))
            self._snapshots[scope] = snapshot
            self._snapshots.move_to_end(scope)
            while len(self._snapshots) > self._capacity:
                self._snapshots.popitem(last=False)
        return self._page(snapshot, 1)

    def read(self, scope: Hashable, snapshot_id: str, page: int):
        with self._lock:
            snapshot = self._lookup(scope, snapshot_id)
        return self._page(snapshot, page)

    @staticmethod
    def _page(snapshot, number):
        count = len(snapshot.rows)
        pages = max(1, (count + PAGE_SIZE - 1) // PAGE_SIZE)
        if type(number) is not int or not 1 <= number <= pages:
            raise SearchPageNotice("search.page_out_of_range", f"本批共{count}条、{pages}页；没有请求搜索引擎。")
        start = (number - 1) * PAGE_SIZE
        more = number < pages
        if more:
            feedback = "若未命中或结果不足，可读取下一页。"
        elif snapshot.attempt == MAX_MISSED_SEARCHES:
            feedback = "若三组检索均无果：" + NO_MATCH_FEEDBACK
        else:
            feedback = "本批已无下一页；如仍无有用结果，可换词并传 after_miss。"
        return {"metadata": deepcopy(snapshot.metadata),
                "rows": deepcopy(list(snapshot.rows[start:start + PAGE_SIZE])), "pagination": {
            "snapshot_id": snapshot.key, "page": number, "page_size": PAGE_SIZE,
            "total_results": count, "total_pages": pages, "has_next": more,
            "attempt": snapshot.attempt, "feedback": feedback,
        }}
