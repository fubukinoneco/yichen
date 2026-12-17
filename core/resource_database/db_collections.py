"""Logical databases own memberships, not copies of resources or slices."""

from __future__ import annotations

import heapq
import re
import sqlite3
import unicodedata
from bisect import bisect_right
from contextlib import closing
from pathlib import Path
from uuid import uuid4

from .publication import DatabaseIndexError


COLLECTION_COMMANDS = {
    "database_collections": (),
    "database_collection_create": ("name",),
    "database_collection_detail": ("id",),
    "database_collection_members": ("id", "action", "items"),
    "database_collection_search": ("id", "query", "mode"),
    "database_collection_search_page": ("id", "query", "mode", "offset", "limit"),
}
IDENTITY = ("entry_id", "resource_id", "item_id")
SEARCH_LIMIT = 100
_EOL = r"(?:\r\n|\r(?!\n)|\n)"
_PARAGRAPH_BREAK = re.compile(rf"{_EOL}[^\S\r\n]*{_EOL}(?:[^\S\r\n]*{_EOL})*|[\u2028\u2029]")
_WORD = re.compile(r"\S+")
_CJK_LETTER_NAMES = ("CJK UNIFIED IDEOGRAPH-", "CJK COMPATIBILITY IDEOGRAPH-", "IDEOGRAPHIC NUMBER ZERO",
                     "HIRAGANA LETTER ", "KATAKANA LETTER ", "HALFWIDTH KATAKANA LETTER ", "HANGUL SYLLABLE ")


def _identity(row):
    if not isinstance(row, dict):
        raise DatabaseIndexError("resource_manager.invalid_arguments")
    key = tuple(row.get(k) for k in IDENTITY)
    if (not isinstance(key[0], str) or not key[0] or type(key[1]) is not int or key[1] <= 0
            or not isinstance(key[2], str) or not key[2]):
        raise DatabaseIndexError("resource_manager.invalid_arguments")
    return key


def _label(row):
    return {k: row[k] for k in (*IDENTITY, "package_name", "item_name")}


def _fold_word(value):
    return " ".join(unicodedata.normalize("NFKC", value).casefold().split())


def _paragraph_ranges(value):
    start = 0
    for blank in _PARAGRAPH_BREAK.finditer(value):
        yield start, blank.start()
        start = blank.end()
    yield start, len(value)


def _search_passages(value):
    for start, end in _paragraph_ranges(value):
        parts, spans = [], []
        offset = 0
        for word in _WORD.finditer(value, start, end):
            folded = _fold_word(word[0])
            if not folded:
                continue
            left, right = word.span()
            if spans:
                previous_end = spans[-1][2]
                soft = (value[previous_end:left] in ("\n", "\r\n", "\r")
                        and unicodedata.name(value[previous_end - 1], "").startswith(_CJK_LETTER_NAMES)
                        and unicodedata.name(value[left], "").startswith(_CJK_LETTER_NAMES))
                if not soft:
                    parts.append(" ")
                    offset += 1
            spans.append((offset, left, right, folded))
            parts.append(folded)
            offset += len(folded)
        if spans:
            yield "".join(parts), spans


def _normalized(value):
    return "\n\n".join(passage for passage, _ in _search_passages(value))


def _excerpt(source, spans, pos):
    # The search view omits some whitespace and can expand characters under NFKC.
    offset, left, right, folded = spans[bisect_right(spans, pos, key=lambda span: span[0]) - 1]
    word = source[left:right]
    relative = pos - offset
    if word == folded or word.isascii():
        anchor = left + min(relative, len(word))
    else:
        low, high = 0, len(word)
        while low < high:
            mid = (low + high) // 2
            if len(_fold_word(word[:mid + 1])) <= relative:
                low = mid + 1
            else:
                high = mid
        anchor = left + low
    first, last = spans[0][1], spans[-1][2]
    start = max(first, anchor - 44)
    stop = min(last, start + 180)
    return ("…" if start > first else "") + source[start:stop] + ("…" if stop < last else "")


def _values(value):
    if isinstance(value, dict):
        for child in value.values():
            yield from _values(child)
    elif isinstance(value, (list, tuple)):
        for child in value:
            yield from _values(child)
    elif isinstance(value, (str, int, float)) and not isinstance(value, bool):
        yield str(value)


def _match(query, field, fuzzy):
    pos = field.find(query)
    if pos >= 0:
        return 1.0, pos
    if not fuzzy:
        return 0, 0
    # Compare neighbouring character pairs in a local window, not unrelated
    # words scattered across a long chapter. Works without a CJK tokenizer.
    terms = query.split()
    if len(terms) > 1:
        locations = [field.find(term) for term in terms]
        if min(locations) >= 0:
            return 0.84, min(locations)
    compact = query.replace(" ", "")
    if len(compact) < 3:
        return 0, 0
    grams = set(zip(compact, compact[1:]))
    needles = ["".join(g) for g in grams]
    anchors = [pos for gram in needles if (pos := field.find(gram)) >= 0]
    if len(anchors) / len(needles) < 0.5:
        return 0, 0
    radius = len(query) + 8
    best = (0, 0)
    for pos in sorted(set(anchors)):
        nearby = field[max(0, pos - radius):pos + radius].replace(" ", "")
        fraction = sum(gram in nearby for gram in needles) / len(needles)
        if fraction >= 0.5 and fraction > best[0]:
            best = fraction, pos
    return best[0] * 0.79, best[1]


def _rank(query, row, fuzzy):
    if not query or "\n\n" in query:
        return 0, ""
    best_score = 0
    best = None
    context_priority = (0, False)
    context = None
    for name, weight in (("title", 1.5), ("tags", 1.3), ("summary", 1.15),
                         ("attributes", 1.1), ("text", 1.0)):
        for raw in _values(row.get(name)):
            for passage, spans in _search_passages(raw):
                score, pos = _match(query, passage, fuzzy)
                if not score:
                    continue
                weighted_score = score * weight
                if weighted_score > best_score:
                    best_score = weighted_score
                    best = name, raw, spans, pos
                # Reuse the actual passage match instead of searching the slice again for an excerpt.
                priority = (score, name == "text")
                if name in ("summary", "text") and priority > context_priority:
                    context_priority = priority
                    context = raw, spans, pos
    if best is None:
        return 0, ""
    name, source, spans, pos = best
    if name not in ("summary", "text") and context is not None:
        source, spans, pos = context
    return best_score, _excerpt(source, spans, pos)


class DatabaseCollections:
    def __init__(self, root: Path, index):
        self.path = root / "collections.sqlite3"
        self.index = index
        with closing(self.connect()) as db:
            db.executescript("""
                CREATE TABLE IF NOT EXISTS collections(id TEXT PRIMARY KEY, name TEXT NOT NULL);
                CREATE TABLE IF NOT EXISTS members(
                    collection_id TEXT NOT NULL REFERENCES collections(id),
                    entry_id TEXT NOT NULL, resource_id INTEGER NOT NULL, item_id TEXT NOT NULL,
                    package_name TEXT NOT NULL, item_name TEXT NOT NULL,
                    PRIMARY KEY(collection_id,entry_id,resource_id,item_id)
                );
            """)

    def connect(self):
        db = sqlite3.connect(self.path)
        db.row_factory = sqlite3.Row
        db.execute("PRAGMA foreign_keys=ON")
        return db

    def eligible(self):
        return {_identity(row): _label(row) for row in self.index.indexed_items()}

    def invoke(self, command, args):
        if command not in COLLECTION_COMMANDS or not isinstance(args, dict) or set(args) != set(COLLECTION_COMMANDS[command]):
            raise DatabaseIndexError("resource_manager.invalid_arguments")
        with closing(self.connect()) as db, db:
            if command == "database_collections":
                rows = db.execute("""SELECT c.id,c.name,count(m.item_id) AS member_count FROM collections c
                                   LEFT JOIN members m ON m.collection_id=c.id GROUP BY c.id ORDER BY c.rowid""")
                return {"collections": [dict(row) for row in rows], "eligible": list(self.eligible().values())}
            if command == "database_collection_create":
                name = args["name"]
                if not isinstance(name, str) or not 0 < len(name.strip()) <= 160:
                    raise DatabaseIndexError("resource_manager.collection_name_required")
                key = uuid4().hex
                db.execute("INSERT INTO collections(id,name) VALUES (?,?)", (key, name.strip()))
                return {"id": key}

            key = args["id"]
            if not isinstance(key, str):
                raise DatabaseIndexError("resource_manager.invalid_arguments")
            collection = db.execute("SELECT id,name FROM collections WHERE id=?", (key,)).fetchone()
            if collection is None:
                raise DatabaseIndexError("resource_manager.collection_not_found")
            if command == "database_collection_members":
                return self.change_members(db, key, args)
            members = [dict(row) for row in db.execute("""SELECT entry_id,resource_id,item_id,package_name,item_name
                       FROM members WHERE collection_id=? ORDER BY rowid""", (key,))]
            if command == "database_collection_detail":
                available = self.eligible()
                return {**dict(collection), "members": [
                    dict(available.get(_identity(row), row), available=_identity(row) in available) for row in members]}
        if command == "database_collection_search_page":
            offset, limit = args["offset"], args["limit"]
            if type(offset) is not int or not 0 <= offset < 1 << 53 or type(limit) is not int or not 1 <= limit <= 100:
                raise DatabaseIndexError("resource_manager.invalid_arguments")
            return self.search(members, args["query"], args["mode"], page=(offset, limit))
        return self.search(members, args["query"], args["mode"])

    def change_members(self, db, key, args):
        if not isinstance(args["items"], list) or args["action"] not in ("add", "remove"):
            raise DatabaseIndexError("resource_manager.invalid_arguments")
        targets = list(dict.fromkeys(_identity(row) for row in args["items"]))
        if args["action"] == "add":
            eligible = self.eligible()
            if any(target not in eligible for target in targets):
                raise DatabaseIndexError("resource_manager.collection_item_not_indexed")
            db.executemany("""INSERT OR IGNORE INTO members
                           (collection_id,entry_id,resource_id,item_id,package_name,item_name) VALUES(?,?,?,?,?,?)""",
                           [(key, *t, eligible[t]["package_name"], eligible[t]["item_name"]) for t in targets])
        else:
            db.executemany("DELETE FROM members WHERE collection_id=? AND entry_id=? AND resource_id=? AND item_id=?",
                           [(key, *t) for t in targets])
        return {"changed": db.total_changes}

    def search(self, members, query, mode, *, page=None):
        if not isinstance(query, str) or not 0 < len(query.strip()) <= 320 or mode not in ("literal", "fuzzy"):
            raise DatabaseIndexError("resource_manager.invalid_arguments")
        query = _normalized(query)
        labels = {_identity(row): row for row in members}
        unavailable = set()
        total = 0

        def candidates():
            nonlocal total
            if not labels:
                return
            for row in self.index.indexed_slices(list(labels), on_unavailable=lambda key, reason: unavailable.add(key)):
                key = _identity(row)
                if key not in labels:
                    continue
                score, excerpt = _rank(query, row, mode == "fuzzy")
                if score:
                    total += 1
                    hit = {**labels[key], "slice_id": row["slice_id"], "title": row["title"], "excerpt": excerpt}
                    if page is not None:
                        hit.update({field: row[field] for field in ("method", "publication_ref") if field in row})
                    yield score, hit

        offset, limit = page or (0, SEARCH_LIMIT)
        # Count all matches in one pass; keep only the ranked prefix needed for this page.
        top = heapq.nlargest(offset + limit, candidates(), key=lambda pair: pair[0])
        start = offset if offset < total else max(0, (total - 1) // limit * limit)
        result = {"hits": [hit for _, hit in top[start:start + limit]], "truncated": page is None and total > limit,
                  "unavailable_count": len(unavailable)}
        if page is not None:
            result.update(total=total, offset=start, limit=limit, next_offset=start + limit if start + limit < total else None,
                          previous_offset=max(0, start - limit) if start else None)
        return result
