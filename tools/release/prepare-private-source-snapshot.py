"""Audit source filenames, or copy one explicitly reviewed snapshot; never commit or upload."""
from __future__ import annotations

import argparse
import codecs
from collections import Counter
import hashlib
import importlib.util
import json
import os
from pathlib import Path, PurePosixPath
import re
import stat
import subprocess
import zlib


_spec = importlib.util.spec_from_file_location(
    '_private_snapshot_source_policy', Path(__file__).with_name('release_source_inputs.py'))
source_policy = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(source_policy)
ROOT = Path(__file__).resolve().parents[2]
SOURCE_ROOTS = frozenset({
    'apps', 'crates', 'core', 'components', 'tool_packages', 'architecture',
    'assets', 'browser-extension', 'tools', 'tests',
})
ROOT_FILES = frozenset({
    'README.md', 'LICENSE', 'LICENSE.md', 'LICENSE.txt', 'NOTICE',
    '.gitignore', '.gitattributes', '.node-version', '.cargo/config.toml',
    'Cargo.toml', 'Cargo.lock', 'package.json', 'package-lock.json', 'pyproject.toml',
    'rust-toolchain.toml', 'biome.json',
    'runtime/media/manifest.json',
})
TEXT_SUFFIXES = frozenset({
    '.py', '.rs', '.ts', '.tsx', '.mts', '.cts', '.js', '.jsx', '.mjs', '.cjs', '.json',
    '.toml', '.yaml', '.yml', '.md', '.txt', '.css', '.scss', '.html', '.svg',
    '.sql', '.proto', '.graphql', '.ps1', '.psm1', '.psd1', '.nsi', '.nsh',
    '.sh', '.bat', '.cmd', '.spec', '.cfg', '.conf', '.ini', '.lock', '.xml',
    '.kt', '.kts', '.java', '.properties', '.c', '.cpp', '.h', '.hpp', '.cmake',
    '.rc', '.def', '.in', '.cs', '.wgsl', '.glsl', '.frag', '.vert',
})
BINARY_RESOURCE_SUFFIXES = frozenset({
    '.png', '.jpg', '.jpeg', '.webp', '.gif', '.ico', '.icns', '.bmp',
    '.ttf', '.otf', '.woff', '.woff2', '.wav', '.mp3', '.mp4', '.webm', '.pdf',
    '.vrm', '.glb', '.gltf', '.fbx', '.blend',
})
FORBIDDEN_SUFFIXES = frozenset({
    '.exe', '.dll', '.pyd', '.so', '.dylib', '.a', '.lib', '.obj', '.o',
    '.class', '.jar', '.msi', '.cab', '.whl', '.zip', '.7z', '.rar', '.tar', '.gz',
    '.gguf', '.onnx', '.bin', '.safetensors', '.ckpt', '.pth', '.pt', '.pkl',
    '.pickle', '.npy', '.npz', '.sqlite', '.sqlite3', '.db', '.log', '.pyc', '.pyo',
    '.pem', '.key', '.pfx', '.p12', '.yid', '.pid', '.jks', '.keystore',
})
FORBIDDEN_PARTS = frozenset({
    'data', 'resource-data', 'runtime_state', 'runtime_traces', 'logs', 'backups',
    'uploads', 'private', 'credentials', 'secrets', 'models', 'node_modules',
    'target', 'dist', 'build', 'vendor', 'wheels', '__pycache__', '.git',
    '.validation', '.pytest_cache', '.ruff_cache', '.mypy_cache', '.cache',
    '.gradle', '.kotlin', 'evidence', 'captures', 'screenshots', 'test_output',
    'test_programs', 'channel-settings-backup', 'gen',
})
LOCAL_ONLY_FILES = frozenset({
    'tools/verify/retire-test-keys.ps1', 'tools/verify/retire-test-keys.test.ps1',
    'tools/verify/retire-old-keys.ps1', 'tools/verify/retire-old-keys.test.ps1',
    'tools/verify/retire-live-keys.ps1', 'tools/verify/retire-live-keys.test.ps1',
    'tools/verify/credential-retirement-batch-once.ps1',
    'tools/verify/credential-retirement-batch-native.cs',
})
LOCAL_DIAGNOSTIC_FILES = frozenset({
    'tools/verify/formal-governance-keys-read.ps1',
    'tools/verify/formal-governance-keys-read.test.ps1',
    'tools/verify/credential-project-readback-c9.ps1',
    'tools/verify/credential-project-readback-c9.test.ps1',
    'tools/verify/credential-desktop-broker.cs',
    'tools/verify/credential-desktop-once.ps1',
    'tools/verify/credential-desktop-causal-once.ps1',
    'tools/verify/credential-matched-pair-once.ps1',
    'tools/verify/credential-neutral-pair-once.ps1',
    'tools/verify/credential-project-inventory-c3.ps1',
    'tools/verify/credential-project-inventory-once.ps1',
    'tools/verify/credential-rust-recheck-once.ps1',
    'tools/verify/credential-neutral-pair-sequence.test.ps1',
    'tools/verify/credential-project-inventory-c3.test.ps1',
})
LOCAL_DIAGNOSTIC_TREES = ('tools/verify/formal-governance-key-read',)
ENGINEERING_FILES = frozenset({
    'apps/yichen-desktop-ui/tests/notebook-office/readme.md',
})
LOCAL_ENGINEERING_FILES = frozenset({
    'tools/migration/import-xingshi-history.ps1',
    'tools/migration/import-xingshi-history.py',
    'tools/migration/import-xingshi-history.test.ps1',
    'tools/migration/xingshi_history_import.py',
    'tools/migration/test_xingshi_history_import.py',
    'tools/migration/xingshi-pg-runtime.ps1',
    'tools/migration/xingshi-history-import-helper/cargo.toml',
    'tools/migration/xingshi-history-import-helper/cargo.lock',
    'tools/migration/xingshi-history-import-helper/src/main.rs',
    'tools/migration/readme.md',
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
})
ENGINEERING_QA_FILES = frozenset({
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
})
SEALED_METADATA_FIXTURES = {
    'apps/yichen-maintenance/tests/fixtures/a07/yichen-release-manifest.json': {
        'encoding': 'json', 'size_bytes': 10_271_992, 'json_size_bytes': 10_271_992,
        'json_sha256': '12fba956c40534cbd0499a8e787952cb6f9b3e7cff74d9062e721b656fe86737',
    },
    'apps/yichen-maintenance/tests/fixtures/a08-20261104/yichen-release-manifest.json.gz': {
        'encoding': 'gzip', 'size_bytes': 3_554_984, 'json_size_bytes': 19_529_882,
        'json_sha256': '3d7a708d712a43f8368c753188fa55ccfdf3c7c9ed44f83ef3d939c052711fea',
    },
    'apps/yichen-maintenance/tests/fixtures/t13-20261105/yichen-release-manifest.json.gz': {
        'encoding': 'gzip', 'size_bytes': 3_592_412, 'json_size_bytes': 19_540_415,
        'json_sha256': 'edcd04ed0b5cbcc07834a9f10eff88037301d23bcdd7ca79132c139218936f0e',
    },
}
AGENT_DOCUMENT_NAMES = frozenset({'agents.md', 'agents.override.md'})
ENGINEERING_DOCUMENT = re.compile(r'(?i)(?:^|[_-])(?:report(?:[_-]\d+)?|validation_packet)\.md\Z')
TEMP_PREFIXES = (
    '.tmp', 'tmp-', 'interop-test-', '.g1', '.codex', '.pytest-', '.test-',
    '.yichen-', 'yichen-copy-security-', 'yichen-full-rollback-', 'yichen-security-stop-',
)
DEVICE = re.compile(r'(?i)(?:con|prn|aux|nul|com[1-9]|lpt[1-9])(?:\..*)?\Z')
MAX_TEXT_BYTES = 8 * 1024 * 1024
MAX_EXPORT_FILE_BYTES = 16 * 1024 * 1024
MAX_FINDINGS_PER_RULE = 32
RULES = (
    ('private_key_header', 'block', re.compile(r'-----BEGIN (?:RSA |EC |OPENSSH |ENCRYPTED )?PRIVATE KEY-----')),
    ('openai_style_token', 'block', re.compile(r'(?i)\bsk-[A-Za-z0-9_-]{16,}\b')),
    ('volcengine_style_token', 'block', re.compile(r'(?i)\bark-[A-Za-z0-9_-]{20,}\b')),
    ('github_token', 'block', re.compile(r'\b(?:gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,})\b')),
    ('slack_token', 'block', re.compile(r'\bxox[baprs]-[A-Za-z0-9-]{10,}\b')),
    ('aws_access_key_id', 'block', re.compile(r'\b(?:AKIA|ASIA)[A-Z0-9]{16}\b')),
    ('credential_literal', 'review', re.compile(
        r'''(?i)["']?(?:api[_-]?key|access[_-]?token|refresh[_-]?token|client[_-]?secret|password|passphrase)["']?\s*[:=]\s*["'][^\r\n"']{12,}["']''')),
    ('url_userinfo', 'review', re.compile(r'https?://[^/\s:@]+:[^/\s@]+@')),
    ('machine_local_path', 'review', re.compile(r'(?i)\b[A-Z]:[\\/](?:Users|database|yichen)(?:[\\/]|\b)')),
    ('embedded_media', 'review', re.compile(r'data:(?:image|audio|video)/[^;\s]+;base64,[A-Za-z0-9+/]{256,}')),
)


class SnapshotError(ValueError):
    pass


def require(value, code):
    if not value:
        raise SnapshotError(code)


def relative_parts(name):
    require(isinstance(name, str) and name and '\\' not in name and ':' not in name
            and not any(ord(char) < 32 for char in name), 'snapshot.relative_path_invalid')
    path = PurePosixPath(name)
    parts = name.split('/')
    require(not path.is_absolute() and all(part and part not in {'.', '..'}
            and part == part.rstrip(' .') and not DEVICE.fullmatch(part) for part in parts),
            'snapshot.relative_path_invalid')
    require(not any(severity == 'block' and pattern.search(name) for _, severity, pattern in RULES),
            'snapshot.sensitive_filename_refused')
    return parts


def classify(name):
    parts = relative_parts(name)
    lower = [part.casefold() for part in parts]
    lower_name = '/'.join(lower)
    if lower[0] == 'android':
        return 'excluded', 'separate_android_repository'
    if (lower[0] == '00_project_guidance' or '.agents' in lower
            or lower[-1] in AGENT_DOCUMENT_NAMES
            or lower[:2] == ['tools', 'build-progress-plugin']):
        return 'excluded', 'engineering_or_agent_material'
    if lower_name in LOCAL_ONLY_FILES:
        return 'excluded', 'machine_local_retirement_material'
    if (lower_name in LOCAL_DIAGNOSTIC_FILES
            or any(lower_name == tree or lower_name.startswith(tree + '/') for tree in LOCAL_DIAGNOSTIC_TREES)):
        return 'excluded', 'machine_local_credential_diagnostic'
    if lower_name in ENGINEERING_FILES:
        return 'excluded', 'engineering_document'
    if lower_name in LOCAL_ENGINEERING_FILES:
        return 'excluded', 'machine_local_engineering_material'
    if lower_name in ENGINEERING_QA_FILES:
        return 'excluded', 'engineering_qa_material'
    if lower_name == 'core/llm_core/local_deploy/models/third_party_notices.md':
        return 'text', 'required_model_legal_notice'
    if any(part in FORBIDDEN_PARTS or part.startswith(TEMP_PREFIXES) for part in lower):
        return 'excluded', 'private_runtime_or_temporary_tree'
    if any(part.startswith('.env') for part in lower):
        return 'excluded', 'environment_or_credential_file'
    if name in SEALED_METADATA_FIXTURES:
        return 'manual', 'sealed_metadata_fixture_requires_identity_review'
    suffix = PurePosixPath(name).suffix.casefold()
    if suffix in FORBIDDEN_SUFFIXES:
        return 'excluded', 'compiled_archive_model_or_private_file'
    legal_document = lower[-1].startswith(('license', 'notice', 'copying')) or lower[-1] in {
        'third_party_notices.md', 'dependency_licenses.md'}
    if suffix == '.md' and not legal_document and (
            (lower[0] in {'tools', 'tests'} and 'fixtures' not in lower)
            or lower[-1] in {'validation.md', 'local_verification.md'}
            or ENGINEERING_DOCUMENT.search(lower[-1])):
        return 'excluded', 'engineering_document'
    metadata = parts[0] == 'third_party' and (suffix in {'.json', '.md', '.txt', '.toml', '.yaml', '.yml'}
        or parts[-1].upper().startswith(('LICENSE', 'NOTICE', 'COPYING')))
    public_document = lower[:2] == ['docs', 'public'] and suffix == '.md'
    if name not in ROOT_FILES and parts[0] not in SOURCE_ROOTS and parts[0] != '.github' and not metadata and not public_document:
        return 'excluded', 'outside_explicit_source_roots'
    if name in ROOT_FILES or suffix in TEXT_SUFFIXES or parts[-1] in {
        'gradlew', 'CMakeLists.txt', 'Makefile', 'Dockerfile', '.gitignore', '.gitattributes'}:
        return 'text', 'source_text'
    if suffix in BINARY_RESOURCE_SUFFIXES:
        return 'manual', 'binary_resource_requires_content_and_license_review'
    return 'manual', 'unclassified_source_file_requires_review'


def enumerate_names(root, *, deleted=False):
    selection = ['--deleted'] if deleted else ['--cached', '--others', '--exclude-standard']
    result = subprocess.run(['git', '-c', 'core.fsmonitor=false', '-C', str(root),
        'ls-files', *selection, '-z'], capture_output=True, check=False)
    require(result.returncode == 0, 'snapshot.git_filename_enumeration_failed')
    try:
        names = sorted(set(name.decode('utf-8') for name in result.stdout.split(b'\0') if name))
    except UnicodeDecodeError:
        raise SnapshotError('snapshot.git_filename_encoding_invalid') from None
    return names, bool(result.stderr)


def file_identity(info):
    return (info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns, info.st_nlink)


def ordinary_file(path):
    source_policy.plain(path)
    info = path.lstat()
    require(stat.S_ISREG(info.st_mode) and info.st_nlink == 1
            and not getattr(info, 'st_file_attributes', 0) & 0x400, 'snapshot.ordinary_file_required')
    return info


def read_bounded(path, limit):
    with path.open('rb') as stream:
        value = stream.read(limit + 1)
    require(len(value) <= limit, 'snapshot.text_grew_beyond_limit')
    return value


def inspect_text(path, before):
    raw = read_bounded(path, MAX_TEXT_BYTES)
    after = ordinary_file(path)
    require(file_identity(before) == file_identity(after), 'snapshot.input_changed_during_audit')
    try:
        text = raw.decode('utf-8-sig')
    except UnicodeDecodeError:
        return {'sha256': hashlib.sha256(raw).hexdigest()}, [], ['non_utf8_source_requires_review']
    return {'sha256': hashlib.sha256(raw).hexdigest()}, defined_rule_findings(text), []


def defined_rule_findings(text):
    findings = []
    for rule, severity, pattern in RULES:
        for index, match in enumerate(pattern.finditer(text)):
            if index == MAX_FINDINGS_PER_RULE:
                findings.append({'rule': rule, 'severity': severity, 'line': None, 'additional_matches_omitted': True})
                break
            findings.append({'rule': rule, 'severity': severity, 'line': text.count('\n', 0, match.start()) + 1})
    return findings


def inspect_sealed_metadata(path, before, expected):
    require(expected['encoding'] in {'json', 'gzip'}, 'snapshot.sealed_metadata_encoding_invalid')
    require(before.st_size == expected['size_bytes'], 'snapshot.sealed_metadata_size_mismatch')
    physical = read_bounded(path, expected['size_bytes'])
    physical_sha256 = hashlib.sha256(physical).hexdigest()
    require(file_identity(before) == file_identity(ordinary_file(path)), 'snapshot.input_changed_during_audit')
    raw = physical
    if expected['encoding'] == 'gzip':
        require(physical[:4] == b'\x1f\x8b\x08\x00', 'snapshot.sealed_metadata_compression_invalid')
        try:
            decoder = zlib.decompressobj(16 + zlib.MAX_WBITS)
            raw = decoder.decompress(physical, expected['json_size_bytes'] + 1)
        except zlib.error:
            raise SnapshotError('snapshot.sealed_metadata_compression_invalid') from None
        require(len(raw) <= expected['json_size_bytes'], 'snapshot.sealed_metadata_decoded_size_mismatch')
        require(decoder.eof and not decoder.unconsumed_tail and not decoder.unused_data,
                'snapshot.sealed_metadata_compression_invalid')
    require(len(raw) == expected['json_size_bytes'], 'snapshot.sealed_metadata_decoded_size_mismatch')
    raw_sha256 = physical_sha256 if raw is physical else hashlib.sha256(raw).hexdigest()
    require(raw_sha256 == expected['json_sha256'], 'snapshot.sealed_metadata_identity_mismatch')

    def pairs(items):
        result = {}
        for key, value in items:
            require(key not in result, 'snapshot.sealed_metadata_duplicate_key')
            result[key] = value
        return result

    def reject_constant(_value):
        raise SnapshotError('snapshot.sealed_metadata_json_invalid')

    try:
        text = raw.decode('utf-8-sig')
        document = json.loads(text, object_pairs_hook=pairs, parse_constant=reject_constant)
    except (UnicodeError, json.JSONDecodeError, RecursionError):
        raise SnapshotError('snapshot.sealed_metadata_json_invalid') from None
    require(isinstance(document, dict), 'snapshot.sealed_metadata_structure_invalid')
    files = document.get('program_files')
    require(isinstance(files, list) and 0 < len(files) <= 250_000, 'snapshot.sealed_metadata_structure_invalid')
    seen = set()
    for entry in files:
        require(isinstance(entry, dict) and set(entry) == {'path', 'size_bytes', 'sha256'}
                and isinstance(entry['path'], str) and type(entry['size_bytes']) is int and entry['size_bytes'] >= 0
                and isinstance(entry['sha256'], str) and re.fullmatch(r'[a-f0-9]{64}', entry['sha256']),
                'snapshot.sealed_metadata_structure_invalid')
        relative_parts(entry['path'])
        key = entry['path'].casefold()
        require(key not in seen, 'snapshot.sealed_metadata_case_alias')
        seen.add(key)
    secret_keys = {'api_key', 'apikey', 'access_token', 'refresh_token', 'client_secret',
                   'password', 'passphrase', 'authorization', 'private_key'}
    stack, nodes = [(document, 0)], 0
    while stack:
        value, depth = stack.pop()
        nodes += 1
        require(depth <= 64 and nodes <= 1_000_000, 'snapshot.sealed_metadata_structure_limit')
        if isinstance(value, dict):
            for key, child in value.items():
                require(key.casefold() not in secret_keys, 'snapshot.sealed_metadata_sensitive_shape')
                stack.extend(((key, depth + 1), (child, depth + 1)))
        elif isinstance(value, list):
            stack.extend((child, depth + 1) for child in value)
        elif isinstance(value, str):
            require(not re.match(r'^(?:[A-Za-z]:[\\/]|\\\\|/)', value), 'snapshot.sealed_metadata_absolute_path')
    identity = {'sha256': physical_sha256, 'sealed_metadata': {
        'encoding': expected['encoding'], 'json_size_bytes': len(raw), 'json_sha256': raw_sha256,
        'program_file_count': len(files),
    }}
    return identity, defined_rule_findings(text), []


def stream_rule_review(path, *, chunk_bytes=65536, overlap_chars=65536):
    """Review one explicitly selected UTF-8 file, without emitting matched bytes."""
    require(1 <= chunk_bytes <= 65536 and 1024 <= overlap_chars <= 262144,
            'snapshot.stream_bounds_invalid')
    path = Path(path)
    before = ordinary_file(path)
    decoder = codecs.getincrementaldecoder('utf-8-sig')()
    digest = hashlib.sha256()
    seen, saturated, limits = set(), set(), set()
    counts = Counter()
    findings = []
    carry, processed_chars, processed_newlines = '', 0, 0
    line_tail, whitespace_tail, longest_line, longest_whitespace = 0, 0, 0, 0
    byte_count = 0
    # Longer records stay unresolved; splitting them must never create a clean verdict.
    record_limit = overlap_chars // 2 - 128

    def consume(text, final=False):
        nonlocal carry, processed_chars, processed_newlines
        nonlocal line_tail, whitespace_tail, longest_line, longest_whitespace
        lines = text.split('\n')
        longest_line = max(longest_line, line_tail + len(lines[0]), *(len(line) for line in lines[1:]))
        line_tail = line_tail + len(text) if len(lines) == 1 else len(lines[-1])
        whitespace_runs = list(re.finditer(r'\s+', text))
        if whitespace_runs:
            longest_whitespace = max(longest_whitespace, *(match.end() - match.start()
                + (whitespace_tail if match.start() == 0 else 0) for match in whitespace_runs))
        if not text:
            pass
        elif whitespace_runs and whitespace_runs[-1].end() == len(text):
            suffix = whitespace_runs[-1]
            whitespace_tail = len(text) - suffix.start() + (whitespace_tail if suffix.start() == 0 else 0)
        else:
            whitespace_tail = 0
        window = carry + text
        start_offset = processed_chars - len(carry)
        first_line = 1 + processed_newlines - carry.count('\n')
        for rule, severity, pattern in RULES:
            if rule in saturated:
                continue
            for match in pattern.finditer(window):
                if (match.end() == len(window) and not final) or (start_offset and match.start() == 0):
                    continue
                identity = (rule, start_offset + match.start(), start_offset + match.end())
                if identity in seen:
                    continue
                seen.add(identity)
                counts[rule] += 1
                if counts[rule] > MAX_FINDINGS_PER_RULE:
                    saturated.add(rule)
                    findings.append({'rule': rule, 'severity': severity, 'line': None,
                        'additional_matches_omitted': True})
                    break
                findings.append({'rule': rule, 'severity': severity,
                    'line': first_line + window.count('\n', 0, match.start())})
        carry = window[-overlap_chars:]
        processed_chars += len(text)
        processed_newlines += text.count('\n')

    try:
        with path.open('rb') as stream:
            while raw := stream.read(chunk_bytes):
                digest.update(raw)
                byte_count += len(raw)
                consume(decoder.decode(raw))
            consume(decoder.decode(b'', final=True), final=True)
    except UnicodeError:
        raise SnapshotError('snapshot.stream_utf8_decode_failed') from None
    after = ordinary_file(path)
    require(file_identity(before) == file_identity(after) and byte_count == before.st_size,
            'snapshot.input_changed_during_stream_review')
    if longest_line > record_limit:
        limits.add('logical_line_exceeds_proven_match_overlap')
    if longest_whitespace > record_limit:
        limits.add('whitespace_run_exceeds_proven_match_overlap')
    return {'sha256': digest.hexdigest(), 'bytes_read': byte_count, 'chunk_bytes': chunk_bytes,
        'overlap_chars': overlap_chars, 'longest_logical_line_chars': longest_line,
        'longest_whitespace_run_chars': longest_whitespace, 'defined_rules_complete': not limits,
        'review_limits': sorted(limits), 'findings': findings,
        'match_details_truncated': bool(saturated), 'matched_bytes_emitted': False}


def audit(root, names, *, enumeration_warning=False, git_deleted_names=()):
    root = Path(root).absolute()
    source_policy.plain(root)
    require(root.is_dir(), 'snapshot.source_root_required')
    excluded = Counter()
    candidates, manual, findings, issues = [], [], [], []
    seen = set()
    deleted = set(git_deleted_names)
    metadata_attempts = 0
    for name in sorted(set(names)):
        try:
            if isinstance(name, str) and name.endswith('/'):
                # Git may list an untracked repository as a directory, never as source bytes.
                kind, reason = classify(name[:-1])
                require(kind == 'excluded', 'snapshot.relative_path_invalid')
            else:
                kind, reason = classify(name)
        except SnapshotError as error:
            issues.append({'unsafe_name_sha256': hashlib.sha256(name.encode('utf-8')).hexdigest(),
                'code': str(error)})
            continue
        if kind == 'excluded':
            excluded[reason] += 1
            continue
        if name.casefold() in seen:
            issues.append({'path': name, 'code': 'snapshot.case_alias_refused'})
            continue
        seen.add(name.casefold())
        path = root.joinpath(*relative_parts(name))
        try:
            before = ordinary_file(path)
        except FileNotFoundError:
            if name in deleted:
                excluded['git_worktree_deleted'] += 1
            else:
                issues.append({'path': name, 'code': 'snapshot.listed_source_missing'})
            continue
        except (OSError, ValueError):
            issues.append({'path': name, 'code': 'snapshot.source_not_ordinary_or_unreadable'})
            continue
        row = {'path': name, 'size_bytes': before.st_size}
        review = []
        if name in SEALED_METADATA_FIXTURES:
            metadata_attempts += 1
            try:
                identity, detected, decode_review = inspect_sealed_metadata(path, before, SEALED_METADATA_FIXTURES[name])
            except SnapshotError as error:
                issues.append({'path': name, 'code': str(error)})
                continue
            except OSError:
                issues.append({'path': name, 'code': 'snapshot.sealed_metadata_unreadable'})
                continue
            row.update(identity)
            findings.extend({'path': name, **item} for item in detected)
            review.extend(decode_review)
            if detected:
                review.append('sensitive_or_local_material_matches_require_review')
        elif kind == 'manual':
            review.append(reason)
        elif before.st_size > MAX_TEXT_BYTES:
            review.append('text_above_bounded_scan_limit')
        else:
            try:
                identity, detected, decode_review = inspect_text(path, before)
            except (OSError, ValueError):
                issues.append({'path': name, 'code': 'snapshot.source_read_failed_or_changed'})
                continue
            row.update(identity)
            findings.extend({'path': name, **item} for item in detected)
            review.extend(decode_review)
            if detected:
                review.append('sensitive_or_local_material_matches_require_review')
        row['state'] = 'review_required' if review else 'scanned_text_candidate'
        candidates.append(row)
        manual.extend({'path': name, 'reason': item, 'size_bytes': before.st_size} for item in review)
    return {
        'schema_version': 1, 'kind': 'private_source_snapshot_preparation',
        'status': 'review_required_not_publication_approval',
        'source_enumeration': 'git_tracked_and_unignored_names_current_worktree_only',
        'enumeration_warning_present': enumeration_warning,
        'counts': {'listed_names': len(set(names)), 'candidates': len(candidates),
            'scanned_text_candidates': sum(row['state'] == 'scanned_text_candidate' for row in candidates),
            'review_required_files': len({row['path'] for row in manual}),
            'findings': len(findings), 'blocking_findings': sum(row['severity'] == 'block' for row in findings),
            'source_issues': len(issues), 'excluded_names': sum(excluded.values()),
            'sealed_metadata_fixture_candidates': sum('sealed_metadata' in row for row in candidates)},
        'excluded_categories': dict(sorted(excluded.items())),
        'candidates': candidates, 'manual_review': manual, 'findings': findings, 'source_issues': issues,
        'limits': {'max_text_bytes_per_file': MAX_TEXT_BYTES, 'max_findings_per_rule_per_file': MAX_FINDINGS_PER_RULE,
            'scan_is_exhaustive_secret_proof': False, 'git_history_read': False,
            'per_file_observation_is_not_atomic_repository_freeze': True,
            'manual_binary_and_large_files_content_read': bool(metadata_attempts),
            'sealed_metadata_fixture_review_attempts': metadata_attempts,
            'other_binary_and_large_files_content_read': False,
            'excluded_content_read': False, 'copied_source': False, 'git_modified': False,
            'network_accessed': False, 'upload_authorized_by_report': False},
    }


def write_audit(root, output, *, names=None):
    root, output = Path(root).absolute(), Path(output).absolute()
    source_policy.plain(root)
    try:
        part = output.relative_to(root)
    except ValueError:
        raise SnapshotError('snapshot.audit_output_outside_workspace') from None
    require(part.parts and part.parts[0] == '.validation' and len(part.parts) > 1,
            'snapshot.new_validation_output_required')
    source_policy.plain(output)
    require(not output.exists(), 'snapshot.audit_output_already_exists')
    output.parent.mkdir(parents=True, exist_ok=True)
    source_policy.plain(output.parent)
    output.mkdir()
    with (output / 'claim.json').open('x', encoding='utf-8') as stream:
        json.dump({'kind': 'source_audit_create_only_claim', 'read_only_source': True}, stream)
    warning = False
    deleted = ()
    if names is None:
        names, warning = enumerate_names(root)
        deleted, deletion_warning = enumerate_names(root, deleted=True)
        warning = warning or deletion_warning
    report = audit(root, names, enumeration_warning=warning, git_deleted_names=deleted)
    with (output / 'manifest.json').open('x', encoding='utf-8', newline='\n') as stream:
        json.dump(report, stream, ensure_ascii=True, sort_keys=True, indent=2)
        stream.write('\n')
    return report


def copy_reviewed_snapshot(root, output, plan_path, plan_sha256):
    root, output, plan_path = Path(root).absolute(), Path(output).absolute(), Path(plan_path).absolute()
    area = root / '.validation'
    require(output != area and output.is_relative_to(area) and plan_path.is_relative_to(area)
            and not plan_path.is_relative_to(output), 'snapshot.export_paths_not_owned')
    source_policy.plain(output)
    before = ordinary_file(plan_path)
    plan_raw = read_bounded(plan_path, MAX_EXPORT_FILE_BYTES)
    require(file_identity(before) == file_identity(ordinary_file(plan_path))
            and hashlib.sha256(plan_raw).hexdigest() == plan_sha256, 'snapshot.export_plan_binding_mismatch')
    plan = source_policy._decode_json(plan_raw)
    require(isinstance(plan, dict) and plan.get('kind') == 'd05_local_snapshot_plan'
            and plan.get('publication_authorized') is False and isinstance(plan.get('rows'), list)
            and 0 < len(plan['rows']) <= 50_000, 'snapshot.reviewed_export_plan_required')
    rows, seen = [], set()
    for row in plan['rows']:
        require(isinstance(row, dict) and set(row) in ({'path', 'size_bytes', 'sha256'}, {'path', 'size_bytes', 'sha256', 'asset_family'})
                and type(row['size_bytes']) is int and 0 <= row['size_bytes'] <= MAX_EXPORT_FILE_BYTES
                and isinstance(row['sha256'], str) and re.fullmatch(r'[0-9a-f]{64}', row['sha256']), 'snapshot.export_row_not_bound')
        name = row['path']
        parts = relative_parts(name)
        kind, _ = classify(name)
        require(kind != 'excluded' and name.casefold() not in seen
                and (kind != 'manual' or name in SEALED_METADATA_FIXTURES or isinstance(row.get('asset_family'), str)
                     and bool(row['asset_family'])), 'snapshot.export_path_not_admitted')
        seen.add(name.casefold())
        rows.append((parts, row))
    require(output.parent.is_dir(), 'snapshot.export_parent_required')
    output.mkdir()  # The receipt is never written for an incomplete or repeated export.
    source_policy.write_new_json(output / 'claim.json', {'kind': 'd05_snapshot_create_only_claim', 'plan_sha256': plan_sha256})
    tree = output / 'tree'
    tree.mkdir()
    for parts, row in rows:
        path = root.joinpath(*parts)
        before = ordinary_file(path)
        require(before.st_size == row['size_bytes'], 'snapshot.export_source_size_changed')
        with path.open('rb') as stream:
            require(file_identity(os.fstat(stream.fileno())) == file_identity(before), 'snapshot.export_source_replaced')
            content = stream.read(row['size_bytes'] + 1)
        require(file_identity(before) == file_identity(ordinary_file(path)) and len(content) == row['size_bytes']
                and hashlib.sha256(content).hexdigest() == row['sha256'], 'snapshot.export_source_content_changed')
        target = tree.joinpath(*parts)
        source_policy.plain(target.parent)
        target.parent.mkdir(parents=True, exist_ok=True)
        source_policy.plain(target)
        with target.open('xb') as stream:
            require(stream.write(content) == row['size_bytes'], 'snapshot.export_write_incomplete')
    receipt = {'kind': 'd05_local_snapshot_receipt', 'plan_sha256': plan_sha256, 'files': [row for _, row in rows],
               'publication_authorized': False, 'git_created': False, 'uploaded': False}
    source_policy.write_new_json(output / 'receipt.json', receipt)
    return receipt


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--repo', type=Path, default=ROOT)
    parser.add_argument('--output', type=Path, required=True, help='New .validation child directory; never reused.')
    parser.add_argument('--copy-reviewed-plan', type=Path, help='Explicit D05 selection with approved paths and exact file digests.')
    parser.add_argument('--reviewed-plan-sha256')
    options = parser.parse_args(argv)
    if bool(options.copy_reviewed_plan) != bool(options.reviewed_plan_sha256):
        parser.error('copy-reviewed-plan and reviewed-plan-sha256 are required together')
    try:
        if options.copy_reviewed_plan:
            receipt = copy_reviewed_snapshot(options.repo, options.output, options.copy_reviewed_plan, options.reviewed_plan_sha256)
            print(json.dumps({'source_copied': True, 'files': len(receipt['files']), 'git_modified': False, 'network_accessed': False}))
            return 0
        report = write_audit(options.repo, options.output)
    except (OSError, ValueError) as error:
        code = str(error) if isinstance(error, SnapshotError) else 'snapshot.preparation_failed_preserve_partial_evidence'
        print(json.dumps({'status': 'rejected', 'code': code}))
        return 2
    print(json.dumps({'status': report['status'], 'counts': report['counts'],
        'source_copied': False, 'git_modified': False, 'network_accessed': False}))
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
