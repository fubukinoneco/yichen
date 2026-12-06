'''Collect manifest-declared local LLM assets without importing application code.

Sources remain authoritative in the legacy local_deploy directory. Only their
PyInstaller destinations change. Content hashing belongs to the release gate.
'''

from __future__ import annotations

import json
import os
import stat
from pathlib import Path, PurePosixPath


_MANIFEST_NAME = 'local_llm_assets.json'
_DESTINATION = PurePosixPath('core/shared/local_llm')
_REPARSE_POINT = getattr(stat, 'FILE_ATTRIBUTE_REPARSE_POINT', 0x400)


def _object(value: object, label: str) -> dict:
    if not isinstance(value, dict):
        raise ValueError(f'{label} must be an object')
    return value


def _array(value: object, label: str) -> list:
    if not isinstance(value, list):
        raise ValueError(f'{label} must be an array')
    return value


def _unique_object(pairs: list[tuple[str, object]]) -> dict:
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError(f'duplicate JSON key: {key}')
        result[key] = value
    return result


def _relative_path(value: object, label: str) -> PurePosixPath:
    if (
        not isinstance(value, str)
        or not value
        or '\\' in value
        or ':' in value
        or any(ord(character) < 32 for character in value)
    ):
        raise ValueError(f'invalid relative manifest path for {label}: {value!r}')
    # Check the original spelling before PurePosixPath normalizes dot segments.
    parts = value.split('/')
    if any(
        part in ('', '.', '..') or part.endswith((' ', '.'))
        for part in parts
    ):
        raise ValueError(f'invalid relative manifest path for {label}: {value!r}')
    return PurePosixPath(value)


def _positive_size(value: object, label: str) -> int:
    if type(value) is not int or value <= 0:
        raise ValueError(f'{label} must be a positive integer')
    return value


def _file_record(value: object, label: str) -> tuple[PurePosixPath, int]:
    record = _object(value, label)
    return (
        _relative_path(record.get('path'), f'{label}.path'),
        _positive_size(record.get('size'), f'{label}.size'),
    )


def _file_records(value: object, label: str) -> list[tuple[PurePosixPath, int]]:
    return [
        _file_record(record, f'{label}[{index}]')
        for index, record in enumerate(_array(value, label))
    ]


def _claim_destination(relative: PurePosixPath, destinations: set[str]) -> None:
    # The payload targets Windows: case aliases and file/directory conflicts
    # must fail even when the collector runs on a case-sensitive build host.
    key = relative.as_posix().casefold()
    if any(
        key == existing
        or key.startswith(existing + '/')
        or existing.startswith(key + '/')
        for existing in destinations
    ):
        raise ValueError(f'duplicate or conflicting destination: {relative}')
    destinations.add(key)


def _checked_regular_file(path: Path, expected_size: int | None = None) -> None:
    # Do not resolve first: that would hide symlink/reparse ancestors.
    for candidate in (*reversed(path.parents), path):
        info = candidate.lstat()
        if stat.S_ISLNK(info.st_mode) or (
            getattr(info, 'st_file_attributes', 0) & _REPARSE_POINT
        ):
            raise ValueError(f'symlink or reparse point in asset path: {candidate}')
        if candidate != path:
            if not stat.S_ISDIR(info.st_mode):
                raise ValueError(f'not a regular directory: {candidate}')
        else:
            if not stat.S_ISREG(info.st_mode):
                raise ValueError(f'not a regular file: {candidate}')
            if expected_size is not None and info.st_size != expected_size:
                raise ValueError(
                    f'asset size mismatch: {candidate}: '
                    f'expected {expected_size}, found {info.st_size}'
                )


def collect_local_llm_assets(
    project_root: str | Path,
    *,
    runtime_layout: str = 'bundled',
) -> list[tuple[str, str]]:
    '''Return individual data sources mapped below core/shared/local_llm.

    External layout requires notices but not runtime sources. Model declarations
    are validated without probing or packaging model files in either layout.
    '''
    if not isinstance(runtime_layout, str) or runtime_layout not in {
        'bundled', 'external'
    }:
        raise ValueError('Unknown local runtime packaging layout')

    source_root = (
        Path(os.path.abspath(project_root))
        / 'core' / 'yichen_llm_workbench' / 'local_deploy'
    )
    manifest_path = source_root / _MANIFEST_NAME
    _checked_regular_file(manifest_path)
    with manifest_path.open('r', encoding='utf-8') as handle:
        manifest = _object(
            json.load(handle, object_pairs_hook=_unique_object), 'manifest'
        )

    runtime = _object(manifest.get('runtime'), 'runtime')
    runtime_directory = _relative_path(runtime.get('directory'), 'runtime.directory')
    executable = _relative_path(runtime.get('executable'), 'runtime.executable')
    runtime_records = _file_records(runtime.get('files'), 'runtime.files')
    if executable not in {path for path, _ in runtime_records}:
        raise ValueError('runtime executable must be declared in runtime.files')
    runtime_files = [
        (runtime_directory / path, size) for path, size in runtime_records
    ]
    notices = _file_records(manifest.get('notices'), 'notices')
    notice_paths = {path for path, _ in notices}

    destinations: set[str] = set()
    _claim_destination(PurePosixPath(_MANIFEST_NAME), destinations)
    # Validate all runtime declarations even when external layout omits sources.
    for path, _ in [*notices, *runtime_files]:
        if path.suffix.casefold() == '.gguf':
            raise ValueError(f'GGUF weights cannot be sidecar data: {path}')
        _claim_destination(path, destinations)

    license_owners = [('runtime', runtime)]
    for index, value in enumerate(_array(manifest.get('models'), 'models')):
        label = f'models[{index}]'
        model = _object(value, label)
        directory = _relative_path(model.get('directory'), f'{label}.directory')
        model_file, _ = _file_record(model.get('file'), f'{label}.file')
        # Models never enter the data plan and need not exist. Refuse a model
        # source aliased by an otherwise packageable manifest declaration.
        _claim_destination(directory / model_file, destinations.copy())
        license_owners.append((label, model))

    for label, owner in license_owners:
        license_path = _relative_path(
            owner.get('license_path'), f'{label}.license_path'
        )
        if license_path not in notice_paths:
            raise ValueError(f'{label} license must be listed in notices: {license_path}')

    selected: list[tuple[PurePosixPath, int | None]] = [
        (PurePosixPath(_MANIFEST_NAME), None), *notices
    ]
    if runtime_layout == 'bundled':
        selected.extend(runtime_files)

    datas = []
    for relative, size in sorted(selected, key=lambda item: item[0].as_posix()):
        source = source_root.joinpath(*relative.parts)
        _checked_regular_file(source, size)
        datas.append((str(source), (_DESTINATION / relative.parent).as_posix()))
    return datas
