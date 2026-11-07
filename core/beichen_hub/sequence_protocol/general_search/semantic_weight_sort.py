"""Semantic Weight Sort script for General Search Sequence Protocol."""

from typing import Any, Dict, List


def simple_relevance_score(result: Dict[str, Any], query: str) -> float:
    """Calculate a simple relevance score based on term frequency."""
    score = 0.0
    query_terms = query.lower().split()
    
    title = result.get("title", "").lower()
    body = result.get("body", "").lower()
    
    for term in query_terms:
        if term in title:
            score += 2.0
        if term in body:
            score += 1.0
    
    return score


def deduplicate_results(results: List[Dict[str, Any]]) -> List[Dict[str, Any]]:
    """Remove duplicate results based on URL."""
    seen_urls = set()
    unique_results = []
    
    for result in results:
        url = result.get("href", "")
        if url not in seen_urls:
            seen_urls.add(url)
            unique_results.append(result)
    
    return unique_results


def run(
    results: List[Dict[str, Any]] = None,
    query: str = "",
    **kwargs: Any,
) -> Dict[str, Any]:
    """Entry point for the script node."""
    # The preceding search owns its result list, including an empty list.
    if "_full_results" in kwargs:
        results = kwargs["_full_results"]
    elif results is None:
        results = kwargs.get("top_5", [])
    
    # Try to get query from context
    if not query:
        query = kwargs.get("query", "")
    
    # Deduplicate
    unique_results = deduplicate_results(results)
    
    # Sort by relevance
    sorted_results = sorted(
        unique_results,
        key=lambda x: simple_relevance_score(x, query),
        reverse=True,
    )
    
    # Create summaries
    summaries = []
    for i, result in enumerate(sorted_results[:5]):
        summary = {
            "rank": i + 1,
            "title": result.get("title", ""),
            "url": result.get("href", ""),
        }
        summaries.append(summary)
    
    return {
        "success": bool(kwargs.get("success", bool(results))),
        "query": query,
        "original_count": len(results),
        "unique_count": len(unique_results),
        "top_5_summaries": summaries,
        "_full_sorted_results": sorted_results,
        **{
            key: kwargs[key]
            for key in (
                "backend", "search_source", "is_mock", "warning", "result_count",
                "truncated",
            )
            if key in kwargs
        },
    }


# Protocol Interface Card definition
_card = {
    "kind": "script",
    "ref_id": "core/beichen_hub/sequence_protocol/general_search/semantic_weight_sort.py",
    "display_name": "Semantic Weight Sort",
    "description": "Deduplicate, sort, and summarize search results based on simple relevance scoring.",
    "source": "general_search",
}
