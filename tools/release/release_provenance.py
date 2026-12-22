"""Exact, supplemental packaging provenance; never reseal a candidate."""
from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
from pathlib import Path, PurePosixPath
import re
import stat

# Load the sibling policy, not an identically named module from a development venv.
_spec = importlib.util.spec_from_file_location('_release_source_policy', Path(__file__).with_name('release_source_inputs.py'))
_source = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(_source)
ROOT = _source.ROOT
PACKAGING_PATHS = (
    'tools/release/build-windows-test-installer.ps1',
    'tools/release/windows-test-installer.nsi',
    'tools/release/windows-test-installer-contract.nsh',
    'tools/release/installer_cpu_companion.py',
)
CLASSIFICATION = 'program_projection_exact_four_packaging_sources_v1'
HEX = re.compile('[0-9a-f]{64}')
DESCRIPTOR_KEYS = {'schema_version', 'kind', 'mode', 'candidate_build_id', 'candidate_manifest_sha256',
                   'program_inputs_sha256', 'recipe_sha256', 'record_path', 'record_sha256'}


def need(value, code):
    if not value:
        raise ValueError(code)


def canonical(value):
    return json.dumps(value, ensure_ascii=True, sort_keys=True, separators=(',', ':')).encode('utf-8')


def digest(value):
    return hashlib.sha256(canonical(value)).hexdigest()


def scoped(path, root, areas=None):
    path = Path(path)
    need(path.is_absolute() and not any(part in {'.', '..'} for part in path.parts), 'release.provenance_absolute_path_required')
    _source.plain(path)
    need(path != root and path.is_relative_to(root), 'release.provenance_outside_workspace')
    if areas:
        need(any(path != root / area and path.is_relative_to(root / area) for area in areas),
             'release.provenance_outside_owned_area')
    return path.resolve()


def ordinary_json(path, limit=16 * 1024 * 1024):
    _source.plain(path)
    info = path.stat()
    need(stat.S_ISREG(info.st_mode) and info.st_nlink == 1 and info.st_size <= limit,
         'release.provenance_ordinary_bounded_json_required')
    return _source.read_json(path)


def rows(snapshot):
    need(isinstance(snapshot, dict) and set(snapshot) == {'schema_version', 'scope', 'source_revision', 'files', 'inputs_sha256'}
         and type(snapshot['schema_version']) is int and snapshot['schema_version'] == 1
         and snapshot['scope'] == 'first_party_build_sources_and_locks'
         and isinstance(snapshot['source_revision'], str) and isinstance(snapshot['files'], list)
         and HEX.fullmatch(str(snapshot['inputs_sha256'])), 'release.provenance_source_snapshot_invalid')
    need(digest({k: v for k, v in snapshot.items() if k != 'inputs_sha256'}) == snapshot['inputs_sha256'],
         'release.provenance_source_snapshot_digest_invalid')
    result, names = {}, set()
    for row in snapshot['files']:
        need(isinstance(row, dict) and isinstance(row.get('path'), str), 'release.provenance_source_row_invalid')
        name = row['path']
        parts = PurePosixPath(name).parts
        need(name == '/'.join(parts) and not name.startswith('/') and '\\' not in name and ':' not in name
             and all(part not in {'', '.', '..'} and not part.endswith((' ', '.')) for part in parts)
             and name.casefold() not in names, 'release.provenance_source_path_invalid')
        need((set(row) == {'path', 'deleted'} and row['deleted'] is True)
             or (set(row) == {'path', 'size_bytes', 'sha256'} and type(row['size_bytes']) is int
                 and row['size_bytes'] >= 0 and HEX.fullmatch(str(row['sha256']))),
             'release.provenance_source_row_invalid')
        names.add(name.casefold())
        result[name] = row
    need(result and list(result) == sorted(result), 'release.provenance_source_order_invalid')
    return result


def compiler_inventory(path, root):
    path = scoped(path, root)
    need(path.name.casefold() == 'makensis.exe' and path.is_file() and path.parent != root,
         'release.provenance_nsis_compiler_required')
    tool_root = path.parent.parent if path.parent.name.casefold() == 'bin' else path.parent
    need(tool_root != root and tool_root.is_relative_to(root)
         and all(_source.plain(tool_root / name).is_dir() for name in ('Bin', 'Include', 'Plugins', 'Stubs')),
         'release.provenance_nsis_layout_unsupported')
    records, total, pending, entries = [], 0, [tool_root], 0
    # Bin/makensis.exe loads Include/Plugins/Stubs from its parent, not merely its Bin siblings.
    while pending:
        directory = pending.pop()
        for item in directory.iterdir():
            entries += 1
            need(entries <= 16384, 'release.provenance_compiler_tree_unbounded')
            _source.plain(item)  # Reject redirectors before descending, never after an unbounded rglob.
            info = item.lstat()
            if stat.S_ISDIR(info.st_mode):
                pending.append(item)
                continue
            need(stat.S_ISREG(info.st_mode) and info.st_nlink == 1, 'release.provenance_compiler_file_invalid')
            total += info.st_size
            need(len(records) < 8192 and total <= 512 * 1024 * 1024, 'release.provenance_compiler_tree_unbounded')
            records.append({'path': item.relative_to(tool_root).as_posix(), 'size_bytes': info.st_size,
                            'sha256': _source.digest_file(item)})
    records.sort(key=lambda row: row['path'])
    need(records, 'release.provenance_compiler_tree_empty')
    return {'path': str(path), 'root': str(tool_root), 'files': records, 'files_sha256': digest(records)}


def assess(candidate_root, compiler_path, output_exe, package_profile, cpu_data_companion=False,
           assets_local_only=False, *, root=None, source_export=None):
    root = _source.plain(Path(root or ROOT).absolute())
    candidate_root = scoped(candidate_root, root, ('build',))
    output_exe = scoped(output_exe, root, ('build',))
    need(output_exe.suffix.casefold() == '.exe' and not output_exe.is_relative_to(candidate_root),
         'release.provenance_output_invalid')
    need(package_profile in {'test', 'internal'} and type(cpu_data_companion) is bool and type(assets_local_only) is bool
         and (not cpu_data_companion or package_profile == 'internal' and assets_local_only),
         'release.provenance_parameters_invalid')
    manifest_path = candidate_root / 'yichen-release-manifest.json'
    manifest = ordinary_json(manifest_path, 128 * 1024 * 1024)
    need(type(manifest.get('schema_version')) is int and manifest['schema_version'] == 2
         and manifest.get('package_profile') == package_profile
         and manifest.get('temporary_auth_bypass_capable') is False
         and HEX.fullmatch(str(manifest.get('build_id'))), 'release.provenance_candidate_invalid')
    current = _source.snapshot(root, source_export=source_export) if source_export else _source.snapshot(root)
    current_rows = rows(current)
    need(all(name in current_rows and 'deleted' not in current_rows[name] for name in PACKAGING_PATHS),
         'release.provenance_packaging_source_missing')
    original, original_rows, snapshot_sha = None, {}, None
    if package_profile == 'internal':
        snapshot_path = candidate_root / 'release-source-inputs.json'
        original = ordinary_json(snapshot_path)
        original_rows = rows(original)
        snapshot_sha = _source.digest_file(snapshot_path)
        bound = [row for row in manifest.get('program_files', []) if row.get('path') == 'release-source-inputs.json']
        need(len(bound) == 1 and bound[0].get('sha256') == snapshot_sha
             and bound[0].get('size_bytes') == snapshot_path.stat().st_size,
             'release.provenance_snapshot_not_sealed')
        program = {k: v for k, v in original_rows.items() if k not in PACKAGING_PATHS}
        now_program = {k: v for k, v in current_rows.items() if k not in PACKAGING_PATHS}
        need(program == now_program, 'release.provenance_program_changed_new_candidate_required')
    else:
        program = {k: v for k, v in current_rows.items() if k not in PACKAGING_PATHS}
    changes = sorted(name for name in original_rows.keys() | current_rows.keys()
                     if original_rows.get(name) != current_rows.get(name)) if original is not None else []
    parameters = {'candidate_root': str(candidate_root), 'compiler_path': str(Path(compiler_path)),
                  'output_exe': str(output_exe), 'package_profile': package_profile,
                  'cpu_data_companion': cpu_data_companion, 'assets_local_only': assets_local_only}
    recipe = {'parameters': parameters,
              'source_files': [current_rows[name] for name in PACKAGING_PATHS],
              'compiler': compiler_inventory(compiler_path, root)}
    return {'schema_version': 1, 'kind': 'supplemental_candidate_packaging_provenance',
            'classification': CLASSIFICATION,
            'mode': ('test_unsealed_source_scope' if original is None else
                     'packaging_only' if changes else 'sealed_source_match'),
            'candidate': {'root': str(candidate_root), 'build_id': manifest['build_id'],
                          'manifest_sha256': _source.digest_file(manifest_path),
                          'source_snapshot_sha256': snapshot_sha},
            'original_source_inputs': original, 'current_source_inputs': current,
            'program_inputs_sha256': digest(program), 'changed_source_paths': changes,
            'recipe': recipe, 'recipe_sha256': digest(recipe),
            'producer_validator_sha256': _source.digest_file(Path(__file__)),
            'reviewed_recipe_sha256': None, 'reviewed_recipe': None}


def review(record):
    need(record['mode'] == 'packaging_only', 'release.provenance_recipe_requires_packaging_only_change')
    return {'schema_version': 1, 'kind': 'exact_packaging_only_recipe_review', 'classification': CLASSIFICATION,
            'candidate': record['candidate'], 'program_inputs_sha256': record['program_inputs_sha256'],
            'current_source_files_sha256': digest(record['current_source_inputs']['files']),
            'changed_source_paths': record['changed_source_paths'], 'recipe_sha256': record['recipe_sha256']}


def descriptor(record, path):
    return {'schema_version': 1, 'kind': 'candidate_packaging_recipe', 'mode': record['mode'],
            'candidate_build_id': record['candidate']['build_id'],
            'candidate_manifest_sha256': record['candidate']['manifest_sha256'],
            'program_inputs_sha256': record['program_inputs_sha256'], 'recipe_sha256': record['recipe_sha256'],
            'record_path': str(path), 'record_sha256': _source.digest_file(path)}


def validate_packaging(candidate_root, compiler_path, output_exe, package_profile='internal',
                       cpu_data_companion=False, assets_local_only=False, *, evidence_root=None,
                       recipe=None, expected_provenance=None, root=None, source_export=None):
    root = Path(root or ROOT).absolute()
    current = assess(candidate_root, compiler_path, output_exe, package_profile, cpu_data_companion,
                     assets_local_only, root=root, source_export=source_export)
    if recipe is not None:
        recipe = scoped(recipe, root, ('build', '.validation', '.tmp'))
        need(ordinary_json(recipe) == review(current), 'release.provenance_reviewed_recipe_mismatch')
        current['reviewed_recipe_sha256'] = _source.digest_file(recipe)
        current['reviewed_recipe'] = review(current)
    else:
        need(current['mode'] != 'packaging_only', 'release.provenance_explicit_packaging_recipe_required')
    evidence_root = scoped(evidence_root, root, ('build', '.validation', '.tmp'))
    need(evidence_root.is_dir() and not evidence_root.is_relative_to(candidate_root),
         'release.provenance_evidence_directory_invalid')
    path = evidence_root / 'packaging-provenance.json'
    if expected_provenance is not None:
        expected = ordinary_json(scoped(expected_provenance, root, ('build', '.validation', '.tmp')))
        need(isinstance(expected, dict) and set(expected) == DESCRIPTOR_KEYS
             and expected == descriptor(ordinary_json(path), path)
             and ordinary_json(path) == current, 'release.provenance_inputs_changed_during_packaging')
        return expected
    _source.write_new_json(path, current)
    return descriptor(current, path)


def compiled_record(candidate_root, installer, compiled, *, root):
    """Read the pinned producer record without substituting the caller's working tree."""
    value = compiled.get('packaging_recipe')
    need(isinstance(value, dict) and set(value) == DESCRIPTOR_KEYS and type(value.get('schema_version')) is int
         and value['schema_version'] == 1 and value['kind'] == 'candidate_packaging_recipe',
         'release.provenance_descriptor_invalid')
    path = scoped(Path(value['record_path']), root, ('build', '.validation', '.tmp'))
    record = ordinary_json(path)
    need(value == descriptor(record, path), 'release.provenance_record_binding_changed')
    parameters = record.get('recipe', {}).get('parameters', {})
    need(set(parameters) == {'candidate_root', 'compiler_path', 'output_exe', 'package_profile', 'cpu_data_companion', 'assets_local_only'}
         and parameters['candidate_root'] == str(candidate_root) and parameters['output_exe'] == str(installer)
         and parameters['package_profile'] == 'internal'
         and parameters['cpu_data_companion'] is (compiled.get('cpu_data_companion') is not None),
         'release.provenance_compiled_parameters_mismatch')
    return record


def validate_compiled_packaging(candidate_root, installer, compiled, *, root=None):
    """Publisher enforcement; old receipts only qualify with a full current source-file match."""
    root = Path(root or ROOT).absolute()
    candidate_root, installer = Path(candidate_root), Path(installer)
    value = compiled.get('packaging_recipe')
    if value is None:
        manifest = ordinary_json(candidate_root / 'yichen-release-manifest.json', 128 * 1024 * 1024)
        original_path = candidate_root / 'release-source-inputs.json'
        original, current = ordinary_json(original_path), _source.snapshot(root)
        need(rows(original) == rows(current), 'release.provenance_legacy_full_source_match_required')
        snapshot_sha = _source.digest_file(original_path)
        need(any(row.get('path') == 'release-source-inputs.json' and row.get('sha256') == snapshot_sha
                 and row.get('size_bytes') == original_path.stat().st_size for row in manifest.get('program_files', [])),
             'release.provenance_snapshot_not_sealed')
        binding = {'schema_version': 1, 'kind': 'legacy_full_source_match',
                'candidate_manifest_sha256': _source.digest_file(candidate_root / 'yichen-release-manifest.json'),
                'candidate_source_snapshot_sha256': snapshot_sha, 'current_source_files_sha256': digest(current['files']),
                'compiler_provenance_claimed': False}
        return {'binding': binding, 'record': None}
    record = compiled_record(candidate_root, installer, compiled, root=root)
    parameters = record['recipe']['parameters']
    current = assess(candidate_root, Path(parameters['compiler_path']), installer, 'internal',
                     parameters['cpu_data_companion'], parameters['assets_local_only'], root=root)
    observed_rows = rows(current['current_source_inputs'])
    # A changed checker may revalidate typed evidence. It does not relabel an old producer or EXE.
    current['producer_validator_sha256'] = record.get('producer_validator_sha256')
    current['reviewed_recipe_sha256'] = record.get('reviewed_recipe_sha256')
    current['reviewed_recipe'] = record.get('reviewed_recipe')
    current['current_source_inputs'] = record.get('current_source_inputs')
    need(rows(current['current_source_inputs']) == observed_rows
         and record == current and record['mode'] in {'sealed_source_match', 'packaging_only'}
         and (record['mode'] != 'packaging_only' or HEX.fullmatch(str(record['reviewed_recipe_sha256']))
              and record['reviewed_recipe'] == review(record))
         and HEX.fullmatch(str(record['producer_validator_sha256'])), 'release.provenance_publication_mismatch')
    return {'binding': value, 'record': record}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('action', choices=('validate-packaging', 'prepare-recipe'))
    for name in ('candidate-root', 'compiler-path', 'output-exe'):
        parser.add_argument('--' + name, type=Path, required=True)
    parser.add_argument('--package-profile', choices=('test', 'internal'), default='internal')
    parser.add_argument('--cpu-data-companion', action='store_true')
    parser.add_argument('--assets-local-only', action='store_true')
    parser.add_argument('--evidence-root', type=Path)
    parser.add_argument('--recipe', type=Path)
    parser.add_argument('--expected-provenance', type=Path)
    parser.add_argument('--source-export-receipt', type=Path)
    parser.add_argument('--source-export-sha256')
    args = parser.parse_args()
    try:
        need(bool(args.source_export_receipt) == bool(args.source_export_sha256), 'release.provenance_source_export_binding_required')
        source_export = (args.source_export_receipt, args.source_export_sha256) if args.source_export_receipt else None
        positional = (args.candidate_root, args.compiler_path, args.output_exe, args.package_profile,
                      args.cpu_data_companion, args.assets_local_only)
        if args.action == 'prepare-recipe':
            need(args.recipe is not None and args.evidence_root is None and args.expected_provenance is None,
                 'release.provenance_prepare_arguments_invalid')
            path = scoped(args.recipe, ROOT, ('build', '.validation', '.tmp'))
            _source.write_new_json(path, review(assess(*positional, source_export=source_export)))
            print(json.dumps({'recipe_path': str(path), 'recipe_sha256': _source.digest_file(path)}))
        else:
            need(args.evidence_root is not None, 'release.provenance_evidence_root_required')
            print(json.dumps(validate_packaging(*positional, evidence_root=args.evidence_root,
                recipe=args.recipe, expected_provenance=args.expected_provenance, source_export=source_export), sort_keys=True))
    except (ValueError, OSError, KeyError, TypeError) as error:
        parser.exit(2, str(error) + '\n')


if __name__ == '__main__':
    main()
