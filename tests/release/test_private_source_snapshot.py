"""Synthetic filename/content audit fixtures; never inspect production data or Git history."""
import gzip
import hashlib
import importlib.util
import io
import json
from pathlib import Path
from types import SimpleNamespace

import pytest


REPO = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location(
    'private_source_snapshot', REPO / 'tools/release/prepare-private-source-snapshot.py')
snapshot = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(snapshot)


def test_live_maintenance_fixture_is_not_a_source_input():
    root = 'apps/yichen-maintenance/.program-activation-3184-1794691288593343200-0'
    for name in (root, f'{root}/program/yichen-release-manifest.json', f'{root}/data/owner.json'):
        assert not snapshot.source_policy.selected(name)
        assert snapshot.classify(name) == ('excluded', 'synthetic_maintenance_activation_tree')
    assert snapshot.source_policy.selected('apps/yichen-maintenance/src/transaction/activation_tests.rs')


def create(root, name, content=b'fixture = 1\n'):
    path = root / name
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(content)
    return path


def test_only_explicit_public_markdown_and_compiled_test_evidence_are_exportable():
    assert snapshot.classify('docs/public/install.md') == ('text', 'source_text')
    ledger = 'docs/handoffs/round2-019-upgrade-target-delta-20261115.json'
    assert snapshot.classify(ledger) == ('text', 'compiled_release_test_evidence')
    assert not snapshot.source_policy.selected(ledger)
    for name in ['docs/internal/install.md', 'docs/public/build.zip',
                 'docs/public/.env', 'docs/public/AGENTS.md',
                 'docs/handoffs/other-ledger.json',
                 '00_project_guidance/INSTALL.md']:
        assert snapshot.classify(name)[0] == 'excluded'
    assert snapshot.classify('core/llm_core/local_deploy/models/THIRD_PARTY_NOTICES.md')[0] == 'text'
    assert snapshot.classify('core/llm_core/local_deploy/models/private.json')[0] == 'excluded'


@pytest.mark.parametrize('name', [
    'interop-test-a/core/kept.py', '.g1-test-runs/app.py', 'test_programs/core/app.py',
    '.tmp-other/app.py', 'apps/.tmp-other/app.py', 'android/.gradle/session.json',
    'core/models/weights.py', 'core/runtime_state/private.json', 'core/data/person.json',
    'assets/personal.key', 'tools/.env.local', 'core/runtime/python.exe',
    'apps/demo/.Secrets/backup.json', 'crates/demo/.minisign/readme.txt', 'assets/mobile.JKS',
    '00_project_guidance/guide.md', '00_project_guidance/policy.json',
    'tools/design/preview/input.png', 'TOOLS/DESIGN/preview/index.html',
    'AGENTS.md', 'apps/example/agents.override.md', 'core/.agents/skills/example/SKILL.md',
    'core/.codex/config.toml', 'tools/build-progress-plugin/skills/build-progress/SKILL.md',
    'tools/build-progress-plugin/plugin.json', 'android/app/src/main/Main.kt',
    'tools/verify/retire-test-keys.ps1', 'tools/verify/retire-test-keys.test.ps1',
    'tools/verify/retire-old-keys.ps1', 'tools/verify/retire-old-keys.test.ps1',
    'tools/verify/retire-live-keys.ps1', 'tools/verify/retire-live-keys.test.ps1',
    'tools/verify/credential-retirement-batch-once.ps1',
    'tools/verify/credential-retirement-batch-native.cs',
    'TOOLS/VERIFY/RETIRE-LIVE-KEYS.PS1', 'tools/dev/diagnostics/README.md',
    'tests/frontend/CANVAS_EDITOR_WORKER_ASSETS_REPORT_20261027.md',
    'tests/beichen_hub/sequence_public_author_validation_packet.md',
    'apps/example/tests/JOINT_BROWSER_REPORT_20261027.md',
    'apps/example/src/VALIDATION.md',
    'apps/yichen-desktop-ui/tests/notebook-office/README.md',
    'tools/verify/formal-governance-keys-read.ps1',
    'tools/verify/formal-governance-keys-read.test.ps1',
    'tools/verify/credential-project-readback-c9.ps1',
    'tools/verify/credential-project-readback-c9.test.ps1',
    'tools/verify/formal-governance-key-read/Cargo.toml',
    'tools/verify/formal-governance-key-read/Cargo.lock',
    'tools/verify/formal-governance-key-read/src/main.rs',
    'TOOLS/VERIFY/FORMAL-GOVERNANCE-KEYS-READ.PS1',
    'tools/verify/credential-desktop-broker.cs',
    'tools/verify/credential-desktop-causal-once.ps1',
    'tools/verify/credential-matched-pair-once.ps1',
    'tools/verify/credential-neutral-pair-once.ps1',
    'tools/verify/credential-project-inventory-c3.ps1',
    'tools/verify/credential-project-inventory-once.ps1',
    'tools/verify/credential-rust-recheck-once.ps1',
    'tools/verify/credential-neutral-pair-sequence.test.ps1',
    'tools/verify/credential-project-inventory-c3.test.ps1',
    'assets/ai-avatar/desktop-pet/concepts/chibi-anime-girl-concepts-v1.png',
    'assets/ai-avatar/desktop-pet/mint-ponytail/run/final/spritesheet-extended.webp',
    'assets/ai-avatar/desktop-pet/mint-ponytail/run/final/validation-extended.json',
    'assets/ai-avatar/desktop-pet/mint-ponytail/run/pet_request.json',
    'assets/ai-avatar/desktop-pet/mint-ponytail/run/qa/chroma-despill-extended.json',
    'assets/ai-avatar/desktop-pet/mint-ponytail/run/qa/contact-sheet-extended.png',
    'assets/ai-avatar/desktop-pet/mint-ponytail/run/qa/direction-blind-answer-key.json',
    'assets/ai-avatar/desktop-pet/mint-ponytail/run/qa/direction-blind-pairs.png',
    'assets/ai-avatar/desktop-pet/mint-ponytail/run/qa/direction-blind-validation.json',
    'assets/ai-avatar/desktop-pet/mint-ponytail/run/qa/direction-blind-verdicts.json',
    'assets/ai-avatar/desktop-pet/mint-ponytail/run/qa/direction-semantics.json',
    'assets/ai-avatar/desktop-pet/mint-ponytail/run/qa/look-continuity.json',
    'assets/ai-avatar/desktop-pet/mint-ponytail/run/qa/look-directions.png',
    'assets/ai-avatar/desktop-pet/mint-ponytail/run/qa/previews/failed.gif',
    'assets/ai-avatar/desktop-pet/mint-ponytail/run/qa/previews/idle.gif',
    'assets/ai-avatar/desktop-pet/mint-ponytail/run/qa/previews/jumping.gif',
    'assets/ai-avatar/desktop-pet/mint-ponytail/run/qa/previews/review.gif',
    'assets/ai-avatar/desktop-pet/mint-ponytail/run/qa/previews/running-left.gif',
    'assets/ai-avatar/desktop-pet/mint-ponytail/run/qa/previews/running-right.gif',
    'assets/ai-avatar/desktop-pet/mint-ponytail/run/qa/previews/running.gif',
    'assets/ai-avatar/desktop-pet/mint-ponytail/run/qa/previews/waiting.gif',
    'assets/ai-avatar/desktop-pet/mint-ponytail/run/qa/previews/waving.gif',
    'assets/ai-avatar/desktop-pet/mint-ponytail/run/qa/review.json',
    'assets/ai-avatar/desktop-pet/mint-ponytail/run/qa/run-summary.json',
    'assets/ai-avatar/desktop-pet/references/mint-ponytail-character-choice.png',
    'assets/ai-avatar/desktop-pet/xiaochen/qa/blind-review-resolution.json',
    'assets/ai-avatar/desktop-pet/xiaochen/qa/chroma-despill.json',
    'assets/ai-avatar/desktop-pet/xiaochen/qa/contact-sheet.png',
    'assets/ai-avatar/desktop-pet/xiaochen/qa/current-validation.json',
    'assets/ai-avatar/desktop-pet/xiaochen/qa/direction-blind-validation.json',
    'assets/ai-avatar/desktop-pet/xiaochen/qa/direction-semantics.json',
    'assets/ai-avatar/desktop-pet/xiaochen/qa/look-continuity.json',
    'assets/ai-avatar/desktop-pet/xiaochen/qa/look-directions.png',
    'assets/ai-avatar/desktop-pet/xiaochen/qa/run-summary.json',
    'assets/ai-avatar/desktop-pet/xiaochen/qa/validation.json',
    'tools/migration/import-xingshi-history.ps1',
    'tools/migration/import-xingshi-history.py',
    'tools/migration/import-xingshi-history.test.ps1',
    'tools/migration/xingshi_history_import.py',
    'tools/migration/test_xingshi_history_import.py',
    'tools/migration/xingshi-pg-runtime.ps1',
    'tools/migration/xingshi-history-import-helper/Cargo.toml',
    'tools/migration/xingshi-history-import-helper/Cargo.lock',
    'tools/migration/xingshi-history-import-helper/src/main.rs',
    'tools/migration/README.md',
    'tools/verify/isolated-owned-reopen-20261105.mjs',
    'tools/verify/isolated-owned-reopen-20261105.test.mjs',
    'tools/verify/ui-prototype/review.mjs',
    'tools/verify/ui-prototype/prototype.tsx',
    'tools/verify/ui-prototype/prototype.css',
    'tools/verify/ui-prototype/index.html',
    'tools/verify/ui-prototype/build.mjs',
    'tools/verify/staged-media-observation.mjs',
    'tools/verify/staged-media-observation.test.mjs',
    'tools/verify/staged-final-settlement.test.mjs',
    'tools/verify/source-initialization-f14.mjs',
    'tools/verify/source-initialization-f14.test.mjs',
    '.validation/d05-local-1106/voice.json',
    '.validation/d05-local-1106/old/internal-release-owner-readback.mjs',
    'apps/yichen-maintenance/.installer-upgrade-5544-1794691288593343200-0/program/yichen-release-manifest.json',
])
def test_temporary_private_model_and_runtime_paths_are_excluded_without_read(name, tmp_path, monkeypatch):
    monkeypatch.setattr(snapshot, 'ordinary_file', lambda _path: pytest.fail('Excluded content was touched.'))
    report = snapshot.audit(tmp_path, [name])
    assert report['counts']['excluded_names'] == 1
    assert report['candidates'] == []


def test_installer_upgrade_test_trees_are_not_bound_as_production_source():
    assert not snapshot.source_policy.selected(
        'apps/yichen-maintenance/.INSTALLER-UPGRADE-1-2-0/program/yichen-release-manifest.json'
    )
    assert snapshot.source_policy.selected('apps/yichen-maintenance/src/installer_upgrade.rs')


@pytest.mark.parametrize('name', [
    'tests/fixtures/synthetic.json', 'apps/example/tests/view.test.tsx',
    'tools/runtime/prepare.py', 'core/channel/config.py', 'crates/example/src/lib.rs',
    'third_party/webview2/runtime-selection.json',
    'Cargo.lock', '.cargo/config.toml', 'README.md',
    'tools/verify/console.cs', 'tools/renderer/avatar.wgsl', 'apps/example/scope.d.mts',
    'core/beichen_hub/sequence_protocol/general_search/PROTOCOL.md',
    'core/beichen_hub/sequence_protocol/sd_image_generation/PROTOCOL.md',
    'core/beichen_hub/multimedia_toolkit/README.md',
    'core/beichen_hub/guidance_materials/sequence.py',
    'components/system/example/COMPONENT.md', 'tools/verify/console.html',
    'tools/release/retire-builds.ps1', 'tools/verify/cleanup-isolated-test-credentials.ps1',
    'tests/fixtures/synthetic.md', 'tools/fixtures/synthetic.md',
    'tools/ai-avatar-renderer-probe/DEPENDENCY_LICENSES.md',
    'core/yichen_llm_workbench/local_deploy/THIRD_PARTY_NOTICES.md',
    'third_party/example/LICENSE.txt', 'NOTICE',
    'apps/example/README.md', 'apps/example/tests/fixtures/README.md',
    'tools/verify/formal-governance-key-reader.py',
    'assets/ai-avatar/desktop-pet/xiaochen/default/pet.json',
    'assets/ai-avatar/desktop-pet/xiaochen/default/spritesheet.webp',
    'assets/ai-avatar/desktop-pet/xiaochen/SOURCE.md',
    'apps/yichen-desktop-ui/public/desktop-pet/xiaochen/default/pet.json',
    'apps/yichen-desktop-ui/public/desktop-pet/xiaochen/default/spritesheet.webp',
    'assets/ai-avatar/desktop-pet/custom/README.md',
    'assets/ai-avatar/pixel-room/xiaochen/SOURCE.md',
    'assets/ai-avatar/desktop-pet/xiaochen/qa/other.png',
    'assets/other/qa/review.png',
    'core/security/credential.py',
    'tools/migration/other_project_tool.py',
    'apps/yichen-remote-client/src-tauri/examples/owned_joint_server_member.rs',
    'tools/sidecar/prepare-sovits-native-local.py',
    'tests/test_sovits_native_local.py',
    'tools/verify/native-session.mjs',
    'tools/verify/isolated-memory-stages-20261105.mjs',
    'tools/verify/native-background-window-20261104.mjs',
    'tools/verify/isolated-live-acceptance-20261104.mjs',
    'tools/verify/internal-release-owner-readback.mjs',
    'tools/verify/voice-live.mjs',
])
def test_actual_source_tests_locks_and_metadata_are_retained(name, tmp_path):
    create(tmp_path, name)
    report = snapshot.audit(tmp_path, [name])
    assert [row['path'] for row in report['candidates']] == [name]
    assert report['counts']['source_issues'] == 0


@pytest.mark.parametrize('name', ['../outside.py', '/core/a.py', 'core/../a.py',
    'core\\a.py', 'C:/a.py', 'core//a.py', 'core/a.py ', 'core/CON.json',
    'core/', 'apps/external/', 'core/source.py/', 'core//source.py/', 'core/../'])
def test_path_escape_and_windows_aliases_are_rejected(name, tmp_path):
    report = snapshot.audit(tmp_path, [name])
    assert report['candidates'] == []
    assert report['counts']['source_issues'] == 1
    assert report['source_issues'][0]['code'] == 'snapshot.relative_path_invalid'
    assert 'path' not in report['source_issues'][0]


@pytest.mark.parametrize('name', [
    'old-checkout/', '00_project_guidance/', '.validation/temporary/',
    'core/models/', 'tools/verify/formal-governance-key-read/',
])
def test_git_directory_entries_are_skipped_only_when_already_excluded(name, tmp_path, monkeypatch):
    monkeypatch.setattr(snapshot, 'ordinary_file', lambda _path: pytest.fail('Excluded directory was touched.'))
    report = snapshot.audit(tmp_path, [name])
    assert report['counts']['excluded_names'] == 1
    assert report['source_issues'] == []
    assert report['candidates'] == []


def test_case_alias_is_rejected_before_repeated_read(tmp_path):
    create(tmp_path, 'core/one.py')
    report = snapshot.audit(tmp_path, ['core/one.py', 'core/ONE.py'])
    assert any(row['code'] == 'snapshot.case_alias_refused' for row in report['source_issues'])
    assert len(report['candidates']) <= 1


def test_secret_findings_never_contain_original_text(tmp_path):
    token = 'ark-' + 'a9b8c7d6-' * 5
    create(tmp_path, 'core/settings.py', f'value = "{token}"\n'.encode())
    report = snapshot.audit(tmp_path, ['core/settings.py'])
    assert report['findings'] == [{'path': 'core/settings.py', 'rule': 'volcengine_style_token', 'severity': 'block', 'line': 1}]
    encoded = json.dumps(report)
    assert token not in encoded
    assert 'value =' not in encoded
    assert report['counts']['blocking_findings'] == 1
    assert report['candidates'][0]['state'] == 'review_required'


def test_credential_like_filename_is_hashed_and_never_opened(tmp_path, monkeypatch):
    token = 'sk-' + 'SyntheticNeverUpload' * 2
    monkeypatch.setattr(snapshot, 'ordinary_file', lambda _path: pytest.fail('Sensitive filename was opened.'))
    report = snapshot.audit(tmp_path, [f'core/{token}.py'])
    assert report['candidates'] == []
    assert report['source_issues'][0]['code'] == 'snapshot.sensitive_filename_refused'
    assert token not in json.dumps(report)


def test_binary_and_oversized_source_require_review_without_binary_read(tmp_path, monkeypatch):
    create(tmp_path, 'assets/logo.png', b'not a real image')
    create(tmp_path, 'core/large.py', b'0123456789')
    monkeypatch.setattr(snapshot, 'MAX_TEXT_BYTES', 9)
    original = snapshot.read_bounded

    def guarded(path, limit):
        assert path.suffix != '.png'
        assert path.name != 'large.py'
        return original(path, limit)

    monkeypatch.setattr(snapshot, 'read_bounded', guarded)
    report = snapshot.audit(tmp_path, ['assets/logo.png', 'core/large.py'])
    assert report['counts']['review_required_files'] == 2
    assert report['counts']['source_issues'] == 0
    assert all('sha256' not in row for row in report['candidates'])


METADATA_PATHS = (
    'apps/yichen-maintenance/tests/fixtures/a07/yichen-release-manifest.json',
    'apps/yichen-maintenance/tests/fixtures/a08-20261104/yichen-release-manifest.json.gz',
    'apps/yichen-maintenance/tests/fixtures/t13-20261105/yichen-release-manifest.json.gz',
    'apps/yichen-maintenance/tests/fixtures/p17-0.1.2/yichen-release-manifest.json.gz',
)
PROJECTION_PATHS = (
    'apps/yichen-maintenance/src/manifest/p17_bootstrap/browser-module-v2-0.1.9-support.json.gz',
    'apps/yichen-maintenance/tests/fixtures/browser-module-predecessor-catalogs.json.gz',
    'apps/yichen-maintenance/tests/fixtures/reviewed-019-maintenance.json.gz',
    'apps/yichen-maintenance/tests/fixtures/reviewed-020-maintenance.json.gz',
    'apps/yichen-maintenance/tests/fixtures/reviewed-021-maintenance.json.gz',
    'apps/yichen-maintenance/tests/fixtures/reviewed-022-maintenance.json.gz',
)


def metadata_document():
    return {'schema_version': 2, 'program_files': [
        {'path': 'yichen.exe', 'size_bytes': 1, 'sha256': 'a' * 64},
    ]}


def synthetic_metadata(tmp_path, monkeypatch, name=METADATA_PATHS[0], *, raw=None, physical=None, expected_raw=None):
    raw = json.dumps(metadata_document()).encode() if raw is None else raw
    encoding = 'gzip' if name.endswith('.gz') else 'json'
    physical = (gzip.compress(raw, mtime=0) if encoding == 'gzip' else raw) if physical is None else physical
    expected_raw = raw if expected_raw is None else expected_raw
    expected = {'encoding': encoding, 'size_bytes': len(physical), 'json_size_bytes': len(expected_raw),
        'json_sha256': hashlib.sha256(expected_raw).hexdigest()}
    monkeypatch.setattr(snapshot, 'SEALED_METADATA_FIXTURES', {name: expected})
    path = create(tmp_path, name, physical)
    return path, raw, physical, expected


def test_metadata_exception_list_is_only_the_reviewed_identities():
    assert set(snapshot.SEALED_METADATA_FIXTURES) == set(METADATA_PATHS + PROJECTION_PATHS)
    assert [(row['size_bytes'], row['json_size_bytes'], row['json_sha256'])
        for row in (snapshot.SEALED_METADATA_FIXTURES[name] for name in METADATA_PATHS)] == [
        (10_271_992, 10_271_992, '12fba956c40534cbd0499a8e787952cb6f9b3e7cff74d9062e721b656fe86737'),
        (3_554_984, 19_529_882, '3d7a708d712a43f8368c753188fa55ccfdf3c7c9ed44f83ef3d939c052711fea'),
        (3_592_412, 19_540_415, 'edcd04ed0b5cbcc07834a9f10eff88037301d23bcdd7ca79132c139218936f0e'),
        (2_129_235, 10_337_350, '041af031c4d3592ae7ce6cdf58b33792d07275fc4d9a8164ce35e0d8830125cf'),
    ]
    assert snapshot.MAX_TEXT_BYTES == 8 * 1024 * 1024
    assert '.gz' in snapshot.FORBIDDEN_SUFFIXES


@pytest.mark.parametrize('name', PROJECTION_PATHS)
def test_checked_in_maintenance_projection_is_audited_as_metadata(name):
    report = snapshot.audit(REPO, [name])
    assert report['source_issues'] == report['manual_review'] == []
    row, = report['candidates']
    assert row['path'] == name and row['sealed_metadata']['program_file_count'] == 0


@pytest.mark.parametrize('name', METADATA_PATHS)
def test_exact_metadata_fixture_is_checked_and_kept_without_rewriting_bytes(tmp_path, monkeypatch, name):
    path, raw, physical, expected = synthetic_metadata(tmp_path, monkeypatch, name)
    monkeypatch.setattr(snapshot, 'MAX_TEXT_BYTES', 9)
    report = snapshot.audit(tmp_path, [name])
    assert report['source_issues'] == []
    assert report['manual_review'] == []
    assert report['counts']['sealed_metadata_fixture_candidates'] == 1
    row = report['candidates'][0]
    assert row['path'] == name and row['state'] == 'scanned_text_candidate'
    assert row['sha256'] == hashlib.sha256(physical).hexdigest()
    assert row['sealed_metadata'] == {'encoding': expected['encoding'], 'json_size_bytes': len(raw),
        'json_sha256': expected['json_sha256'], 'program_file_count': 1}
    assert path.read_bytes() == physical
    assert report['limits']['manual_binary_and_large_files_content_read'] is True
    assert report['limits']['sealed_metadata_fixture_review_attempts'] == 1
    assert report['limits']['other_binary_and_large_files_content_read'] is False
    assert report['status'] == 'review_required_not_publication_approval'


@pytest.mark.parametrize('name', [
    'apps/yichen-maintenance/tests/fixtures/unknown/yichen-release-manifest.json.gz',
    'apps/yichen-maintenance/tests/fixtures/t13-20261105/other.json.gz',
    'apps/yichen-maintenance/tests/fixtures/t13-20261105/nested/yichen-release-manifest.json.gz',
    'core/fixture.json.gz',
])
def test_metadata_exception_never_opens_other_archive_names(tmp_path, monkeypatch, name):
    monkeypatch.setattr(snapshot, 'ordinary_file', lambda _path: pytest.fail('Unapproved archive was touched.'))
    report = snapshot.audit(tmp_path, [name])
    assert report['counts']['excluded_names'] == 1
    assert report['counts']['sealed_metadata_fixture_candidates'] == 0
    assert report['source_issues'] == []


def test_metadata_exception_does_not_raise_other_json_size_limits(tmp_path, monkeypatch):
    name = 'apps/yichen-maintenance/tests/fixtures/unknown/yichen-release-manifest.json'
    create(tmp_path, name, b'1234567890')
    monkeypatch.setattr(snapshot, 'MAX_TEXT_BYTES', 9)
    monkeypatch.setattr(snapshot, 'read_bounded', lambda *_: pytest.fail('Other large JSON was opened.'))
    report = snapshot.audit(tmp_path, [name])
    assert report['counts']['review_required_files'] == 1
    assert report['manual_review'][0]['reason'] == 'text_above_bounded_scan_limit'
    assert report['limits']['manual_binary_and_large_files_content_read'] is False


@pytest.mark.parametrize('name', [METADATA_PATHS[0], METADATA_PATHS[2]])
def test_metadata_wrong_original_identity_is_not_accepted(tmp_path, monkeypatch, name):
    raw = json.dumps(metadata_document()).encode()
    changed = raw.replace(b'"size_bytes": 1', b'"size_bytes": 2')
    synthetic_metadata(tmp_path, monkeypatch, name, raw=changed, expected_raw=raw)
    report = snapshot.audit(tmp_path, [name])
    assert report['candidates'] == []
    assert report['source_issues'] == [{'path': name, 'code': 'snapshot.sealed_metadata_identity_mismatch'}]


def test_metadata_wrong_physical_size_is_rejected_before_content_read(tmp_path, monkeypatch):
    path, _, physical, _ = synthetic_metadata(tmp_path, monkeypatch)
    path.write_bytes(physical + b' ')
    monkeypatch.setattr(snapshot, 'read_bounded', lambda *_: pytest.fail('Wrong-size metadata was opened.'))
    report = snapshot.audit(tmp_path, [METADATA_PATHS[0]])
    assert report['source_issues'][0]['code'] == 'snapshot.sealed_metadata_size_mismatch'


@pytest.mark.parametrize('change', ['truncated', 'crc', 'trailing', 'second_member', 'inflated', 'filename'])
def test_metadata_gzip_is_bounded_single_member_and_has_no_optional_private_header(tmp_path, monkeypatch, change):
    raw = json.dumps(metadata_document()).encode()
    physical = gzip.compress(raw, mtime=0)
    if change == 'truncated':
        physical = physical[:-1]
    elif change == 'crc':
        physical = physical[:-8] + bytes([physical[-8] ^ 1]) + physical[-7:]
    elif change == 'trailing':
        physical += b'synthetic-private-trailing-data'
    elif change == 'second_member':
        physical += gzip.compress(b'', mtime=0)
    elif change == 'inflated':
        physical = gzip.compress(raw + b' ' * 1024, mtime=0)
    elif change == 'filename':
        target = io.BytesIO()
        with gzip.GzipFile(filename='synthetic-local-name.txt', mode='wb', fileobj=target, mtime=0) as stream:
            stream.write(raw)
        physical = target.getvalue()
    synthetic_metadata(tmp_path, monkeypatch, METADATA_PATHS[2], raw=raw, physical=physical)
    report = snapshot.audit(tmp_path, [METADATA_PATHS[2]])
    assert report['candidates'] == []
    assert report['source_issues'][0]['code'] == ('snapshot.sealed_metadata_decoded_size_mismatch'
        if change == 'inflated' else 'snapshot.sealed_metadata_compression_invalid')
    assert 'synthetic-private-trailing-data' not in json.dumps(report)
    assert 'synthetic-local-name.txt' not in json.dumps(report)


@pytest.mark.parametrize('change', [
    'duplicate_key', 'not_json', 'invalid_utf8', 'nan', 'deep', 'empty_files',
    'file_fields', 'path_escape', 'case_alias', 'boolean_size', 'secret_field', 'absolute_value',
])
def test_metadata_structure_or_private_shapes_remain_rejected_after_identity_match(tmp_path, monkeypatch, change):
    document = metadata_document()
    expected = 'snapshot.sealed_metadata_structure_invalid'
    if change == 'duplicate_key':
        raw = json.dumps(document).replace('"schema_version": 2', '"schema_version": 2, "schema_version": 2').encode()
        expected = 'snapshot.sealed_metadata_duplicate_key'
    elif change in {'not_json', 'invalid_utf8'}:
        raw = b'not json' if change == 'not_json' else b'\xff'
        expected = 'snapshot.sealed_metadata_json_invalid'
    else:
        if change == 'nan':
            document['synthetic'] = float('nan')
            expected = 'snapshot.sealed_metadata_json_invalid'
        elif change == 'deep':
            nested = 0
            for _ in range(66):
                nested = [nested]
            document['synthetic'] = nested
            expected = 'snapshot.sealed_metadata_structure_limit'
        elif change == 'empty_files':
            document['program_files'] = []
        elif change == 'file_fields':
            document['program_files'][0]['extra'] = 'unreviewed'
        elif change == 'path_escape':
            document['program_files'][0]['path'] = '../outside.exe'
            expected = 'snapshot.relative_path_invalid'
        elif change == 'case_alias':
            document['program_files'].append({**document['program_files'][0], 'path': 'YICHEN.EXE'})
            expected = 'snapshot.sealed_metadata_case_alias'
        elif change == 'boolean_size':
            document['program_files'][0]['size_bytes'] = True
        elif change == 'secret_field':
            document['password'] = 'synthetic'
            expected = 'snapshot.sealed_metadata_sensitive_shape'
        elif change == 'absolute_value':
            document['synthetic'] = 'D:/local-material'
            expected = 'snapshot.sealed_metadata_absolute_path'
        raw = json.dumps(document).encode()
    synthetic_metadata(tmp_path, monkeypatch, raw=raw)
    report = snapshot.audit(tmp_path, [METADATA_PATHS[0]])
    assert report['candidates'] == []
    assert report['source_issues'] == [{'path': METADATA_PATHS[0], 'code': expected}]
    assert 'D:/local-material' not in json.dumps(report)


def test_metadata_still_applies_existing_secret_rules_without_emitting_values(tmp_path, monkeypatch):
    token = 'sk-' + 'SyntheticMarker' * 2
    document = {**metadata_document(), 'synthetic': token}
    synthetic_metadata(tmp_path, monkeypatch, raw=json.dumps(document).encode())
    report = snapshot.audit(tmp_path, [METADATA_PATHS[0]])
    assert report['source_issues'] == []
    assert report['counts']['blocking_findings'] == 1
    assert report['candidates'][0]['state'] == 'review_required'
    assert report['findings'] == [{'path': METADATA_PATHS[0], 'rule': 'openai_style_token', 'severity': 'block', 'line': 1}]
    assert token not in json.dumps(report)


def test_metadata_changed_during_read_is_not_registered(tmp_path, monkeypatch):
    path, _, _, _ = synthetic_metadata(tmp_path, monkeypatch)
    original = snapshot.read_bounded

    def changed(current, limit):
        raw = original(current, limit)
        path.write_bytes(raw + b'changed')
        return raw

    monkeypatch.setattr(snapshot, 'read_bounded', changed)
    report = snapshot.audit(tmp_path, [METADATA_PATHS[0]])
    assert report['candidates'] == []
    assert report['source_issues'][0]['code'] == 'snapshot.input_changed_during_audit'


def test_source_boundary_reports_exclusion_without_publication_or_export(tmp_path):
    names = ['00_project_guidance/guide.md', 'AGENTS.md',
        'tools/verify/retire-live-keys.ps1', 'android/app/build.gradle.kts',
        'core/beichen_hub/sequence_protocol/general_search/PROTOCOL.md', 'LICENSE']
    for name in names[-2:]:
        create(tmp_path, name)
    report = snapshot.audit(tmp_path, names)
    assert report['excluded_categories'] == {
        'engineering_or_agent_material': 2,
        'machine_local_retirement_material': 1,
        'separate_android_repository': 1,
    }
    assert {row['path'] for row in report['candidates']} == set(names[-2:])
    assert report['status'] == 'review_required_not_publication_approval'
    assert report['limits']['excluded_content_read'] is False
    assert report['limits']['copied_source'] is False
    assert report['limits']['git_modified'] is False
    assert report['limits']['network_accessed'] is False
    assert report['limits']['upload_authorized_by_report'] is False


def test_modified_input_is_not_accepted_as_scanned(tmp_path, monkeypatch):
    path = create(tmp_path, 'core/source.py')
    original = snapshot.read_bounded

    def changed(current, limit):
        value = original(current, limit)
        path.write_bytes(value + b'changed\n')
        return value

    monkeypatch.setattr(snapshot, 'read_bounded', changed)
    report = snapshot.audit(tmp_path, ['core/source.py'])
    assert report['candidates'] == []
    assert report['source_issues'] == [{'path': 'core/source.py', 'code': 'snapshot.source_read_failed_or_changed'}]


def test_reparse_attribute_is_rejected_before_open(tmp_path, monkeypatch):
    path = create(tmp_path, 'core/source.py')
    original = Path.lstat

    def fake_reparse(current, *args, **kwargs):
        info = original(current, *args, **kwargs)
        if current == path:
            return SimpleNamespace(st_mode=info.st_mode, st_file_attributes=0x400)
        return info

    monkeypatch.setattr(Path, 'lstat', fake_reparse)
    monkeypatch.setattr(snapshot, 'read_bounded', lambda *_: pytest.fail('Reparse file was opened.'))
    report = snapshot.audit(tmp_path, ['core/source.py'])
    assert report['candidates'] == []
    assert report['counts']['source_issues'] == 1


def test_missing_listed_file_is_explicit_issue(tmp_path):
    report = snapshot.audit(tmp_path, ['core/deleted.py'])
    assert report['source_issues'] == [{'path': 'core/deleted.py', 'code': 'snapshot.listed_source_missing'}]


def test_only_git_known_deletion_is_excluded_while_unexpected_missing_stays_an_issue(tmp_path):
    report = snapshot.audit(tmp_path, ['core/deleted.py', 'core/disappeared.py'],
        git_deleted_names=['core/deleted.py'])
    assert report['excluded_categories'] == {'git_worktree_deleted': 1}
    assert report['source_issues'] == [{'path': 'core/disappeared.py', 'code': 'snapshot.listed_source_missing'}]
    assert report['candidates'] == []


def test_git_known_deletion_restored_before_audit_is_read_normally(tmp_path):
    name = 'core/restored.py'
    create(tmp_path, name)
    report = snapshot.audit(tmp_path, [name], git_deleted_names=[name])
    assert report['counts']['excluded_names'] == 0
    assert [row['path'] for row in report['candidates']] == [name]
    assert report['candidates'][0]['state'] == 'scanned_text_candidate'
    assert report['source_issues'] == []


def test_git_known_deletion_replaced_by_directory_is_not_silently_skipped(tmp_path):
    name = 'core/replaced.py'
    (tmp_path / name).mkdir(parents=True)
    report = snapshot.audit(tmp_path, [name], git_deleted_names=[name])
    assert report['counts']['excluded_names'] == 0
    assert report['source_issues'] == [{'path': name, 'code': 'snapshot.source_not_ordinary_or_unreadable'}]


def test_normal_audit_reads_git_deletion_metadata_without_touching_git_or_contents(tmp_path, monkeypatch):
    name = 'core/source.py'
    create(tmp_path, name)
    calls = []

    def git_names(command, **options):
        calls.append(command)
        assert command[:6] == ['git', '-c', 'core.fsmonitor=false', '-C', str(tmp_path), 'ls-files']
        assert command[-1] == '-z'
        assert options == {'capture_output': True, 'check': False}
        if '--deleted' in command:
            return SimpleNamespace(returncode=0, stdout=b'core/deleted.py\0', stderr=b'bounded warning')
        assert command[6:-1] == ['--cached', '--others', '--exclude-standard']
        return SimpleNamespace(returncode=0, stdout=b'core/source.py\0core/deleted.py\0old-checkout/\0', stderr=b'')

    monkeypatch.setattr(snapshot.subprocess, 'run', git_names)
    report = snapshot.write_audit(tmp_path, tmp_path / '.validation/git-metadata')
    assert len(calls) == 2
    assert calls[1][6:-1] == ['--deleted']
    assert [row['path'] for row in report['candidates']] == [name]
    assert report['excluded_categories'] == {'git_worktree_deleted': 1, 'outside_explicit_source_roots': 1}
    assert report['source_issues'] == []
    assert report['enumeration_warning_present'] is True
    assert 'bounded warning' not in json.dumps(report)


def test_failed_git_deletion_enumeration_does_not_silently_accept_missing_sources(tmp_path, monkeypatch):
    def git_names(command, **_options):
        return SimpleNamespace(returncode=1 if '--deleted' in command else 0,
            stdout=b'' if '--deleted' in command else b'core/missing.py\0', stderr=b'')

    monkeypatch.setattr(snapshot.subprocess, 'run', git_names)
    monkeypatch.setattr(snapshot, 'ordinary_file', lambda _path: pytest.fail('Source audit must not start.'))
    output = tmp_path / '.validation/metadata-failed'
    with pytest.raises(snapshot.SnapshotError, match='git_filename_enumeration_failed'):
        snapshot.write_audit(tmp_path, output)
    assert (output / 'claim.json').is_file()
    assert not (output / 'manifest.json').exists()


def test_audit_output_is_create_only_does_not_copy_sources_or_git(tmp_path):
    create(tmp_path, 'core/source.py')
    output = tmp_path / '.validation/review-a01'
    report = snapshot.write_audit(tmp_path, output, names=['core/source.py'])
    assert {path.name for path in output.iterdir()} == {'claim.json', 'manifest.json'}
    assert not (output / '.git').exists()
    assert report['limits']['copied_source'] is False
    before = (output / 'manifest.json').read_bytes()
    with pytest.raises(snapshot.SnapshotError, match='audit_output_already_exists'):
        snapshot.write_audit(tmp_path, output, names=['core/source.py'])
    assert (output / 'manifest.json').read_bytes() == before


def test_report_output_must_stay_in_new_validation_subdirectory(tmp_path):
    for output in [tmp_path, tmp_path / '.validation', tmp_path / 'core/report', tmp_path.parent / 'outside']:
        with pytest.raises(snapshot.SnapshotError):
            snapshot.write_audit(tmp_path, output, names=[])


def test_new_tool_and_tests_do_not_change_frozen_release_inputs():
    assert not snapshot.source_policy.selected('tools/release/prepare-private-source-snapshot.py')
    assert not snapshot.source_policy.selected('tests/release/test_private_source_snapshot.py')


def test_streaming_matches_across_chunks_and_utf8_without_exposing_values(tmp_path):
    token = 'sk-' + 'SyntheticMarker' * 2
    lines = ['\u4e2d\u6587', f'"api_key": "{token}"',
        '"url": "https://' + 'synthetic:dummy@example.invalid/"',
        '"key": "-----BEGIN ' + 'PRIVATE KEY-----"',
        '"image": "data:image/png;base64,' + 'A' * 300 + '"']
    path = create(tmp_path, 'core/selected.txt', ('\n'.join(lines)).encode('utf-8'))
    report = snapshot.stream_rule_review(path, chunk_bytes=7, overlap_chars=1024)
    assert report['defined_rules_complete'] is True
    actual = {(row['rule'], row['line']) for row in report['findings']}
    assert {('openai_style_token', 2), ('credential_literal', 2), ('url_userinfo', 3),
        ('private_key_header', 4), ('embedded_media', 5)} <= actual
    assert token not in json.dumps(report)
    assert 'synthetic:dummy' not in json.dumps(report)
    assert report['bytes_read'] == path.stat().st_size


def test_streaming_multiline_credential_separator_is_not_lost(tmp_path):
    path = create(tmp_path, 'core/selected.txt', ('"api_key":\n\n"' + 'SyntheticValue' * 2 + '"').encode())
    report = snapshot.stream_rule_review(path, chunk_bytes=9, overlap_chars=1024)
    assert report['defined_rules_complete'] is True
    assert report['findings'] == [{'rule': 'credential_literal', 'severity': 'review', 'line': 1}]


def test_streaming_long_logical_line_remains_unresolved(tmp_path):
    path = create(tmp_path, 'core/selected.txt', b'A' * 1000)
    report = snapshot.stream_rule_review(path, chunk_bytes=13, overlap_chars=1024)
    assert report['defined_rules_complete'] is False
    assert 'logical_line_exceeds_proven_match_overlap' in report['review_limits']


def test_streaming_long_cross_line_whitespace_remains_unresolved(tmp_path):
    path = create(tmp_path, 'core/selected.txt', ('"api_key":' + '\n' * 500 + '"synthetic-value"').encode())
    report = snapshot.stream_rule_review(path, chunk_bytes=23, overlap_chars=1024)
    assert report['defined_rules_complete'] is False
    assert 'whitespace_run_exceeds_proven_match_overlap' in report['review_limits']


def test_streaming_changed_input_is_refused(tmp_path, monkeypatch):
    path = create(tmp_path, 'core/selected.txt')
    original = snapshot.ordinary_file
    calls = 0

    def changed(current):
        nonlocal calls
        calls += 1
        if calls == 2:
            path.write_bytes(b'changed input\n')
        return original(current)

    monkeypatch.setattr(snapshot, 'ordinary_file', changed)
    with pytest.raises(snapshot.SnapshotError, match='input_changed_during_stream_review'):
        snapshot.stream_rule_review(path)


def test_streaming_invalid_utf8_is_refused_without_raw_exception_bytes(tmp_path):
    path = create(tmp_path, 'core/selected.txt', b'utf8 fixture\xff')
    with pytest.raises(snapshot.SnapshotError, match='stream_utf8_decode_failed') as caught:
        snapshot.stream_rule_review(path, chunk_bytes=3)
    assert str(caught.value) == 'snapshot.stream_utf8_decode_failed'


def test_streaming_match_details_are_bounded_and_duplicate_windows_do_not_duplicate_findings(tmp_path):
    token = 'sk-' + 'SyntheticMarker' * 2
    path = create(tmp_path, 'core/selected.txt', ('\n'.join([token] * 80)).encode())
    report = snapshot.stream_rule_review(path, chunk_bytes=13, overlap_chars=1024)
    assert report['defined_rules_complete'] is True
    assert report['match_details_truncated'] is True
    assert len(report['findings']) == snapshot.MAX_FINDINGS_PER_RULE + 1
    assert [row['line'] for row in report['findings'][:-1]] == list(range(1, snapshot.MAX_FINDINGS_PER_RULE + 1))
    assert token not in json.dumps(report)


@pytest.mark.parametrize('options', [
    {'chunk_bytes': 0}, {'chunk_bytes': 65537}, {'overlap_chars': 1023}, {'overlap_chars': 262145},
])
def test_streaming_bounds_are_validated(tmp_path, options):
    path = create(tmp_path, 'core/selected.txt')
    with pytest.raises(snapshot.SnapshotError, match='stream_bounds_invalid'):
        snapshot.stream_rule_review(path, **options)
