from __future__ import annotations

import fnmatch
import os
from contextlib import contextmanager
from contextvars import ContextVar
from collections.abc import Callable, Iterable
from dataclasses import dataclass
from pathlib import Path, PurePosixPath, PureWindowsPath
from typing import Literal

from ...contracts import ControlMode
from ...errors import (
    HUB_CAPABILITY_CONTROL_MODE_UNSUPPORTED,
    HUB_ENGINEERING_BINARY_FILE_DENIED,
    HUB_ENGINEERING_MANAGED_STATE_DENIED,
    HUB_ENGINEERING_PATH_INVALID,
    HUB_ENGINEERING_PATH_OUTSIDE_ROOT,
    HUB_ENGINEERING_REPARSE_POINT_DENIED,
    HubRuntimeError,
)
from .config import EngineeringConfig, default_project_root
from .directory_access import DirectoryUse, EngineeringDirectoryAccess, validate_path_spelling


def _ambiguous_windows_part(part: str) -> bool:
    is_reserved = getattr(os.path, "isreserved", None)
    return (
        part.endswith((".", " "))
        or any(ord(character) < 32 or character in '<>:"|?*' for character in part)
        or (is_reserved(part) if is_reserved is not None else PureWindowsPath(part).is_reserved())
    )


@dataclass(frozen=True, slots=True)
class ResolvedEngineeringPath:
    root: Path
    path: Path
    relative_path: str
    control_mode: ControlMode
    root_kind: Literal["managed", "attachment_root", "directory_lease"] = "managed"


class EngineeringScopeResolver:
    def __init__(
        self,
        config: EngineeringConfig,
        *,
        project_root: str | Path | None = None,
        workspace_root: str | Path | None = None,
        additional_roots: Callable[[], Iterable[str]] | None = None,
        directory_access: EngineeringDirectoryAccess | None = None,
    ) -> None:
        self.config = config
        self._additional_roots = additional_roots or (lambda: ())
        self.directory_access = directory_access or EngineeringDirectoryAccess()
        self._directory_use: ContextVar[DirectoryUse | None] = ContextVar("engineering_directory_use", default=None)
        self._resource_check: ContextVar[Callable[[], None] | None] = ContextVar("engineering_resource_check", default=None)
        self.project_root = Path(
            project_root or default_project_root()
        ).resolve()
        if not self.project_root.exists() or not self.project_root.is_dir():
            raise HubRuntimeError(
                HUB_ENGINEERING_PATH_INVALID,
                "The engineering project root must be an existing directory.",
            )
        self.workspace_root = Path(
            workspace_root
            or self.project_root / config.workspace_directory
        ).resolve()
        self._assert_within(self.workspace_root, self.project_root)

    @contextmanager
    def operation(self, context, *, process: bool = False, resource_check: Callable[[], None] | None = None):
        use = DirectoryUse(context, requires_write=process)
        token = self._directory_use.set(use)
        resource_token = self._resource_check.set(resource_check)
        try:
            yield use
        finally:
            self._resource_check.reset(resource_token)
            self._directory_use.reset(token)

    def directory_root(self, value: str, *, write: bool) -> Path:
        path = validate_path_spelling(value)
        self._validate_existing_chain(path, Path(path.anchor))
        if not path.is_dir():
            raise HubRuntimeError(HUB_ENGINEERING_PATH_INVALID, "The requested root must be an existing directory.")
        path = path.resolve(strict=True)
        if write:
            self._validate_write_boundary(path, path.name, ControlMode.PROJECT)
        return path

    def ensure_workspace(self) -> None:
        self.workspace_root.mkdir(parents=True, exist_ok=True)
        self._validate_existing_chain(
            self.workspace_root,
            self.project_root,
        )

    def active_root(self, control_mode: ControlMode) -> Path:
        if control_mode == ControlMode.WORKSPACE:
            self.ensure_workspace()
            return self.workspace_root
        if control_mode == ControlMode.PROJECT:
            return self.project_root
        raise HubRuntimeError(
            HUB_CAPABILITY_CONTROL_MODE_UNSUPPORTED,
            "Full-system engineering access is not available.",
        )

    def managed_relative_path(self, path: Path, control_mode: ControlMode) -> str:
        """Express an owner-built path relative to the active managed root."""
        root = self.active_root(control_mode)
        self._assert_within(path, root)
        return path.relative_to(root).as_posix()

    def resolve(
        self,
        relative_path: str,
        control_mode: ControlMode,
        *,
        for_write: bool = False,
    ) -> ResolvedEngineeringPath:
        root = self.active_root(control_mode)
        root_kind: Literal["managed", "attachment_root", "directory_lease"] = "managed"
        requested = Path(relative_path)
        if requested.is_absolute():
            requested = validate_path_spelling(relative_path)
            relative_request = (
                requested.relative_to(root) if self._is_within(requested, root)
                else self._managed_verbatim_relative(requested, root, relative_path)
            )
            if relative_request is None:
                use = self._directory_use.get()
                media_root = next(
                    (candidate for item in self._additional_roots()
                     if (candidate := Path(item).absolute()) == requested
                     or candidate in requested.parents),
                    None,
                )
                if media_root is not None and not for_write and not (use is not None and use.requires_write):
                    root = media_root
                    root_kind = "attachment_root"
                else:
                    if use is None:
                        raise HubRuntimeError(HUB_ENGINEERING_PATH_OUTSIDE_ROOT,
                            "No trusted directory scope is bound to this operation. Request directory access through the normal approval tool first.")
                    root = self.directory_access.resolve(requested, use, write=for_write or use.requires_write)
                    root_kind = "directory_lease"
                self._validate_existing_chain(root, Path(root.anchor))
                self._assert_within(requested, root)
                relative_request = requested.relative_to(root)
            relative_path = relative_request.as_posix()
        normalized = self._normalize_relative(relative_path)
        lexical = root.joinpath(*PurePosixPath(normalized).parts)
        self._validate_existing_chain(lexical, root)
        resolved = lexical.resolve(strict=False)
        self._assert_within(resolved, root)
        relative = resolved.relative_to(root).as_posix()
        if relative == ".":
            relative = "."
        if for_write:
            self._validate_write_boundary(
                resolved,
                relative,
                control_mode,
            )
            if self._is_within(resolved, self.workspace_root / "documents"):
                check = self._resource_check.get()
                # Internal services without an invocation are not public tools.
                # Once a caller is bound, an absent resource gate fails closed.
                if check is None and self._directory_use.get() is not None:
                    raise HubRuntimeError("HUB-ENGINEERING-RESOURCE-AUTHORIZATION-UNAVAILABLE",
                        "The document write has no trusted resource authorization.",
                        details={"disposition": "no_effect", "resource_effect_started": False})
                if check is not None:
                    check()
        else:
            self._validate_read_boundary(
                resolved,
                relative,
                control_mode,
            )
        return ResolvedEngineeringPath(
            root=root,
            path=resolved,
            relative_path=relative,
            control_mode=control_mode,
            root_kind=root_kind,
        )

    def revalidate(
        self,
        resolved_path: ResolvedEngineeringPath,
        *,
        for_write: bool = False,
    ) -> ResolvedEngineeringPath:
        return self.revalidate_member(resolved_path, resolved_path.path, for_write=for_write)

    def revalidate_member(
        self,
        scope: ResolvedEngineeringPath,
        member: Path,
        *,
        for_write: bool = False,
    ) -> ResolvedEngineeringPath:
        self._assert_within(member, scope.path)
        # Keep an already-resolved managed path relative to its authority.
        # Windows may spell the configured root with a verbatim prefix.
        request = member.relative_to(scope.root).as_posix() if scope.root_kind == "managed" else str(member)
        return self.resolve(request, scope.control_mode, for_write=for_write)

    def read_native_attachment_text(self, path, control_mode, start_line, max_lines, max_bytes):
        use = self._directory_use.get()
        if use is None or use.requires_write:
            return None
        requested = validate_path_spelling(path)
        self._validate_read_boundary(requested, requested.name, control_mode)
        return self.directory_access.read_native_attachment_text(use, path, start_line, max_lines, max_bytes)

    def is_sensitive_write(self, relative_path: str) -> bool:
        normalized = relative_path.replace("\\", "/").casefold()
        path = PurePosixPath(normalized)
        for pattern in self.config.sensitive_write_globs:
            folded = pattern.casefold()
            basename_pattern = (
                folded[3:] if folded.startswith("**/") else folded
            )
            if (
                path.match(folded)
                or fnmatch.fnmatchcase(normalized, folded)
                or fnmatch.fnmatchcase(path.name, basename_pattern)
            ):
                return True
        return False

    def is_default_excluded(self, name: str) -> bool:
        folded = name.casefold()
        return any(
            folded == item.casefold()
            for item in self.config.excluded_directory_names
        )

    @staticmethod
    def _normalize_relative(relative_path: str) -> str:
        if not isinstance(relative_path, str):
            raise HubRuntimeError(
                HUB_ENGINEERING_PATH_INVALID,
                "Engineering paths must be strings.",
            )
        value = relative_path.strip()
        if not value:
            value = "."
        if "\x00" in value:
            raise HubRuntimeError(
                HUB_ENGINEERING_PATH_INVALID,
                "Engineering paths cannot contain NUL characters.",
            )
        windows = PureWindowsPath(value)
        posix = PurePosixPath(value.replace("\\", "/"))
        if (
            windows.is_absolute()
            or windows.drive
            or windows.root
            or posix.is_absolute()
            or value.startswith(("\\\\", "//"))
            or ":" in value
        ):
            raise HubRuntimeError(
                HUB_ENGINEERING_PATH_INVALID,
                "Engineering paths must be relative to the active root.",
            )
        parts = posix.parts
        if any(part == ".." for part in parts):
            raise HubRuntimeError(
                HUB_ENGINEERING_PATH_INVALID,
                "Parent path traversal is not allowed.",
            )
        if os.name == "nt" and any(
            _ambiguous_windows_part(part) for part in parts if part != "."
        ):
            raise HubRuntimeError(HUB_ENGINEERING_PATH_INVALID, "Ambiguous Windows path names are not permitted.")
        normalized = PurePosixPath(*(
            part for part in parts if part not in {"", "."}
        )).as_posix()
        return normalized or "."

    @classmethod
    def _managed_verbatim_relative(cls, path: Path, root: Path, spelling: str) -> Path | None:
        """Compare an ordinary absolute request with its verbatim managed root."""
        drive = root.drive
        if (
            os.name != "nt"
            or len(drive) != 6
            or not drive.startswith("\\\\?\\")
            or not drive[4].isascii()
            or not drive[4].isalpha()
            or drive[5] != ":"
            or root.root != "\\"
            or path.root != "\\"
            or path.drive.lower() != drive[4:].lower()
            or any(_ambiguous_windows_part(part) for part in root.parts[1:])
        ):
            return None
        # The public parser trims whitespace and Path construction drops dot segments.
        _, raw_tail = os.path.splitdrive(spelling)
        if spelling != spelling.rstrip() or any(
            _ambiguous_windows_part(part) for part in raw_tail.replace("\\", "/").split("/") if part
        ):
            return None
        ordinary_root = Path(path.anchor, *root.parts[1:])
        try:
            relative = path.relative_to(ordinary_root)
        except ValueError:
            return None
        relative_text = relative.as_posix()
        if relative_text != relative_text.strip():
            return None
        # Verify the ancestor as requested; a case-insensitive lexical match alone
        # does not prove that it is the managed directory.
        ancestor = path.parents[len(relative.parts) - 1] if relative.parts else path
        try:
            if root.is_dir() and root.samefile(ancestor) and not cls._is_reparse_point(ancestor):
                return relative
        except OSError:
            pass
        return None

    def _validate_write_boundary(
        self,
        path: Path,
        relative: str,
        control_mode: ControlMode,
    ) -> None:
        if path.is_file() and path.stat().st_nlink != 1:
            raise HubRuntimeError(HUB_ENGINEERING_PATH_INVALID,
                "Engineering writes do not support multiply linked files.")
        parts = [part.casefold() for part in path.parts]
        if ".git" in parts:
            raise HubRuntimeError(
                HUB_ENGINEERING_MANAGED_STATE_DENIED,
                "The .git directory is read-only to engineering tools.",
            )
        managed = (self.project_root / self.config.managed_state_directory).resolve(strict=False)
        if not self._is_within(path, managed):
            return
        if self.workspace_root != self.project_root and self._is_within(path, self.workspace_root):
            return
        raise HubRuntimeError(
            HUB_ENGINEERING_MANAGED_STATE_DENIED,
            "System-managed Beichen runtime state cannot be edited directly.",
        )

    def _validate_read_boundary(
        self,
        path: Path,
        relative: str,
        control_mode: ControlMode,
    ) -> None:
        managed = (self.project_root / self.config.managed_state_directory).resolve(strict=False)
        if not self._is_within(path, managed):
            return
        name = path.name.casefold()
        if (
            ".sqlite" in name
            or name.endswith((".db", ".db-wal", ".db-shm"))
        ):
            raise HubRuntimeError(
                HUB_ENGINEERING_BINARY_FILE_DENIED,
                "SQLite runtime databases are not ordinary text files.",
            )

    @classmethod
    def _validate_existing_chain(cls, path: Path, root: Path) -> None:
        if cls._is_reparse_point(root):
            raise HubRuntimeError(
                HUB_ENGINEERING_REPARSE_POINT_DENIED,
                "Symbolic links and junctions are not traversed.",
            )
        cls._assert_within(path.resolve(strict=False), root)
        current = root
        try:
            relative_parts = path.relative_to(root).parts
        except ValueError as exc:
            raise HubRuntimeError(
                HUB_ENGINEERING_PATH_OUTSIDE_ROOT,
                "The engineering path escaped its active root.",
            ) from exc
        for part in relative_parts:
            current = current / part
            if not current.exists() and not current.is_symlink():
                continue
            if cls._is_reparse_point(current):
                raise HubRuntimeError(
                    HUB_ENGINEERING_REPARSE_POINT_DENIED,
                    "Symbolic links and junctions are not traversed.",
                )

    @staticmethod
    def _is_reparse_point(path: Path) -> bool:
        is_junction = getattr(os.path, "isjunction", None)
        return path.is_symlink() or bool(
            is_junction is not None and is_junction(path)
        )

    @classmethod
    def _assert_within(cls, path: Path, root: Path) -> None:
        if not cls._is_within(path, root):
            raise HubRuntimeError(
                HUB_ENGINEERING_PATH_OUTSIDE_ROOT,
                "The engineering path escaped its active root.",
            )

    @staticmethod
    def _is_within(path: Path, root: Path) -> bool:
        try:
            common = os.path.commonpath(
                [
                    os.path.normcase(str(path)),
                    os.path.normcase(str(root)),
                ]
            )
        except ValueError:
            return False
        return common == os.path.normcase(str(root))
