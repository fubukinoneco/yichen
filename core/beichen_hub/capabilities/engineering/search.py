from __future__ import annotations

import fnmatch
import json
import os
from collections.abc import Callable, Iterator
from dataclasses import dataclass
from pathlib import Path, PurePosixPath, PureWindowsPath
from time import monotonic
from typing import Any

from ...contracts import ControlMode
from ...errors import (
    HUB_CAPABILITY_EXECUTION_CANCELLED,
    HUB_ENGINEERING_BINARY_FILE_DENIED,
    HUB_ENGINEERING_PATH_INVALID,
    HUB_ENGINEERING_PATH_NOT_FOUND,
    HUB_ENGINEERING_PATH_TYPE_INVALID,
    HUB_ENGINEERING_REPARSE_POINT_DENIED,
    HubRuntimeError,
)
from .config import EngineeringConfig
from .scope import EngineeringScopeResolver, ResolvedEngineeringPath

PATH_SEARCH_BUDGET_SECONDS = 8.0


@dataclass
class _SearchScan:
    entries_scanned: int = 0
    limit_reached: bool = False
    deadline: float | None = None
    depth_limited: bool = False
    time_limited: bool = False

    def out_of_time(self) -> bool:
        if self.deadline is not None and monotonic() >= self.deadline:
            self.time_limited = True
        return self.time_limited

    def result_fields(self, truncation_reason: str | None) -> dict[str, Any]:
        reason = truncation_reason
        if reason is None:
            if self.time_limited:
                reason = "scan_time_limit"
            elif self.limit_reached:
                reason = "scan_entry_limit"
            elif self.depth_limited:
                reason = "scan_depth_limit"
        return {
            "entries_scanned": self.entries_scanned,
            "truncation_reason": reason,
            "outcome": "limit_exceeded" if reason else "complete",
            "limit_reached": reason is not None,
        }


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
        max_depth: int | None = None,
        cancellation_check: Callable[[], bool] | None = None,
    ) -> dict[str, Any]:
        self._check_cancelled(cancellation_check)
        scan = _SearchScan(deadline=monotonic() + PATH_SEARCH_BUDGET_SECONDS)
        search_root = self.resolver.resolve(root, control_mode)
        self._require_directory(search_root.path)
        normalized_pattern = self._validate_pattern(pattern)
        actual_limit = min(limit, self.config.max_search_matches)
        matches: list[dict[str, Any]] = []
        truncation_reason = None
        for path, is_directory in self._walk(search_root, scan, cancellation_check, max_depth=max_depth):
            path_kind = "directory" if is_directory else "file"
            if kind != "any" and path_kind != kind:
                continue
            relative = path.relative_to(search_root.root).as_posix()
            local = path.relative_to(search_root.path).as_posix()
            if not self._matches(normalized_pattern, local, path.name):
                continue
            if len(matches) >= actual_limit:
                truncation_reason = "result_match_limit"
                break
            matches.append(
                {
                    "path": relative,
                    "query_relative_path": local,
                    "kind": path_kind,
                }
            )
        self._check_cancelled(cancellation_check)
        self.resolver.revalidate(search_root)
        return {
            "root": search_root.relative_path,
            "root_kind": search_root.root_kind,
            "pattern": normalized_pattern,
            "matches": matches,
            **scan.result_fields(truncation_reason),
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
        cancellation_check: Callable[[], bool] | None = None,
    ) -> dict[str, Any]:
        self._check_cancelled(cancellation_check)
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
        scan = _SearchScan()
        truncation_reason = None
        output_bytes = 0
        for path, is_directory in self._walk(search_root, scan, cancellation_check):
            if is_directory:
                continue
            local = path.relative_to(search_root.path).as_posix()
            if not any(
                self._matches(pattern, local, path.name)
                for pattern in patterns
            ):
                continue
            if not path.is_file():
                continue
            if files_examined >= self.config.max_search_files:
                truncation_reason = "text_file_limit"
                break
            files_examined += 1
            try:
                resolved = self.resolver.revalidate_member(search_root, path)
                if resolved.path != path:
                    skipped_binary += 1
                    continue
                if resolved.path.stat().st_size > self.config.max_search_file_bytes:
                    skipped_large += 1
                    continue
                with resolved.path.open(
                    "r",
                    encoding="utf-8-sig",
                    newline="",
                ) as handle:
                    for line_number, line in enumerate(handle, start=1):
                        self._check_cancelled(cancellation_check)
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
                            "path": path.relative_to(search_root.root).as_posix(),
                            "query_relative_path": local,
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
                        if len(matches) >= actual_limit:
                            truncation_reason = "result_match_limit"
                            break
                        if output_bytes + encoded_size > self.config.max_search_output_bytes:
                            truncation_reason = "result_byte_limit"
                            break
                        matches.append(item)
                        output_bytes += encoded_size
                    if truncation_reason is not None:
                        break
            except (UnicodeDecodeError, OSError):
                skipped_binary += 1
            except HubRuntimeError as exc:
                if exc.code not in {
                    HUB_ENGINEERING_BINARY_FILE_DENIED,
                    HUB_ENGINEERING_PATH_INVALID,
                    HUB_ENGINEERING_REPARSE_POINT_DENIED,
                }:
                    raise
                skipped_binary += 1
        self._check_cancelled(cancellation_check)
        self.resolver.revalidate(search_root)
        return {
            "root": search_root.relative_path,
            "root_kind": search_root.root_kind,
            "text": text,
            "case_sensitive": case_sensitive,
            "file_globs": patterns,
            "matches": matches,
            "files_examined": files_examined,
            "skipped_binary_or_denied_files": skipped_binary,
            "skipped_large_files": skipped_large,
            **scan.result_fields(truncation_reason),
        }

    def _walk(
        self,
        root: ResolvedEngineeringPath,
        scan: _SearchScan,
        cancellation_check: Callable[[], bool] | None,
        *,
        max_depth: int | None = None,
    ) -> Iterator[tuple[Path, bool]]:
        stack = [(root.path, 1)]
        while stack and not scan.limit_reached and not scan.out_of_time():
            self._check_cancelled(cancellation_check)
            directory, depth = stack.pop()
            current = self.resolver.revalidate_member(root, directory)
            if current.path != directory:
                continue
            if scan.out_of_time():
                return
            children: list[os.DirEntry[str]] = []
            # Path.iterdir may eagerly materialize the whole directory. Bound
            # collection here, before sorting, filtering or descending.
            with os.scandir(current.path) as entries:
                iterator = iter(entries)
                while scan.entries_scanned < self.config.max_search_entries:
                    self._check_cancelled(cancellation_check)
                    if scan.out_of_time():
                        return
                    entry = next(iterator, None)
                    if entry is None:
                        break
                    scan.entries_scanned += 1
                    children.append(entry)
                else:
                    # No extra enumeration to distinguish exact fit from overflow.
                    scan.limit_reached = True
            queued_directories: list[tuple[Path, int]] = []
            for entry in sorted(children, key=lambda item: (item.name.casefold(), item.name)):
                self._check_cancelled(cancellation_check)
                if scan.out_of_time():
                    return
                child = current.path / entry.name
                if EngineeringScopeResolver._is_reparse_point(child):
                    continue
                is_directory = entry.is_dir(follow_symlinks=False)
                if is_directory and self.resolver.is_default_excluded(child.name):
                    continue
                yield child, is_directory
                if is_directory:
                    if max_depth is not None and depth >= max_depth:
                        scan.depth_limited = True
                    else:
                        queued_directories.append((child, depth + 1))
            stack.extend(reversed(queued_directories))

    @staticmethod
    def _check_cancelled(check: Callable[[], bool] | None) -> None:
        if check is not None and check():
            raise HubRuntimeError(
                HUB_CAPABILITY_EXECUTION_CANCELLED,
                "The engineering search was cancelled.",
            )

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
