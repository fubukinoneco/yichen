"""Small real Git/metadata fixtures and explicitly simulated process outcomes, never release execution."""
import copy
import hashlib
import importlib.util
import json
from pathlib import Path
import subprocess

import pytest

REPO = Path(__file__).resolve().parents[2]


def load(name):
    spec = importlib.util.spec_from_file_location(name, REPO / 'tools/release' / (name + '.py'))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


provenance = load('release_provenance')
pipeline = load('release_pipeline')


def write(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value), encoding='utf-8')


def git(root, *args):
    result = subprocess.run(['git', '-c', 'commit.gpgsign=false', '-c', 'core.fsmonitor=false',
        '-c', 'core.hooksPath=' + str(root / '.no-hooks'), '-C', str(root), *args], capture_output=True, check=False)
    assert result.returncode == 0, result.stderr.decode(errors='replace')


@pytest.fixture
def repo(tmp_path, monkeypatch):
    root = tmp_path / 'inert-fixture-repo'
    root.mkdir()
    (root / '.gitignore').write_text('/.validation/\n/build/\n/var/\n/dist/\n', encoding='ascii')
    for name in provenance.PACKAGING_PATHS:
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text('# inert packaging fixture\n', encoding='utf-8')
    for name in pipeline.SCRIPTS.values():
        path = root / name
        if not path.exists():
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text('# inert stage fixture, never execute\n', encoding='utf-8')
    (root / 'core').mkdir()
    (root / 'core/fixture.py').write_text('fixture = 1\n', encoding='utf-8')
    write(root / 'package.json', {'version': '0.1.1'})
    compiler = root / '.validation/nsis/Bin/makensis.exe'
    for name in ('Bin/makensis.exe', 'Include/LogicLib.nsh', 'Plugins/x86-unicode/System.dll', 'Stubs/lzma'):
        path = compiler.parent.parent / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(b'inert NSIS fixture, never execute')
    for name in ('var/node', 'var/playwright', '.validation/assets/runtime', '.validation/assets/models', 'build/models', 'dist'):
        (root / name).mkdir(parents=True, exist_ok=True)
    (root / 'var/node/node.exe').write_bytes(b'inert node fixture, never execute')
    (root / 'var/pwsh.exe').write_bytes(b'inert powershell fixture, never execute')
    (root / '.validation/source-check.log').write_text('explicit fixture, not a product gate\n')
    write(root / '.validation/source-fresh.json', {'schema_version': 1, 'kind': 'internal_release_fresh_acceptance',
        'status': 'passed', 'build_id': 'a' * 64, 'manifest_sha256': 'b' * 64})
    write(root / '.validation/recovery.json', {'kind': 'internal_maintenance_synthetic_gate', 'status': 'passed'})
    write(root / '.validation/cold-origin.json', {'scope': 'explicit inert fixture origin, not genuine old user Data'})
    person = 'd' * 64
    for name in ('identities/catalog.json', f'sidecars/beichen/{person}/runtime_state/beichen_hub/xingshi_design_workspace.json',
                 f'sidecars/beichen/{person}/meme_library/catalog.sqlite3'):
        path = root / '.validation/cold/data' / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(b'inert bytes; never open through SQLite')
    git(root, 'init', '--quiet')
    git(root, 'add', '.')
    git(root, '-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid', 'commit', '--quiet', '-m', 'inert fixture')
    monkeypatch.setattr(pipeline, 'ROOT', root)
    return root


def config(root):
    return {'version': '0.1.1', 'candidate_root': 'build/candidate', 'installer': 'build/setup.exe', 'output': 'dist/release.exe',
        'source_fresh_receipt': '.validation/source-fresh.json', 'recovery_receipt': '.validation/recovery.json',
        'powershell': 'var/pwsh.exe', 'node_home': 'var/node', 'compiler': '.validation/nsis/Bin/makensis.exe',
        'playwright_package': 'var/playwright', 'sovits_runtime_source_root': '.validation/assets/runtime',
        'sovits_asset_source_root': '.validation/assets/models', 'model_asset_root': 'build/models',
        'cold_data_root': '.validation/cold/data', 'cold_person_id': 'd' * 64, 'cold_source_evidence': '.validation/cold-origin.json',
        'source_checks': ['.validation/source-check.log'], 'impact_note': 'Explicit synthetic runner contract; no product execution.'}


def test_package_passes_running_interpreter_instead_of_rediscovering_path(tmp_path, monkeypatch):
    interpreter = 'C:/verified interpreter/python.exe'
    monkeypatch.setattr(pipeline.sys, 'executable', interpreter)
    settings = config(tmp_path)
    settings['cpu_cache_root'] = 'var/cpu-cache'
    command = pipeline.command({'root': str(tmp_path), 'config': settings}, 'package', tmp_path / 'output')
    assert command.count('-PythonPath') == 1
    assert command[command.index('-PythonPath') + 1] == interpreter
    assert command[command.index('-OutputExe') + 1] == settings['installer']
    assert command[command.index('-CpuCompanionCacheRoot') + 1] == settings['cpu_cache_root']


@pytest.mark.parametrize('provided', [False, True])
def test_candidate_passes_only_an_explicit_publisher_wheelhouse(repo, provided):
    key = 'sovits_publisher_wheelhouse'
    settings = config(repo)
    wheelhouse = repo / 'var/publisher fixtures/wheelhouse'
    if provided:
        wheelhouse.mkdir(parents=True)
        settings[key] = wheelhouse.relative_to(repo).as_posix()
    output = repo / '.validation/wheelhouse-plan'
    plan = pipeline.create_plan(settings, output, root=repo)
    inputs = pipeline.stage_inputs(plan, 'candidate')['build']
    command = pipeline.command(plan, 'candidate', output)
    assert (key in plan['config']) == (key in inputs) == ('-SoVitsPublisherWheelhouse' in command) == provided
    if provided:
        assert plan['config'][key] == inputs[key] == command[-1] == str(wheelhouse)


def candidate(root):
    target = root / 'build/candidate'
    target.mkdir()
    snapshot = pipeline.source.snapshot(root)
    path = target / 'release-source-inputs.json'
    write(path, snapshot)
    body = {'schema_version': 2, 'version': '0.1.1', 'package_profile': 'internal', 'release_channel': 'internal',
        'release_role': 'update', 'temporary_auth_bypass_capable': False, 'build_id': 'c' * 64,
        'activation': {'validated_from_build_ids': ['a' * 64]}, 'program_files': [{'path': path.name, 'size_bytes': path.stat().st_size,
            'sha256': hashlib.sha256(path.read_bytes()).hexdigest()}]}
    write(target / 'yichen-release-manifest.json', body)
    return target


def test_provenance_real_source_projection_exact_recipe_and_plugin_drift(repo):
    target = candidate(repo)
    compiler = repo / '.validation/nsis/Bin/makensis.exe'
    installer = repo / 'build/setup.exe'
    evidence = repo / '.validation/package-proof'
    evidence.mkdir()
    initial = provenance.validate_packaging(target, compiler, installer, 'internal', True, True, evidence_root=evidence, root=repo)
    record = json.loads((evidence / 'packaging-provenance.json').read_text())
    assert initial['mode'] == 'sealed_source_match'
    assert 'Plugins/x86-unicode/System.dll' in {row['path'] for row in record['recipe']['compiler']['files']}
    wrapper = repo / provenance.PACKAGING_PATHS[0]
    wrapper.write_text('# changed packaging only\n')
    second = repo / '.validation/changed-proof'
    second.mkdir()
    with pytest.raises(ValueError, match='explicit_packaging_recipe_required'):
        provenance.validate_packaging(target, compiler, installer, 'internal', True, True, evidence_root=second, root=repo)
    recipe = repo / '.validation/review.json'
    write(recipe, provenance.review(provenance.assess(target, compiler, installer, 'internal', True, True, root=repo)))
    accepted = provenance.validate_packaging(target, compiler, installer, 'internal', True, True, evidence_root=second, recipe=recipe, root=repo)
    before = repo / '.validation/descriptor.json'
    write(before, accepted)
    assert provenance.validate_packaging(target, compiler, installer, 'internal', True, True, evidence_root=second,
        recipe=recipe, expected_provenance=before, root=repo) == accepted
    (compiler.parent.parent / 'Plugins/x86-unicode/System.dll').write_bytes(b'changed plugin')
    with pytest.raises(ValueError, match='reviewed_recipe_mismatch'):
        provenance.validate_packaging(target, compiler, installer, 'internal', True, True, evidence_root=second,
            recipe=recipe, expected_provenance=before, root=repo)
    (repo / 'core/fixture.py').write_text('fixture = 2\n')
    with pytest.raises(ValueError, match='program_changed_new_candidate_required'):
        provenance.assess(target, compiler, installer, 'internal', True, True, root=repo)


def test_manifest_above_16mib_is_bounded_but_supported_and_legacy_source_drift_is_not_waived(repo):
    target = candidate(repo)
    path = target / 'yichen-release-manifest.json'
    body = json.loads(path.read_text())
    body['explicit_test_padding'] = 'x' * (17 * 1024 * 1024)
    write(path, body)
    assert path.stat().st_size > 16 * 1024 * 1024
    assessed = provenance.assess(target, repo / '.validation/nsis/Bin/makensis.exe', repo / 'build/setup.exe', 'internal', root=repo)
    assert assessed['candidate']['build_id'] == 'c' * 64
    legacy = provenance.validate_compiled_packaging(target, repo / 'build/setup.exe', {}, root=repo)
    assert legacy['binding']['kind'] == 'legacy_full_source_match' and legacy['binding']['compiler_provenance_claimed'] is False
    (repo / provenance.PACKAGING_PATHS[0]).write_text('# new wrapper\n')
    with pytest.raises(ValueError, match='legacy_full_source_match_required'):
        provenance.validate_compiled_packaging(target, repo / 'build/setup.exe', {}, root=repo)


def simulated(calls, *, fail_candidate=False):
    def invoke(args, cwd, environment, evidence, name):
        calls.append((name, args))
        out, err = evidence / (name + '.stdout.log'), evidence / (name + '.stderr.log')
        out.write_text('v3.13\n' if name == 'probe-0' else 'fixture only\n', encoding='utf-8')
        err.write_text('', encoding='utf-8')
        if name == 'candidate' and not fail_candidate:
            candidate(Path(cwd))
        return {'natural_exit_code': 7 if name == 'candidate' and fail_candidate else 0, 'stdout': str(out), 'stderr': str(err),
                'scope': 'simulated outcome, no native product was executed'}
    return invoke


@pytest.mark.parametrize('relative_preflight,relative_candidate', ((True, False), (False, True), (True, True)))
def test_runner_cli_plan_spelling_keeps_stage_evidence_canonical(repo, monkeypatch, capsys, relative_preflight, relative_candidate):
    output = repo / '.validation/relative-plan'
    pipeline.create_plan(config(repo), output, root=repo)
    plan = output / 'plan.json'
    monkeypatch.chdir(repo)
    relative = plan.relative_to(repo)
    assert pipeline.json_ref(relative) == pipeline.json_ref(plan)
    for stage in ('preflight', 'candidate'):
        assert pipeline.paths(relative, stage) == pipeline.paths(plan, stage)
    calls = []
    invoke = simulated(calls)
    run_stage = pipeline.run_stage

    def simulated_run(plan_file, stage, *, reuse=None):
        return run_stage(plan_file, stage, reuse=reuse, invoke=invoke)

    monkeypatch.setattr(pipeline, 'run_stage', simulated_run)
    for stage, use_relative in (('preflight', relative_preflight), ('candidate', relative_candidate)):
        monkeypatch.setattr(pipeline.sys, 'argv', ['release_pipeline.py', 'run', '--plan', str(relative if use_relative else plan),
            '--stage', stage, '--execute-reviewed-stage'])
        pipeline.main()
        assert json.loads(capsys.readouterr().out)['status'] == 'passed'
        evidence, domain = pipeline.paths(plan, stage)
        assert evidence.is_absolute() and domain.is_absolute()
        result = json.loads((evidence / 'result.json').read_text())
        assert all(Path(ref['path']).is_absolute() for ref in result['artifacts'])
        for ref in result['artifacts']:
            pipeline.checked_ref(ref)
    preflight = json.loads((output / 'stages/01-preflight/preflight.json').read_text())
    assert all(Path(fact[key]).is_absolute() for fact in preflight['tool_processes'] for key in ('stdout', 'stderr'))
    assert [name for name, _ in calls] == ['probe-0', 'probe-1', 'probe-2', 'candidate']


def test_runner_relative_stage_artifact_still_rejects_same_size_content_change(repo, monkeypatch):
    output = repo / '.validation/changed-artifact-plan'
    pipeline.create_plan(config(repo), output, root=repo)
    plan = output / 'plan.json'
    monkeypatch.chdir(repo)
    calls = []
    invoke = simulated(calls)
    pipeline.run_stage(plan.relative_to(repo), 'preflight', invoke=invoke)
    artifact = output / 'stages/01-preflight/preflight.json'
    before = artifact.read_bytes()
    after = before.replace(b'false', b'true ', 1)
    assert before != after and len(before) == len(after)
    artifact.write_bytes(after)
    with pytest.raises(ValueError, match='referenced_metadata_changed'):
        pipeline.run_stage(plan, 'candidate', invoke=invoke)
    assert len(calls) == 3 and not (output / 'stages/02-candidate').exists()
    assert not (repo / 'build/candidate').exists()


@pytest.mark.parametrize('relative_claim', (True, False))
def test_runner_unresolved_claim_cannot_replay_through_other_plan_spelling(repo, monkeypatch, relative_claim):
    output = repo / '.validation/unresolved-plan'
    pipeline.create_plan(config(repo), output, root=repo)
    plan = output / 'plan.json'
    monkeypatch.chdir(repo)
    relative = plan.relative_to(repo)
    calls = []
    invoke = simulated(calls)
    pipeline.run_stage(relative, 'preflight', invoke=invoke)
    evidence, _ = pipeline.paths(relative if relative_claim else plan, 'candidate')
    evidence.mkdir()
    claim = {'stage': 'candidate', 'scope': 'inert crash-before-result fixture; original outcome is unknown'}
    write(evidence / 'claim.json', claim)
    for spelling in (relative, plan):
        with pytest.raises(FileExistsError):
            pipeline.run_stage(spelling, 'candidate', invoke=invoke)
    assert json.loads((evidence / 'claim.json').read_text()) == claim
    assert not (evidence / 'result.json').exists() and not (repo / 'build/candidate').exists()
    assert len(calls) == 3


def test_runner_create_only_claim_holds_failure_and_cannot_replay_or_advance(repo):
    output = repo / '.validation/plan-one'
    pipeline.create_plan(config(repo), output, root=repo)
    plan = output / 'plan.json'
    calls = []
    invoke = simulated(calls, fail_candidate=True)
    pipeline.run_stage(plan, 'preflight', invoke=invoke)
    with pytest.raises(ValueError, match='child_failed_or_unknown'):
        pipeline.run_stage(plan, 'candidate', invoke=invoke)
    result = json.loads((output / 'stages/02-candidate/result.json').read_text())
    assert result['status'] == 'HOLD_failed_or_unknown_no_replay' and result['process']['natural_exit_code'] == 7
    with pytest.raises(FileExistsError):
        pipeline.run_stage(plan, 'candidate', invoke=invoke)
    with pytest.raises(FileNotFoundError):
        pipeline.run_stage(plan, 'package', invoke=invoke)
    assert [name for name, _ in calls].count('candidate') == 1 and len(calls) == 4
    with pytest.raises(FileExistsError):
        pipeline.create_plan(config(repo), output, root=repo)


def test_runner_reuses_same_program_without_execution_but_rejects_changed_program_and_data_output(repo):
    first = repo / '.validation/plan-first'
    pipeline.create_plan(config(repo), first, root=repo)
    calls = []
    invoke = simulated(calls)
    pipeline.run_stage(first / 'plan.json', 'preflight', invoke=invoke)
    pipeline.run_stage(first / 'plan.json', 'candidate', invoke=invoke)
    old = first / 'stages/02-candidate/result.json'
    (repo / provenance.PACKAGING_PATHS[0]).write_text('# changed packaging only\n')
    second = repo / '.validation/plan-second'
    pipeline.create_plan(config(repo), second, root=repo)
    pipeline.run_stage(second / 'plan.json', 'preflight', invoke=invoke)
    before = len(calls)
    result = pipeline.run_stage(second / 'plan.json', 'candidate', reuse=old, invoke=invoke)
    assert result['status'] == 'reused_passed' and len(calls) == before and result['origin']['path'] == str(old)
    (repo / 'core/fixture.py').write_text('fixture = 9\n')
    third = repo / '.validation/plan-third'
    pipeline.create_plan(config(repo), third, root=repo)
    pipeline.run_stage(third / 'plan.json', 'preflight', invoke=invoke)
    with pytest.raises(ValueError, match='reuse_inputs_or_result_mismatch'):
        pipeline.run_stage(third / 'plan.json', 'candidate', reuse=old, invoke=invoke)
    assert [name for name, _ in calls].count('candidate') == 1
    unsafe = copy.deepcopy(config(repo))
    unsafe['output'] = 'dist/data/unsafe.exe'
    with pytest.raises(ValueError, match='personal_data'):
        pipeline.create_plan(unsafe, repo / '.validation/unsafe-plan', root=repo)
    with pytest.raises(ValueError, match='personal_data'):
        pipeline.create_plan(config(repo), repo / '.validation/cold/data/forbidden-plan', root=repo)


def test_runner_consumes_real_fresh_activation_and_update_seal_shapes_without_fake_top_level_fields(repo):
    target = candidate(repo)
    output = repo / '.validation/real-shapes'
    plan = pipeline.create_plan(config(repo), output, root=repo)
    manifest, manifest_ref = pipeline.manifest(plan)
    assert 'validated_from_build_ids' not in manifest
    assert 'package_profile' not in json.loads((repo / '.validation/source-fresh.json').read_text())
    compiled = {'status': 'compiled_not_runtime_accepted', 'build_id': manifest['build_id'], 'sha256': 'e' * 64,
        'cpu_data_companion': {'scope': 'inert metadata fixture, not product acceptance'}}
    write(repo / 'build/setup.exe.json', compiled)
    fresh = {'kind': 'internal_release_fresh_acceptance', 'status': 'passed', 'build_id': manifest['build_id'],
        'manifest_sha256': manifest_ref['sha256'], 'installer_sha256': compiled['sha256']}
    fresh_root = output / 'outputs/05-fresh'
    write(fresh_root / 'receipt.json', fresh)
    assert len(pipeline.outputs(plan, 'fresh', fresh_root, output)) == 1
    cpu_artifact = output / 'inert-cpu.json'
    write(cpu_artifact, {'scope': 'simulated metadata contract, no App or model was run'})
    update = {'kind': 'internal_release_same_schema_update', 'status': 'passed',
        'seals': {'baseline_build': plan['source_build_id'], 'baseline_manifest_sha256': plan['source_manifest_sha256'],
            'candidate_build': manifest['build_id'], 'candidate_manifest_sha256': manifest_ref['sha256'],
            'installer_sha256': compiled['sha256']},
        'installed_cpu_speech': {'kind': 'installed_owner_cpu_speech_acceptance', 'status': 'passed', 'enabled': True,
            'receipt_artifact': str(cpu_artifact)}}
    update_root = output / 'outputs/06-upgrade'
    write(update_root / 'receipt.json', update)
    assert 'build_id' not in update and 'baseline_build_id' not in update
    assert len(pipeline.outputs(plan, 'upgrade', update_root, output)) == 2
    update['seals']['candidate_build'] = 'f' * 64
    write(update_root / 'receipt.json', update)
    with pytest.raises(ValueError, match='installed_cpu_acceptance_missing'):
        pipeline.outputs(plan, 'upgrade', update_root, output)


def test_runner_explicit_prebuilt_is_pinned_but_not_a_cache_hit_or_a_payload_verification(repo):
    candidate(repo)
    old = repo / 'build/old-setup.exe'
    old.write_bytes(b'inert old compiler output, never execute')
    write(Path(str(old) + '.json'), {'scope': 'only an input reference, deep verification is the companion helper duty'})
    current = config(repo)
    current['cpu_companion_source_installer'] = str(old)
    plan_root = repo / '.validation/prebuilt-plan'
    plan = pipeline.create_plan(current, plan_root, root=repo)
    args = pipeline.command(plan, 'package', plan_root / 'outputs/04-package')
    assert args[args.index('-CpuCompanionSourceInstaller') + 1] == str(old)
    assert '-CpuCompanionCacheRoot' not in args and 'cpu_cache_root' not in plan['config']
    assert plan['prebuilt_companion_source']['path'] == str(old) + '.json'
    both = {**current, 'cpu_cache_root': 'var/release-cache/cpu-data'}
    with pytest.raises(ValueError, match='prebuilt_and_cache_are_exclusive'):
        pipeline.create_plan(both, repo / '.validation/conflicting-source-plan', root=repo)
    write(Path(str(old) + '.json'), {'scope': 'changed after the immutable plan'})
    with pytest.raises(ValueError, match='referenced_metadata_changed'):
        pipeline.load_plan(plan_root / 'plan.json')


def test_recipe_contents_are_pinned_not_only_the_filename(repo):
    recipe = repo / '.validation/reviewed-recipe.json'
    write(recipe, {'scope': 'inert operator review fixture, never product approval'})
    current = {**config(repo), 'packaging_recipe': str(recipe)}
    root = repo / '.validation/pinned-recipe-plan'
    plan = pipeline.create_plan(current, root, root=repo)
    assert plan['packaging_recipe_ref']['sha256'] == hashlib.sha256(recipe.read_bytes()).hexdigest()
    pipeline.load_plan(root / 'plan.json')
    write(recipe, {'scope': 'different bytes at the same filename'})
    with pytest.raises(ValueError, match='referenced_metadata_changed'):
        pipeline.load_plan(root / 'plan.json')


def test_package_reuse_checks_real_shared_provenance_before_a_fresh_stage(repo, monkeypatch):
    target = candidate(repo)
    root = repo / '.validation/package-reuse-plan'
    plan = pipeline.create_plan(config(repo), root, root=repo)
    original = repo / '.validation/inert-original-package'
    original.mkdir()
    binding = provenance.validate_packaging(target, repo / '.validation/nsis/Bin/makensis.exe',
        repo / 'build/setup.exe', 'internal', True, True, evidence_root=original, root=repo)
    compiled = {'status': 'compiled_not_runtime_accepted', 'build_id': 'c' * 64, 'sha256': 'e' * 64,
        'cpu_data_companion': {'scope': 'inert metadata, not actual packaging'}, 'packaging_recipe': binding}
    assert provenance.validate_compiled_packaging(target, repo / 'build/setup.exe', compiled, root=repo)['binding'] == binding
    receipt = repo / 'build/setup.exe.json'
    write(receipt, compiled)
    _, artifact = pipeline.json_ref(receipt)
    inputs = pipeline.stage_inputs(plan, 'package', {})
    result = original / 'result.json'
    write(result, {'schema_version': 1, 'kind': 'fixed_internal_release_stage', 'stage': 'package',
        'status': 'passed', 'input_key': pipeline.digest(inputs), 'artifacts': [artifact],
        'scope': 'simulated prior stage; no compiler or product executed'})
    (repo / '.validation/nsis/Plugins/x86-unicode/System.dll').write_bytes(b'different plugin at same path')
    monkeypatch.setattr(pipeline, 'prerequisites', lambda *args: {})

    def forbidden(*args):
        raise AssertionError('A stale package reuse must not run a child or reach fresh installation.')

    with pytest.raises(ValueError, match='record_changed|binding_changed|inputs_changed|provenance'):
        pipeline.run_stage(root / 'plan.json', 'package', reuse=result, invoke=forbidden)
    held = json.loads((root / 'stages/04-package/result.json').read_text())
    assert held['status'] == 'HOLD_failed_or_unknown_no_replay' and 'origin' not in held
