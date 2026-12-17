from __future__ import annotations

from collections.abc import Callable, Iterable, Iterator
from dataclasses import dataclass, field


class MaterialError(Exception):
    def __init__(self, code: str, message: str) -> None:
        super().__init__(message)
        self.code = code
        self.detail = message


@dataclass(frozen=True)
class Text:
    text: str
    role: str = "paragraph"
    level: int | None = None


@dataclass(frozen=True)
class Picture:
    data: bytes | Callable[[], bytes]
    suffix: str
    alt: str = ""
    role: str = "figure"
    source_ref: str = ""
    region: tuple[float, float, float, float] | None = None


Block = Text | Picture


@dataclass(frozen=True)
class Unit:
    source_label: str
    blocks: list[Block]
    kind: str
    heading: str = ""
    warnings: tuple[str, ...] = ()
    details: dict[str, object] = field(default_factory=dict)


@dataclass(frozen=True)
class Document:
    title: str
    total: int
    read: Callable[[int], Unit]
    scan_image: Callable[[int], bytes | None] | None = None


TARGET_UNIT_CHARS = 12_000
TARGET_BLOCK_CHARS = 6_000
TXT_SOURCE_SEPARATORS_SINCE = 2


def uses_source_separators(source_format: str, reader_revision: int) -> bool:
    return source_format == ".txt" and reader_revision >= TXT_SOURCE_SEPARATORS_SINCE


def text_blocks(value: str, role: str = "paragraph", level: int | None = None) -> Iterator[Text]:
    if not value.strip():
        return
    for start in range(0, len(value), TARGET_BLOCK_CHARS):
        yield Text(value[start:start + TARGET_BLOCK_CHARS], role, level if start == 0 else None)


def group_blocks(blocks: Iterable[Block]) -> Iterator[tuple[str, list[Block]]]:
    heading = ""
    current: list[Block] = []
    chars = 0
    for block in blocks:
        new_heading = isinstance(block, Text) and block.level is not None
        if current and (new_heading or chars >= TARGET_UNIT_CHARS or len(current) >= 64):
            yield heading, current
            current, chars = [], 0
        if new_heading:
            heading = block.text.strip()
        if isinstance(block, Text):
            chars += len(block.text)
        current.append(block)
    if current:
        yield heading, current
