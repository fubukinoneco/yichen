"""Legacy v1 internal/update CPU stages; no automatic retry, installer recovery or update client."""
from __future__ import annotations

import argparse
from datetime import datetime, timezone
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import sys
import time

_spec = importlib.util.spec_from_file_location('_pipeline_source_policy', Path(__file__).with_name('release_source_inputs.py'))
source = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(source)
ROOT = source.ROOT
STAGES = ('preflight', 'candidate', 'inspection', 'package', 'fresh', 'upgrade', 'publish')
_packaging_spec = importlib.util.spec_from_file_location('_pipeline_packaging_policy', Path(__file__).with_name('release_provenance.py'))
_packaging_policy = importlib.util.module_from_spec(_packaging_spec)
_packaging_spec.loader.exec_module(_packaging_policy)
PACKAGING = frozenset(_packaging_policy.PACKAGING_PATHS)
SCRIPTS = {'candidate': 'tools/release/build-windows-test-candidate.ps1',
    'package': 'tools/release/build-windows-test-installer.ps1', 'fresh': 'tools/release/verify_internal_release_fresh.py',
    'upgrade': 'tools/release/verify-internal-release-update.mjs', 'publish': 'tools/release/publish_internal_release.py'}
HEX = re.compile(r'[0-9a-f]{64}\Z')
REQUIRED = {'version', 'candidate_root', 'installer', 'output', 'source_fresh_receipt', 'recovery_receipt',
    'powershell', 'node_home', 'compiler', 'playwright_package', 'sovits_runtime_source_root',
    'sovits_asset_source_root', 'model_asset_root', 'cold_data_root', 'cold_person_id', 'cold_source_evidence',
    'source_checks', 'impact_note'}
OPTIONAL = {'packaging_recipe', 'cpu_cache_root', 'cpu_companion_source_installer', 'allow_deferred_empty_memes_a07',
            'sovits_publisher_wheelhouse'}


def need(value, code):
    if not value:
        raise ValueError(code)


def canonical(value):
    return json.dumps(value, ensure_ascii=True, sort_keys=True, separators=(',', ':')).encode('utf-8')


def digest(value):
    return hashlib.sha256(canonical(value)).hexdigest()


def utc():
    return datetime.now(timezone.utc).isoformat()


def ordinary(path, *, directory=False):
    source.plain(path)
    info = path.stat()
    need(stat.S_ISDIR(info.st_mode) if directory else stat.S_ISREG(info.st_mode) and info.st_nlink == 1,
         'pipeline.ordinary_path_required')
    return info


def owned(value, root, areas, *, allow_data=False):
    need(isinstance(value, str) and not any(part == '..' for part in Path(value).parts), 'pipeline.path_invalid')
    path = Path(os.path.abspath(root / value))
    source.plain(path)
    need(any(path != root / area and path.is_relative_to(root / area) for area in areas), 'pipeline.path_outside_owned_area')
    need(not {'data', 'resource-data'} & {part.casefold() for part in path.relative_to(root).parts}
         or allow_data, 'pipeline.output_in_personal_data')
    return path


def machine_path(value, root, *, directory=False):
    need(isinstance(value, str), 'pipeline.tool_path_invalid')
    path = Path(os.path.abspath(root / value))
    need(not str(value).startswith(('\\\\', '//'))
         and (os.name != 'nt' or re.fullmatch(r'[A-Za-z]:', path.drive) and path.drive.casefold() in {root.drive.casefold(), 'c:'}),
         'pipeline.local_tool_required')
    ordinary(path, directory=directory)
    return path


def read(path, limit=16 * 1024 * 1024):
    path = Path(os.path.abspath(source.plain(path)))
    info = ordinary(path)
    need(info.st_size <= limit, 'pipeline.metadata_too_large')
    data = path.read_bytes()
    need(len(data) == info.st_size, 'pipeline.metadata_changed')
    after = path.stat()
    need((info.st_ino, info.st_size, info.st_mtime_ns) == (after.st_ino, after.st_size, after.st_mtime_ns),
         'pipeline.metadata_changed')
    return data, {'path': str(path), 'size_bytes': len(data), 'sha256': hashlib.sha256(data).hexdigest()}


def json_ref(path, limit=16 * 1024 * 1024):
    data, ref = read(path, limit)
    def unique(pairs):
        result = {}
        for key, value in pairs:
            need(key not in result, 'pipeline.duplicate_json_key')
            result[key] = value
        return result
    return json.loads(data.decode('utf-8-sig'), object_pairs_hook=unique), ref


def checked_ref(ref):
    need(isinstance(ref, dict) and set(ref) == {'path', 'size_bytes', 'sha256'}, 'pipeline.reference_invalid')
    path = owned(ref['path'], ROOT, ('build', '.validation', 'dist', '.tmp', 'var'))
    _, current = read(path, 128 * 1024 * 1024)
    need(current == ref, 'pipeline.referenced_metadata_changed')


def create_plan(config, output, *, root=ROOT):
    root = Path(root).absolute()
    need(isinstance(config, dict) and REQUIRED <= set(config) and set(config) <= REQUIRED | OPTIONAL,
         'pipeline.config_fields_invalid')
    need(isinstance(config['version'], str) and re.fullmatch(r'\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.-]+)?', config['version'])
         and isinstance(config['impact_note'], str) and 0 < len(config['impact_note']) <= 4000
         and HEX.fullmatch(str(config['cold_person_id'])), 'pipeline.config_values_invalid')
    config = dict(config)
    for name, areas in {'candidate_root': ('build',), 'installer': ('build',), 'output': ('dist',),
        'source_fresh_receipt': ('.validation',), 'recovery_receipt': ('.validation',),
        'cold_data_root': ('.validation',), 'cold_source_evidence': ('.validation',)}.items():
        config[name] = str(owned(config[name], root, areas, allow_data=name == 'cold_data_root'))
    need(Path(config['output']).parent == root / 'dist' and Path(config['output']).suffix.lower() == '.exe'
         and Path(config['installer']).suffix.lower() == '.exe'
         and not Path(config['installer']).is_relative_to(Path(config['candidate_root'])), 'pipeline.output_binding_invalid')
    for name in ('powershell', 'compiler'):
        config[name] = str(machine_path(config[name], root))
    owned(config['compiler'], root, ('.validation', 'var'))
    config['playwright_package'] = str(machine_path(config['playwright_package'], root, directory=True))
    for name in ('node_home', 'sovits_runtime_source_root', 'sovits_asset_source_root', 'model_asset_root'):
        path = owned(config[name], root, ('build', '.validation', 'var'))
        ordinary(path, directory=True)
        config[name] = str(path)
    if 'sovits_publisher_wheelhouse' in config:
        path = owned(config['sovits_publisher_wheelhouse'], root, ('build', '.validation', 'var'))
        ordinary(path, directory=True)
        config['sovits_publisher_wheelhouse'] = str(path)
    ordinary(Path(config['node_home']) / 'node.exe')
    prebuilt_ref = None
    if config.get('cpu_companion_source_installer'):
        need('cpu_cache_root' not in config, 'pipeline.prebuilt_and_cache_are_exclusive')
        old_installer = owned(config['cpu_companion_source_installer'], root, ('build',))
        ordinary(old_installer)
        need(old_installer.suffix.lower() == '.exe', 'pipeline.prebuilt_installer_invalid')
        config['cpu_companion_source_installer'] = str(old_installer)
        _, prebuilt_ref = json_ref(Path(str(old_installer) + '.json'), 1024 * 1024)
    else:
        config['cpu_cache_root'] = str(owned(config.get('cpu_cache_root', 'var/release-cache/cpu-data'), root, ('var/release-cache', '.tmp')))
    recipe_ref = None
    if config.get('packaging_recipe'):
        config['packaging_recipe'] = str(owned(config['packaging_recipe'], root, ('build', '.validation', '.tmp')))
        _, recipe_ref = json_ref(Path(config['packaging_recipe']))
    need(type(config.get('allow_deferred_empty_memes_a07', False)) is bool, 'pipeline.inspection_option_invalid')
    config.setdefault('allow_deferred_empty_memes_a07', False)
    baseline, baseline_ref = json_ref(Path(config['source_fresh_receipt']))
    need(baseline.get('status') == 'passed' and baseline.get('kind') == 'internal_release_fresh_acceptance'
         and HEX.fullmatch(str(baseline.get('build_id'))) and HEX.fullmatch(str(baseline.get('manifest_sha256'))),
         'pipeline.real_source_fresh_evidence_required')
    recovery, recovery_ref = json_ref(Path(config['recovery_receipt']))
    need(recovery.get('kind') == 'internal_maintenance_synthetic_gate' and recovery.get('status') == 'passed',
         'pipeline.known_passed_recovery_evidence_required')
    _, cold_ref = read(Path(config['cold_source_evidence']))
    need(isinstance(config['source_checks'], list) and 0 < len(config['source_checks']) <= 64, 'pipeline.source_checks_required')
    checks = [read(owned(value, root, ('.validation', '.tmp')))[1] for value in config['source_checks']]
    snapshot = source.snapshot(root)
    program = [row for row in snapshot['files'] if row['path'] not in PACKAGING]
    plan = {'schema_version': 1, 'kind': 'seven_stage_internal_update_cpu_plan', 'root': str(root),
        'stages': list(STAGES), 'config': config, 'source_inputs': snapshot,
        'program_inputs_sha256': digest(program), 'source_fresh': baseline_ref, 'recovery': recovery_ref,
        'prebuilt_companion_source': prebuilt_ref,
        'packaging_recipe_ref': recipe_ref,
        'cold_origin_evidence': cold_ref, 'operator_referenced_source_checks': checks,
        'operator_source_checks_are_not_automatically_interpreted': True,
        'source_build_id': baseline['build_id'], 'source_manifest_sha256': baseline['manifest_sha256'],
        'created_at_utc': utc(), 'producer_source_sha256': hashlib.sha256(Path(__file__).read_bytes()).hexdigest()}
    plan['plan_sha256'] = digest(plan)
    output = owned(str(output), root, ('.validation',))
    ordinary(output.parent, directory=True)
    output.mkdir()  # Existing plans/claims/evidence are never recycled.
    (output / 'stages').mkdir()
    (output / 'outputs').mkdir()
    source.write_new_json(output / 'plan.json', plan)
    return plan


def load_plan(path):
    plan, _ = json_ref(Path(path))
    need(plan.get('schema_version') == 1 and plan.get('kind') == 'seven_stage_internal_update_cpu_plan'
         and plan.get('stages') == list(STAGES) and plan.get('plan_sha256') == digest({k: v for k, v in plan.items() if k != 'plan_sha256'}),
         'pipeline.plan_binding_invalid')
    root = Path(plan['root'])
    need(root == ROOT, 'pipeline.plan_workspace_mismatch')
    owned(str(Path(path).absolute()), root, ('.validation',))
    need(source.snapshot(root)['files'] == plan['source_inputs']['files'], 'pipeline.selected_source_inputs_changed_new_plan_required')
    for ref in (plan['source_fresh'], plan['recovery'], plan['cold_origin_evidence'], *plan['operator_referenced_source_checks']):
        checked_ref(ref)
    if plan.get('prebuilt_companion_source'):
        checked_ref(plan['prebuilt_companion_source'])
    if plan.get('packaging_recipe_ref'):
        checked_ref(plan['packaging_recipe_ref'])
    return plan


def manifest(plan):
    value, ref = json_ref(Path(plan['config']['candidate_root']) / 'yichen-release-manifest.json', 128 * 1024 * 1024)
    need(value.get('package_profile') == value.get('release_channel') == 'internal' and value.get('release_role') == 'update'
         and value.get('version') == plan['config']['version'] and value.get('temporary_auth_bypass_capable') is False
         and HEX.fullmatch(str(value.get('build_id')))
         and isinstance(value.get('activation'), dict)
         and value['activation'].get('startup_protocol', 1) == 1
         and plan['source_build_id'] in value['activation'].get('validated_from_build_ids', []),
         'pipeline.target_manifest_mismatch')
    snapshot, snapshot_ref = json_ref(Path(plan['config']['candidate_root']) / 'release-source-inputs.json')
    need(any(row.get('path') == 'release-source-inputs.json' and row.get('sha256') == snapshot_ref['sha256']
         and row.get('size_bytes') == snapshot_ref['size_bytes'] for row in value.get('program_files', []))
         and digest([row for row in snapshot['files'] if row['path'] not in PACKAGING]) == plan['program_inputs_sha256'],
         'pipeline.candidate_program_projection_changed')
    return value, ref


def compiled(plan):
    value, ref = json_ref(Path(plan['config']['installer'] + '.json'))
    target, _ = manifest(plan)
    need(value.get('status') == 'compiled_not_runtime_accepted' and value.get('build_id') == target['build_id']
         and HEX.fullmatch(str(value.get('sha256'))) and value.get('cpu_data_companion') is not None
         and value.get('program_archive') is None,
         'pipeline.compiled_cpu_binding_required')
    return value, ref


def cold_snapshot(plan):
    config, result = plan['config'], {}
    root, person = Path(config['cold_data_root']), config['cold_person_id']
    relatives = {'identities/catalog.json': 1024 * 1024,
        f'sidecars/beichen/{person}/runtime_state/beichen_hub/xingshi_design_workspace.json': 32 * 1024 * 1024,
        f'sidecars/beichen/{person}/meme_library/catalog.sqlite3': 64 * 1024 * 1024}
    for name, limit in relatives.items():
        path = root / name
        data, ref = read(path, limit)
        info = path.stat()
        result[name] = {'sha256': ref['sha256'], 'size_bytes': len(data), 'inode': info.st_ino, 'mtime_ns': info.st_mtime_ns, 'links': info.st_nlink}
        if name.endswith('.sqlite3'):
            for suffix in ('-wal', '-shm', '-journal'):
                try:
                    path.with_name(path.name + suffix).lstat()
                except FileNotFoundError:
                    continue
                raise ValueError('pipeline.cold_fixture_has_sqlite_journal')
    return result


def stage_inputs(plan, stage, dependencies=None):
    c, values = plan['config'], {'stage': stage, 'protocol_version': 1}
    if stage == 'preflight':
        values.update(source_inputs_sha256=plan['source_inputs']['inputs_sha256'], config=c,
                      source_checks=plan['operator_referenced_source_checks'])
    elif stage == 'candidate':
        values.update(program_inputs_sha256=plan['program_inputs_sha256'],
            build={key: c[key] for key in ('version', 'candidate_root', 'node_home', 'sovits_runtime_source_root', 'sovits_asset_source_root', 'model_asset_root')},
            source_build_id=plan['source_build_id'])
        if 'sovits_publisher_wheelhouse' in c:
            values['build']['sovits_publisher_wheelhouse'] = c['sovits_publisher_wheelhouse']
    else:
        _, values['candidate_manifest'] = manifest(plan)
        if stage in ('inspection', 'package'):
            values.update(cold_origin=plan['cold_origin_evidence'], cold_snapshot=cold_snapshot(plan))
        if stage == 'package':
            values.update(packaging_sources=[row for row in plan['source_inputs']['files'] if row['path'] in PACKAGING],
                installer=c['installer'], compiler=c['compiler'], recipe=plan.get('packaging_recipe_ref'),
                prebuilt_companion_source=plan.get('prebuilt_companion_source'))
        if stage in ('fresh', 'upgrade', 'publish'):
            _, values['compiled_receipt'] = compiled(plan)
        if stage == 'upgrade':
            values.update(source_fresh=plan['source_fresh'], owner_hook=read(Path(plan['root']) / 'tools/verify/internal-release-owner-readback.mjs')[1], cpu_speech=True)
        if stage == 'publish':
            values.update(source_fresh=plan['source_fresh'], recovery=plan['recovery'], output=c['output'],
                          acceptance_receipts=dependencies)
    return values


def paths(plan_file, stage):
    root = Path(os.path.abspath(plan_file)).parent
    index = STAGES.index(stage) + 1
    return root / 'stages' / f'{index:02d}-{stage}', root / 'outputs' / f'{index:02d}-{stage}'


def child(command, cwd, environment, evidence, name):
    started = time.perf_counter()
    with (evidence / (name + '.stdout.log')).open('xb') as out, (evidence / (name + '.stderr.log')).open('xb') as err:
        process = subprocess.Popen(command, cwd=cwd, env=environment, stdin=subprocess.DEVNULL, stdout=out, stderr=err,
            creationflags=getattr(subprocess, 'CREATE_NO_WINDOW', 0))
        source.write_new_json(evidence / (name + '.started.json'), {'pid': process.pid, 'executable': command[0], 'started_at_utc': utc()})
        code = process.wait()  # Domain observers own budgets. This wrapper never kills/retries an unknown child.
    fact = {'pid': process.pid, 'natural_exit_code': code, 'duration_ms': round((time.perf_counter() - started) * 1000, 3),
        'stdout': str(evidence / (name + '.stdout.log')), 'stderr': str(evidence / (name + '.stderr.log'))}
    source.write_new_json(evidence / (name + '.exit.json'), fact)
    return fact


def environment(plan):
    env = dict(os.environ)
    for name in list(env):
        if name.upper() in {'PYTHONPATH', 'PYTHONHOME', 'YICHEN_DATA_ROOT'} or name.upper().startswith(('YICHEN_DEV_', 'YICHEN_TEMPORARY_AUTH')):
            env.pop(name)
    c = plan['config']
    env['PATH'] = str(Path(sys.executable).parent) + os.pathsep + c['node_home'] + os.pathsep + env.get('PATH', '')
    env['YICHEN_PLAYWRIGHT_PACKAGE'] = c['playwright_package']
    env['YICHEN_VERIFY_PYTHON'] = sys.executable
    env['YICHEN_VERIFY_INSTALLED_CPU_SPEECH'] = '1'
    return env


def command(plan, stage, output, dependencies=None):
    c, root = plan['config'], Path(plan['root'])
    python, node, ps = sys.executable, str(Path(c['node_home']) / 'node.exe'), c['powershell']
    script = str(root / SCRIPTS[stage]) if stage in SCRIPTS else None
    if stage == 'candidate':
        return [ps, '-NoProfile', '-File', script, '-OutputRoot', c['candidate_root'], '-NodeHome', c['node_home'],
            '-PackageProfile', 'internal', '-ReleaseVersion', c['version'], '-InternalReleaseRole', 'update',
            '-DependencyCatalogSchemaVersion', '1',
            '-ValidatedFromBuildIds', plan['source_build_id'], '-IncludeModelAssets', '-ModelAssetRoot', c['model_asset_root'],
            '-SoVitsNativeRuntimeSourceRoot', c['sovits_runtime_source_root'], '-SoVitsNativeAssetSourceRoot', c['sovits_asset_source_root'], '-SoVitsNativeAssetsLocalOnly'] + (
                ['-SoVitsPublisherWheelhouse', c['sovits_publisher_wheelhouse']] if 'sovits_publisher_wheelhouse' in c else [])
    if stage == 'inspection':
        return [str(Path(c['candidate_root']) / 'runtime/beichen-sidecar/beichen-sidecar.exe'), '--maintenance-inspect',
            '\\\\?\\' + c['cold_data_root']] + (['--deferred-empty-memes-a07'] if c['allow_deferred_empty_memes_a07'] else [])
    if stage == 'package':
        return [ps, '-NoProfile', '-File', script, '-CandidateRoot', c['candidate_root'], '-CompilerPath', c['compiler'],
            '-OutputExe', c['installer'], '-PythonPath', python, '-PackageProfile', 'internal',
            '-DependencyCatalogSchemaVersion', '1', '-CpuDataCompanion', '-SoVitsNativeAssetsLocalOnly',
            '-PackagingEvidenceRoot', str(output)] + (
                ['-CpuCompanionSourceInstaller', c['cpu_companion_source_installer']] if c.get('cpu_companion_source_installer')
                else ['-CpuCompanionCacheRoot', c['cpu_cache_root']]) + (
                ['-PackagingRecipe', c['packaging_recipe']] if c.get('packaging_recipe') else [])
    if stage == 'fresh':
        return [python, '-B', script, '--candidate-root', c['candidate_root'], '--installer', c['installer'],
                '--evidence-root', str(output), '--installer-diagnostics', '--execute']
    if stage == 'upgrade':
        target, target_ref = manifest(plan)
        executable, _ = compiled(plan)
        return [node, script, '--fresh-receipt', c['source_fresh_receipt'], '--baseline-build-id', plan['source_build_id'],
            '--baseline-manifest-sha256', plan['source_manifest_sha256'], '--candidate-root', c['candidate_root'],
            '--installer', c['installer'], '--expected-build-id', target['build_id'], '--expected-manifest-sha256', target_ref['sha256'],
            '--expected-installer-sha256', executable['sha256'], '--evidence-root', str(output),
            '--owner-hooks', str(root / 'tools/verify/internal-release-owner-readback.mjs'), '--execute-reviewed-update']
    if stage == 'publish':
        need(dependencies is not None and all(name in dependencies for name in ('fresh', 'upgrade')), 'pipeline.publication_dependencies_missing')
        return [python, '-B', script, '--candidate-root', c['candidate_root'], '--installer', c['installer'],
            '--fresh-receipt', dependencies['fresh'][0]['path'], '--update-receipt', dependencies['upgrade'][0]['path'],
            '--recovery-receipt', c['recovery_receipt'], '--source-fresh-receipt', c['source_fresh_receipt'], '--output', c['output'], '--execute']
    raise ValueError('pipeline.unknown_stage')


def outputs(plan, stage, domain, evidence, *, primary=None):
    c = plan['config']
    if stage == 'candidate':
        _, ref = manifest(plan)
        return [ref]
    if stage == 'package':
        _, ref = compiled(plan)
        return [ref]
    if stage in ('fresh', 'upgrade'):
        value, ref = json_ref(primary or domain / 'receipt.json')
        target, target_ref = manifest(plan)
        installer, _ = compiled(plan)
        need(value.get('status') == 'passed', 'pipeline.domain_acceptance_not_passed')
        if stage == 'fresh':
            need(value.get('kind') == 'internal_release_fresh_acceptance' and value.get('build_id') == target['build_id']
                 and value.get('manifest_sha256') == target_ref['sha256'] and value.get('installer_sha256') == installer['sha256'],
                 'pipeline.fresh_identity_mismatch')
            return [ref]
        cpu = value.get('installed_cpu_speech', {})
        seals = value.get('seals', {})
        need(value.get('kind') == 'internal_release_same_schema_update'
             and seals.get('baseline_build') == plan['source_build_id']
             and seals.get('baseline_manifest_sha256') == plan['source_manifest_sha256']
             and seals.get('candidate_build') == target['build_id'] and seals.get('candidate_manifest_sha256') == target_ref['sha256']
             and seals.get('installer_sha256') == installer['sha256'] and cpu.get('status') == 'passed'
             and cpu.get('kind') == 'installed_owner_cpu_speech_acceptance' and cpu.get('enabled') is True,
             'pipeline.installed_cpu_acceptance_missing')
        _, cpu_ref = json_ref(owned(cpu.get('receipt_artifact'), Path(plan['root']), ('.validation',)))
        return [ref, cpu_ref]
    if stage == 'publish':
        value, ref = json_ref(Path(c['output'] + '.json'))
        need(value.get('kind') == 'accepted_internal_exact_source_release', 'pipeline.publisher_acceptance_missing')
        return [ref]
    value, ref = json_ref(primary or evidence / (stage + '.json'))
    if stage == 'inspection':
        need(value.get('bytes_and_metadata_equal') is True and value.get('before') == value.get('after') == cold_snapshot(plan)
             and value.get('supported_read_only') is True and value.get('natural_exit_code') == 0,
             'pipeline.inspection_evidence_not_passed')
    else:
        need(value.get('model_or_app_started') is False and len(value.get('tool_processes', [])) == 3
             and all(row.get('natural_exit_code') == 0 for row in value['tool_processes']), 'pipeline.preflight_evidence_not_passed')
    return [ref]


def prerequisites(plan_file, stage):
    index = STAGES.index(stage)
    names = ('fresh', 'upgrade') if stage == 'publish' else (STAGES[index - 1],) if index else ()
    result = {}
    for name in names:
        previous, _ = paths(plan_file, name)
        value, _ = json_ref(previous / 'result.json')
        need(value.get('status') in ('passed', 'reused_passed') and value.get('stage') == name,
             'pipeline.previous_stage_not_passed')
        for ref in value['artifacts']:
            checked_ref(ref)
        result[name] = value['artifacts']
    return result


def run_stage(plan_file, stage, *, reuse=None, invoke=child):
    plan = load_plan(plan_file)
    dependencies = prerequisites(plan_file, stage)
    evidence, domain = paths(plan_file, stage)
    inputs = stage_inputs(plan, stage, dependencies)
    key = digest(inputs)
    evidence.mkdir()  # This is the durable one-attempt claim; even a crash before result blocks replay.
    source.write_new_json(evidence / 'claim.json', {'schema_version': 1, 'stage': stage, 'input_key': key, 'started_at_utc': utc(), 'process_id': os.getpid()})
    result = {'schema_version': 1, 'kind': 'fixed_internal_release_stage', 'stage': stage, 'status': 'HOLD_failed_or_unknown_no_replay',
        'input_key': key, 'inputs': inputs, 'started_at_utc': utc(), 'automatic_retries': 0, 'artifacts': []}
    result['checker_source_sha256'] = hashlib.sha256(Path(__file__).read_bytes()).hexdigest()
    started = time.perf_counter()
    try:
        if reuse is not None:
            old, old_ref = json_ref(Path(reuse))
            need(old.get('kind') == result['kind'] and old.get('schema_version') == 1 and old.get('stage') == stage
                 and old.get('status') in ('passed', 'reused_passed') and old.get('input_key') == key,
                 'pipeline.reuse_inputs_or_result_mismatch')
            need(isinstance(old.get('artifacts'), list) and 0 < len(old['artifacts']) <= 8, 'pipeline.reuse_artifacts_invalid')
            for ref in old['artifacts']:
                checked_ref(ref)
            if stage == 'package':
                _packaging_policy.validate_compiled_packaging(Path(plan['config']['candidate_root']),
                    Path(plan['config']['installer']), compiled(plan)[0], root=Path(plan['root']))
            current_artifacts = outputs(plan, stage, domain, evidence, primary=Path(old['artifacts'][0]['path']))
            need(current_artifacts == old['artifacts'], 'pipeline.reused_domain_evidence_mismatch')
            result.update(status='reused_passed', artifacts=old['artifacts'], origin=old_ref,
                reuse_scope='same_typed_dependencies_not_a_new_execution', execution_entry_source=old.get('execution_entry_source'))
        else:
            if stage == 'preflight':
                facts = []
                probes = [[plan['config']['compiler'], '/VERSION'], [str(Path(plan['config']['node_home']) / 'node.exe'), '--version'],
                    [str(Path(plan['config']['node_home']) / 'node.exe'), '-e',
                     "const r=require(process.env.YICHEN_PLAYWRIGHT_PACKAGE);if(typeof r.chromium?.connectOverCDP!=='function')process.exit(2)"]]
                for index, args in enumerate(probes):
                    fact = invoke(args, plan['root'], environment(plan), evidence, f'probe-{index}')
                    facts.append(fact)
                    need(fact['natural_exit_code'] == 0, 'pipeline.tool_start_probe_failed')
                need(Path(facts[0]['stdout']).read_text(encoding='utf-8-sig').strip() == 'v3.13', 'pipeline.nsis_version_unsupported')
                source.write_new_json(evidence / 'preflight.json', {'tool_processes': facts, 'operator_source_checks': plan['operator_referenced_source_checks'],
                    'automatic_source_gate_selection_implemented': False, 'model_or_app_started': False})
            elif stage == 'inspection':
                before = cold_snapshot(plan)
                fact, report = None, None
                env = environment(plan)
                for name in list(env):
                    if name.upper() in {'PYTHONPATH', 'PYTHONHOME', 'YICHEN_DATA_ROOT', 'YICHEN_BEICHEN_RUNTIME_ROOT'} or name.upper().startswith(('YICHEN_DEV_', 'YICHEN_TEMPORARY_AUTH')):
                        env.pop(name)
                try:
                    fact = invoke(command(plan, stage, domain), plan['config']['candidate_root'], env, evidence, stage)
                    report, _ = json_ref(Path(fact['stdout']), 4 * 1024 * 1024)
                    need(fact['natural_exit_code'] == 0 and report.get('read_only') is True and report.get('supported') is True
                         and report.get('block_reasons') == [], 'pipeline.candidate_cold_inspection_not_supported')
                finally:
                    after = cold_snapshot(plan)
                    source.write_new_json(evidence / 'inspection.json', {'before': before, 'after': after, 'bytes_and_metadata_equal': before == after,
                        'data_origin': plan['cold_origin_evidence'], 'scope': 'three_named_files_and_journal_absence_only', 'original_transaction_replayed': False,
                        'natural_exit_code': fact.get('natural_exit_code') if fact else None,
                        'supported_read_only': bool(report and report.get('read_only') is True and report.get('supported') is True and report.get('block_reasons') == [])})
                    need(before == after, 'pipeline.cold_inspection_changed_data')
            else:
                result['execution_entry_source'] = read(Path(plan['root']) / SCRIPTS[stage])[1]
                if stage == 'candidate':
                    need(not Path(plan['config']['candidate_root']).exists(), 'pipeline.new_candidate_root_required')
                fact = invoke(command(plan, stage, domain, dependencies), plan['root'], environment(plan), evidence, stage)
                result['process'] = fact
                need(fact['natural_exit_code'] == 0, 'pipeline.child_failed_or_unknown')
            result.update(status='passed', artifacts=outputs(plan, stage, domain, evidence))
    except Exception as error:
        result['failure'] = {'code': str(error) if isinstance(error, ValueError) and str(error).startswith('pipeline.') else 'pipeline.unclassified_failure',
                             'type': type(error).__name__}
        raise
    finally:
        result.update(completed_at_utc=utc(), duration_ms=round((time.perf_counter() - started) * 1000, 3))
        source.write_new_json(evidence / 'result.json', result)
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('action', choices=('plan', 'run', 'reuse'))
    parser.add_argument('--config', type=Path)
    parser.add_argument('--evidence-root', type=Path)
    parser.add_argument('--plan', type=Path)
    parser.add_argument('--stage', choices=STAGES)
    parser.add_argument('--origin-result', type=Path)
    parser.add_argument('--execute-reviewed-stage', action='store_true')
    args = parser.parse_args()
    try:
        if args.action == 'plan':
            need(args.config is not None and args.evidence_root is not None and args.plan is None
                 and args.stage is None and args.origin_result is None and not args.execute_reviewed_stage, 'pipeline.plan_arguments_invalid')
            config, _ = json_ref(args.config)
            result = create_plan(config, args.evidence_root)
            print(json.dumps({'plan': str(args.evidence_root / 'plan.json'), 'plan_sha256': result['plan_sha256'], 'execution_performed': False}))
        else:
            need(args.plan is not None and args.stage is not None and args.execute_reviewed_stage
                 and args.config is None and args.evidence_root is None
                 and (args.action == 'reuse') == (args.origin_result is not None), 'pipeline.stage_explicit_review_required')
            result = run_stage(args.plan, args.stage, reuse=args.origin_result)
            print(json.dumps({key: result[key] for key in ('stage', 'status', 'input_key')}))
    except (ValueError, OSError, KeyError, TypeError) as error:
        parser.exit(2, (str(error) if isinstance(error, ValueError) and str(error).startswith('pipeline.') else 'pipeline.failed_or_unknown_no_replay') + '\n')


if __name__ == '__main__':
    main()
