"""Approved provider-owned search variants and terminal evidence."""

from __future__ import annotations

from urllib.parse import urlsplit


def native_search_kind(channel) -> str | None:
    if channel.channel_role != "chat" or not channel.native_web_search_enabled:
        return None
    endpoint = channel.base_url.rstrip("/").lower()
    variant = channel.options.get("api_variant", "openai_chat_completions")
    return {
        ("openai", "openai", "responses", "https://api.openai.com/v1"): "openai_responses",
        ("qwen", "qwen", "openai_chat_completions", "https://dashscope.aliyuncs.com/compatible-mode/v1"): "qwen_chat",
        ("glm", "glm", "openai_chat_completions", "https://open.bigmodel.cn/api/paas/v4"): "glm_chat",
        ("volcengine", "volcengine", "openai_chat_completions", "https://ark.cn-beijing.volces.com/api/v3"): "volcengine_responses",
    }.get((channel.provider_id, channel.adapter, variant, endpoint))


def search_receipt(kind, sources, *, empty_is_success=False) -> dict:
    values = []
    seen = set()
    for source in sources:
        if isinstance(source, str):
            source = {"url": source}
        if not isinstance(source, dict):
            continue
        url, title = source.get("url", source.get("link")), source.get("title", "")
        if not isinstance(url, str) or not 0 < len(url) <= 2048 or url in seen:
            continue
        try:
            parsed = urlsplit(url)
            if parsed.scheme not in {"https", "http"} or not parsed.hostname or parsed.username is not None:
                continue
        except ValueError:
            continue
        seen.add(url)
        values.append({"url": url, "title": title[:256] if isinstance(title, str) else ""})
        if len(values) >= 128:
            break
    return {"status": "succeeded" if values or empty_is_success else "no_results",
            "provider": kind, "sources": values, "result_count": len(values)}


def collect_search_sources(value, *, depth=0):
    if depth >= 6:
        return
    if isinstance(value, list):
        for element in value[:128]:
            yield from collect_search_sources(element, depth=depth + 1)
    elif isinstance(value, dict):
        if isinstance(value.get("url", value.get("link")), str):
            yield value
        for key in ("search_results", "search_result", "results", "sources", "citations"):
            if key in value:
                yield from collect_search_sources(value[key], depth=depth + 1)
    elif isinstance(value, str):
        yield value
