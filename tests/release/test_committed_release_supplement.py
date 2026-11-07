"""Post-commit verification can finish without rewriting HOLD or replaying an update."""
from copy import deepcopy
import importlib
from pathlib import Path
import sys

import pytest

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / 'tools/release'))
publisher = importlib.import_module('publish_internal_release')


def evidence():
    source, target = 'a' * 64, 'b' * 64
    program = ROOT / '.validation/not-executed-supplement-fixture/installed-baseline/releases' / target
    process = {'pid': 42, 'creation_ticks_utc': '123456789012345678', 'executable': str(program / 'yichen.exe')}
    identity = {'person_id': 'c' * 64, 'device_id': 'd' * 32, 'workspace_id': 'e' * 32, 'process': process, 'build_id': target}
    previous = {**identity, 'process': {**process, 'pid': 41}, 'build_id': source}
    before = {'status': 'passed', 'kind': 'internal_release_owner_readback', 'version': 1, 'phase': 'before_upgrade',
              'owner_response_artifact': 'before.json', 'conversation': {'request_id': 'original-seed'},
              'registered_catalog': {'protocol_id': 'original-protocol'}, 'candidate_files': [{'path': 'original.txt'}],
              'native_persistent_owners': {'normal_identity': previous}}
    original = {'kind': 'internal_release_same_schema_update', 'status': 'HOLD_failed_or_unknown_no_replay',
        'stage': 'probe_login_and_readback_attempted', 'failure': {'code': 'internal_update.owner_hook_failed', 'owner_code': 'owner_readback.after_failed_no_replay'},
        'seals': {'baseline_build': source, 'candidate_build': target, 'installer_sha256': 'f' * 64, 'baseline_manifest_sha256': '1' * 64},
        'commit': {'outcome': 'committed', 'phase': 'activated_without_data_migration', 'session_id': '2' * 64,
                   'current_build_id': source, 'candidate_build_id': target, 'active_build_id': target},
        'counters': {'original_update_attempts': 1}, 'updated_process': process,
        'data': str(ROOT / '.validation/not-executed-supplement-fixture/installed-baseline/data'),
        'input_installer': 'setup.exe', 'processes': [{'executable': 'setup.exe', 'pid': 7}],
        'transaction_proof': {'phase': 'activated_without_data_migration', 'data_snapshot_unchanged': True},
        'baseline_natural_exit': {'code': 0, 'signal': None}, 'backup_readback': {'old-data': {'files': 2}, 'old-program': {'files': 3}},
        'baseline_application_version': '0.1.0', 'probe_application_version': '0.1.1', 'code_payload_changed': True,
        'application_version_transition_validated': True, 'owner_readback': {'before': before}}
    binding = {'validated': True, 'original_receipt': {'path': str(ROOT / '.validation/original/receipt.json'), 'sha256': '3' * 64},
        'source_build_id': source, 'candidate_build_id': target, 'installer_sha256': 'f' * 64, 'session_id': '2' * 64,
        'target_process': process, 'data_root': original['data']}
    changes = {'original_values_verified_before_changes': True, 'original_channel_changed_fields': ['enabled'],
        'original_channel_enabled': False, 'original_private_key_read': False, 'original_private_key_replaced': False,
        'new_channel_id': 'internal_owner_supplement_' + '4' * 24, 'new_independent_loopback_provider': True,
        'original_provider_reused': False, 'role_changes': ['primary_chat']}
    after = {'kind': 'internal_release_owner_readback', 'version': 1, 'phase': 'after_upgrade', 'status': 'passed',
        'state': 'readback_completed', 'scope': 'committed_transaction_independent_post_hold_acceptance', 'owner_response_artifact': 'after.json',
        'original_notebook_auth_epoch': {'retained': False, 'compared': False},
        'saved_user_configuration': {'comparison_completed_before_explicit_test_configuration_changes': True},
        'conversation': {'request_id': 'independent-readback', 'acknowledged': True},
        'registered_catalog': before['registered_catalog'], 'candidate_files': before['candidate_files'],
        'native_persistent_owners': {'normal_identity': identity}, 'explicit_test_configuration_changes': changes,
        'local_provider_audit': [{'phase': 'readback', 'step': n} for n in range(5)],
        'continuation': {'original_binding': binding, 'original_hold_unchanged': True, 'original_seed_replayed': False,
            'original_installer_replayed': False, 'new_readback_tasks': 1, 'original_provider_reused': False}}
    python = str(program / 'runtime/beichen-sidecar/_internal/runtime/gpt-sovits-minimal/python-runtime/python.exe')
    supplement = {'schema_version': 1, 'kind': 'internal_release_committed_acceptance_supplement', 'status': 'passed', 'stage': 'completed',
        'original_hold_unchanged': True, 'counters': {'installer_starts': 0, 'identity_creates': 0, 'seed_replays': 0, 'business_retries': 0, 'new_readback_tasks': 1},
        'continuation_claim': {'path': str(ROOT / '.validation/committed-acceptance-fixture.claim.json'), 'sha256': '6' * 64},
        'original_binding': binding, 'readonly_preservation': {'kind': 'committed_owner_readonly_preservation', 'status': 'passed',
            'business_mutations': 0, 'original_binding': binding, 'all_original_public_configuration_compared_before_test_changes': True,
            'original_notebook_auth_epoch': {'retained': False, 'compared': False}}, 'owner_readback': {'after': after},
        'installed_cpu_speech': {'kind': 'installed_owner_cpu_speech_acceptance', 'status': 'passed', 'enabled': True,
            'attempts': [{'status': 'passed'}, {'status': 'passed'}], 'automatic_retries': 0, 'prewarm_calls': 0,
            'owner': {k: identity[k] for k in ('person_id', 'device_id', 'workspace_id')}, 'worker_process': {
                'status': 'verified_installed_interpreter', 'observation_attempts': 1, 'expected_executable': python,
                'observed': {'pid': 55, 'executable': python, 'creation_ticks_utc': '123456789012345678'}, 'public_worker_pids': [55, 55]}},
        'verifier_resource_cleanup': {'status': 'closed'}, 'cdp_disconnected': True,
        'probe_natural_exit': {'status': 'exited', 'natural_exit_code': 0},
        'probe_exit_acknowledgement': {'kind': 'acknowledged', 'accepted': True},
        'original_installer_natural_exit': {'code': 0, 'signal': None},
        'installer_output_completion': {'complete': True, 'timed_out': False, 'missing_facts': [],
            'child_exit': {'code': 0, 'signal': None}, 'child_close': {'code': 0, 'signal': None},
            **{lane: {'readable_present': True, 'readable_end': True, 'readable_close': True, 'writer_present': True,
                'writer_finish': True, 'writer_close': True, 'readable_error': None, 'writer_error': None}
               for lane in ('stdout', 'stderr')}}}
    return original, supplement


def test_combination_keeps_original_hold_and_uses_late_exit_without_mutating_old_process_row():
    original, supplement = evidence()
    snapshot = deepcopy(original)
    combined = publisher.committed_supplement_view(original, supplement)
    assert original == snapshot
    assert combined['status'] == 'HOLD_failed_or_unknown_no_replay'
    assert 'exit' not in original['processes'][0]
    assert combined['processes'][0]['exit'] == {'code': 0, 'signal': None}
    assert combined['owner_readback']['after']['original_notebook_auth_epoch'] == {'retained': False, 'compared': False}


@pytest.mark.parametrize('change', ['unknown_commit', 'installer_replayed', 'seed_replayed', 'business_retry',
    'different_target', 'different_identity', 'reused_provider', 'original_key_changed', 'premature_changes',
    'old_task_replayed', 'cpu_missing', 'wrong_python', 'missing_worker_clock', 'incomplete_eof', 'boolean_counter'])
def test_combination_refuses_stale_unknown_or_replayed_evidence(change):
    original, supplement = evidence()
    if change == 'unknown_commit': original['commit']['outcome'] = 'uncertain'
    elif change == 'installer_replayed': supplement['counters']['installer_starts'] = 1
    elif change == 'seed_replayed': supplement['counters']['seed_replays'] = 1
    elif change == 'business_retry': supplement['counters']['business_retries'] = 1
    elif change == 'different_target': supplement['original_binding']['target_process'] = {'pid': 99}
    elif change == 'different_identity': supplement['owner_readback']['after']['native_persistent_owners']['normal_identity']['device_id'] = '5' * 32
    elif change == 'reused_provider': supplement['owner_readback']['after']['continuation']['original_provider_reused'] = True
    elif change == 'original_key_changed': supplement['owner_readback']['after']['explicit_test_configuration_changes']['original_private_key_replaced'] = True
    elif change == 'premature_changes': supplement['readonly_preservation']['all_original_public_configuration_compared_before_test_changes'] = False
    elif change == 'old_task_replayed': supplement['owner_readback']['after']['conversation']['request_id'] = 'original-seed'
    elif change == 'cpu_missing': supplement.pop('installed_cpu_speech')
    elif change == 'wrong_python': supplement['installed_cpu_speech']['worker_process']['observed']['executable'] = str(ROOT / 'system-python.exe')
    elif change == 'missing_worker_clock': supplement['installed_cpu_speech']['worker_process']['observed'].pop('creation_ticks_utc')
    elif change == 'incomplete_eof': supplement['installer_output_completion']['complete'] = False
    elif change == 'boolean_counter': supplement['counters']['installer_starts'] = False
    with pytest.raises(ValueError):
        publisher.committed_supplement_view(original, supplement)


def test_original_hold_alone_cannot_be_promoted_by_the_old_success_gate():
    original, supplement = evidence()
    source, target = original['seals']['baseline_build'], original['seals']['candidate_build']
    manifest = {'package_profile': 'internal', 'release_channel': 'internal', 'release_role': 'update',
        'distribution': 'portable-release', 'temporary_auth_bypass_capable': False, 'build_id': target,
        'version': '0.1.1', 'activation': {'validated_from_build_ids': [source]}}
    compiled = {'status': 'compiled_not_runtime_accepted', 'build_id': target, 'package_profile': 'internal',
        'fresh_only': False, 'release_role': 'update', 'publisher_signature_claimed': False, 'sha256': 'f' * 64}
    def fresh(build, sha, manifest_sha):
        return {'kind': 'internal_release_fresh_acceptance', 'status': 'passed', 'build_id': build,
            'installer_sha256': sha, 'manifest_sha256': manifest_sha, 'application_starts': 0, 'old_data_inherited': False,
            'steps': [{'name': name, 'natural_exit_code': code} for name, code in
                [('fresh-install', 0), ('existing-target-refusal', 2), ('installed-inventory', 0)]]}
    current, previous = fresh(target, 'f' * 64, '7' * 64), fresh(source, '8' * 64, '1' * 64)
    recovery = {'kind': 'internal_maintenance_synthetic_gate', 'status': 'passed', 'required_tests': publisher.REQUIRED,
                'process': {'natural_exit_code': 0}}
    with pytest.raises(ValueError):
        publisher.validate_reports(manifest, compiled, current, original, recovery, previous)
    publisher.validate_reports(manifest, compiled, current, original, recovery, previous, supplement)
    assert original['status'] == 'HOLD_failed_or_unknown_no_replay'
