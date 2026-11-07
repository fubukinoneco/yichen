from __future__ import annotations

import fnmatch
import json
from pathlib import Path, PurePosixPath, PureWindowsPath
from typing import Any, Iterator

from ...contracts import ControlMode
from ...errors import (
    HUB_ENGINEERING_PATH_INVALID,
    HUB_ENGINEERING_PATH_NOT_FOUND,
    HUB_ENGINEERING_PATH_TYPE_INVALID,
    HubRuntimeError,
)
from .config import EngineeringConfig
from .scope import EngineeringScopeResolver


class EngineeringSearchService:
    def __init__(
        self,
        resolver: EngineeringScopeResolver,
        config: EngineeringConfig,
    ) -> None:
        self.resolver = resolver
        self.config = config

    def search_paths(
        self,
        *,
        root: str,
        pattern: str,
        kind: str,
        limit: int,
        control_mode: ControlMode,
    ) -> dict[str, Any]:
        search_root = self.resolver.resolve(root, control_mode)
        self._require_directory(search_root.path)
        normalized_pattern = self._validate_pattern(pattern)
        actual_limit = min(limit, self.config.max_search_matches)
        matches: list[dict[str, Any]] = []
        limit_reached = False
        for path in self._walk(search_root.path):
            path_kind = "directory" if path.is_dir() else "file"
            if kind != "any" and path_kind != kind:
                continue
            relative = path.relative_to(search_root.root).as_posix()
            local = path.relative_to(search_root.path).as_posix()
            if not self._matches(normalized_pattern, local, path.name):
                continue
            if len(matches) >= actual_limit:
                limit_reached = True
                break
            matches.append(
                {
                    "path": relative,
                    "kind": path_kind,
                }
            )
        return {
            "root": search_root.relative_path,
            "pattern": normalized_pattern,
            "matches": matches,
            "outcome": (
                "limit_exceeded" if limit_reached else "complete"
            ),
            "limit_reached": limit_reached,
        }

    def search_text(
        self,
        *,
        root: str,
        text: str,
        case_sensitive: bool,
        file_globs: list[str],
        limit: int,
        control_mode: ControlMode,
    ) -> dict[str, Any]:
        search_root = self.resolver.resolve(root, control_mode)
        self._require_directory(search_root.path)
        patterns = [
            self._validate_pattern(pattern) for pattern in file_globs
        ]
        needle = text if case_sensitive else text.casefold()
        actual_limit = min(limit, self.config.max_search_matches)
        matches: list[dict[str, Any]] = []
        files_examined = 0
        skipped_binary = 0
        skipped_large = 0
        limit_reached = False
        output_bytes = 0
        for path in self._walk(search_root.path):
            if not path.is_file():
                continue
            local = path.relative_to(search_root.path).as_posix()
            if not any(
                self._matches(pattern, local, path.name)
                for pattern in patterns
            ):
                continue
            if files_examined >= self.config.max_search_files:
                limit_reached = True
                break
            files_examined += 1
            if path.stat().st_size > self.config.max_search_file_bytes:
                skipped_large += 1
                continue
            try:
                resolved = self.resolver.resolve(
                    path.relative_to(search_root.root).as_posix(),
                    control_mode,
                )
                with resolved.path.open(
                    "r",
                    encoding="utf-8-sig",
                    newline="",
                ) as handle:
                    for line_number, line in enumerate(handle, start=1):
                        haystack = line if case_sensitive else line.casefold()
                        if needle not in haystack:
                            continue
                        display = line.rstrip("\r\n")
                        line_truncated = False
                        if (
                            len(display)
                            > self.config.max_search_line_characters
                        ):
                            display = display[
                                : self.config.max_search_line_characters
                            ]
                            line_truncated = True
                        item = {
                            "path": resolved.relative_path,
                            "line_number": line_number,
                            "line": display,
                            "line_truncated": line_truncated,
                        }
                        encoded_size = len(
                            json.dumps(
                                item,
                                ensure_ascii=False,
                                separators=(",", ":"),
                            ).encode("utf-8")
                        )
                        if (
                            len(matches) >= actual_limit
                            or output_bytes + encoded_size
                            > self.config.max_search_output_bytes
                        ):
                            limit_reached = True
                            break
                        matches.append(item)
                        output_bytes += encoded_size
                    if limit_reached:
                        break
            except (UnicodeDecodeError, OSError, HubRuntimeError):
                skipped_binary += 1
                continue
        return {
            "root": search_root.relative_path,
            "text": text,
            "case_sensitive": case_sensitive,
            "file_globs": patterns,
            "matches": matches,
            "files_examined": files_examined,
            "skipped_binary_or_denied_files": skipped_binary,
            "skipped_large_files": skipped_large,
            "outcome": (
                "limit_exceeded" if limit_reached else "complete"
            ),
            "limit_reached": limit_reached,
        }

    def _walk(self, root: Path) -> Iterator[Path]:
        stack = [root]
        while stack:
            current = stack.pop()
            children = sorted(
                current.iterdir(),
                key=lambda item: (item.name.casefold(), item.name),
                reverse=True,
            )
            queued_directories: list[Path] = []
            for child in reversed(children):
                if EngineeringScopeResolver._is_reparse_point(child):
                    continue
                if (
                    child.is_dir()
                    and self.resolver.is_default_excluded(child.name)
                ):
                    continue
                yield child
                if child.is_dir():
                    queued_directories.append(child)
            stack.extend(reversed(queued_directories))

    @staticmethod
    def _matches(pattern: str, relative: str, name: str) -> bool:
        if pattern in {"*", "**", "**/*"}:
            return True
        return (
            PurePosixPath(relative).match(pattern)
            or fnmatch.fnmatchcase(relative, pattern)
            or fnmatch.fnmatchcase(name, pattern)
        )

    @staticmethod
    def _validate_pattern(pattern: str) -> str:
        value = pattern.strip().replace("\\", "/")
        windows = PureWindowsPath(value)
        posix = PurePosixPath(value)
        if (
            not value
            or windows.is_absolute()
            or windows.drive
            or posix.is_absolute()
            or ".." in posix.parts
            or ":" in value
        ):
            raise HubRuntimeError(
                HUB_ENGINEERING_PATH_INVALID,
                "Search patterns must be relative and cannot traverse parents.",
            )
        return value

    @staticmethod
    def _require_directory(path: Path) -> None:
        if not path.exists():
            raise HubRuntimeError(
                HUB_ENGINEERING_PATH_NOT_FOUND,
                "The search root does not exist.",
            )
        if not path.is_dir():
            raise HubRuntimeError(
                HUB_ENGINEERING_PATH_TYPE_INVALID,
                "The search root is not a directory.",
            )
