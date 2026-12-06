'''Collector fixture tests and static spec wiring checks; no PyInstaller needed.

Static checks do not establish the contents of an actual built sidecar.
'''

import ast
import copy
import json
import stat
from pathlib import Path, PurePosixPath
from runpy import run_path
from types import SimpleNamespace

import pytest


_SIDECAR = Path(__file__).resolve().parents[2] / 'tools' / 'sidecar'
collect_local_llm_assets = run_path(
    str(_SIDECAR / 'pyinstaller_local_llm.py')
)['collect_local_llm_assets']
_NEUTRAL = 'core/shared/local_llm/'


def _deploy(root):
    return root / 'core' / 'yichen_llm_workbench' / 'local_deploy'


def _put(path, content):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(content)


def _record(path, content):
    # Deliberately not content hashes: this collector must check size, not hash.
    return {'path': path, 'size': len(content), 'sha256': '0' * 64}


def _save(root, payload):
    (_deploy(root) / 'local_llm_assets.json').write_text(
        json.dumps(payload, indent=2), encoding='utf-8'
    )


def _asset_tree(tmp_path, *, runtime_files=True, model_file=True):
    root = tmp_path / 'project'
    deploy = _deploy(root)
    runtime_directory = 'runtime/fixture-cpu'
    runtime_contents = {
        'llama-server.exe': b'server',
        'nested/helper.dll': b'dll',
    }
    notice_contents = {
        'THIRD_PARTY_NOTICES.md': b'notices',
        'licenses/llama.cpp-MIT.txt': b'MIT fixture',
        'licenses/model-Apache-2.0.txt': b'Apache fixture',
    }
    payload = {
        'schema_version': '1.0',
        'purpose': 'managed_local_conversation_review',
        'runtime': {
            'runtime_id': 'fixture_cpu',
            'version': 'fixture',
            'license': 'MIT',
            'license_path': 'licenses/llama.cpp-MIT.txt',
            'directory': runtime_directory,
            'executable': 'llama-server.exe',
            'files': [_record(path, data) for path, data in runtime_contents.items()],
        },
        'models': [{
            'model_id': 'fixture_model',
            'license': 'Apache-2.0',
            'license_path': 'licenses/model-Apache-2.0.txt',
            'directory': 'models/fixture',
            'file': _record('model.gguf', b'fake-weight'),
        }],
        'notices': [_record(path, data) for path, data in notice_contents.items()],
    }
    for path, data in notice_contents.items():
        _put(deploy / path, data)
    if runtime_files:
        for path, data in runtime_contents.items():
            _put(deploy / runtime_directory / path, data)
        _put(deploy / runtime_directory / 'undeclared.dll', b'exclude')
    _put(deploy / 'licenses/undeclared.txt', b'exclude')
    if model_file:
        _put(deploy / 'models/fixture/model.gguf', b'fake-weight')
    _save(root, payload)
    return root, payload


def _mapped(datas):
    return {
        (PurePosixPath(parent) / Path(source).name).as_posix(): Path(source)
        for source, parent in datas
    }


def _set(payload, keys, value):
    cursor = payload
    for key in keys[:-1]:
        cursor = cursor[key]
    cursor[keys[-1]] = value


def test_bundled_exact_individual_sources_and_deterministic_destinations(tmp_path):
    root, payload = _asset_tree(tmp_path)
    datas = collect_local_llm_assets(root)
    mapped = _mapped(datas)
    expected = ['local_llm_assets.json']
    expected += [record['path'] for record in payload['notices']]
    expected += [
        payload['runtime']['directory'] + '/' + record['path']
        for record in payload['runtime']['files']
    ]
    assert set(mapped) == {_NEUTRAL + path for path in expected}
    assert len(datas) == len(mapped) == len({path.casefold() for path in mapped})
    for relative in expected:
        assert mapped[_NEUTRAL + relative] == _deploy(root) / relative
    assert all(isinstance(source, str) and isinstance(parent, str) for source, parent in datas)
    assert all(Path(source).is_file() for source, _ in datas)
    assert not any(Path(source).suffix.lower() == '.gguf' for source, _ in datas)
    assert not any('undeclared' in source for source, _ in datas)

    payload['notices'].reverse()
    payload['runtime']['files'].reverse()
    _save(root, payload)
    assert collect_local_llm_assets(root) == datas
    # Same-size content changes are intentionally left to the integrity gate.
    server = _deploy(root) / payload['runtime']['directory'] / 'llama-server.exe'
    server.write_bytes(b'XXXXXX')
    assert collect_local_llm_assets(root) == datas


@pytest.mark.parametrize('runtime_files', [True, False])
def test_external_keeps_exact_notices_without_runtime_or_model_prerequisites(tmp_path, runtime_files):
    root, payload = _asset_tree(tmp_path, runtime_files=runtime_files, model_file=False)
    datas = collect_local_llm_assets(root, runtime_layout='external')
    expected = ['local_llm_assets.json'] + [record['path'] for record in payload['notices']]
    assert set(_mapped(datas)) == {_NEUTRAL + path for path in expected}
    assert not (_deploy(root) / 'models/fixture/model.gguf').exists()


def test_bundled_does_not_require_model_source(tmp_path):
    root, _ = _asset_tree(tmp_path, model_file=False)
    assert collect_local_llm_assets(root)


@pytest.mark.parametrize('layout', ['', 'Bundled', 'external ', 'other', None])
def test_only_supported_layouts(tmp_path, layout):
    with pytest.raises(ValueError, match='packaging layout'):
        collect_local_llm_assets(tmp_path, runtime_layout=layout)


@pytest.mark.parametrize('keys', [
    ('runtime', 'directory'),
    ('runtime', 'executable'),
    ('runtime', 'files', 0, 'path'),
    ('runtime', 'license_path'),
    ('notices', 0, 'path'),
    ('models', 0, 'directory'),
    ('models', 0, 'file', 'path'),
    ('models', 0, 'license_path'),
])
@pytest.mark.parametrize('bad', [
    '', '.', '/escape', '../escape', 'dir/../escape', 'dir/./escape',
    'dir//escape', 'dir/', 'dir\\escape', 'C:/escape', 'C:escape',
    'dir/file:stream', 'dir/file.', None,
])
def test_rejects_unsafe_manifest_paths(tmp_path, keys, bad):
    root, payload = _asset_tree(tmp_path)
    _set(payload, keys, bad)
    _save(root, payload)
    with pytest.raises(ValueError, match='relative manifest path'):
        collect_local_llm_assets(root)


@pytest.mark.parametrize('keys', [
    ('runtime', 'files', 0, 'size'),
    ('notices', 0, 'size'),
    ('models', 0, 'file', 'size'),
])
@pytest.mark.parametrize('bad', [0, -1, True, 1.0, '1', None])
def test_sizes_are_strict_positive_integers(tmp_path, keys, bad):
    root, payload = _asset_tree(tmp_path)
    _set(payload, keys, bad)
    _save(root, payload)
    with pytest.raises(ValueError, match='positive integer'):
        collect_local_llm_assets(root, runtime_layout='external')


@pytest.mark.parametrize('keys,layout', [
    (('runtime', 'files', 0, 'size'), 'bundled'),
    (('notices', 0, 'size'), 'bundled'),
    (('notices', 0, 'size'), 'external'),
])
def test_selected_file_sizes_must_match(tmp_path, keys, layout):
    root, payload = _asset_tree(tmp_path)
    _set(payload, keys, 999)
    _save(root, payload)
    with pytest.raises(ValueError, match='size mismatch'):
        collect_local_llm_assets(root, runtime_layout=layout)


@pytest.mark.parametrize('keys', [
    ('notices', 0, 'path'), ('runtime', 'files', 1, 'path'),
])
def test_missing_selected_files_fail(tmp_path, keys):
    root, payload = _asset_tree(tmp_path)
    _set(payload, keys, 'missing.txt')
    _save(root, payload)
    with pytest.raises(FileNotFoundError):
        collect_local_llm_assets(root)


@pytest.mark.parametrize('kind', ['file', 'ancestor'])
def test_selected_sources_and_ancestors_have_expected_types(tmp_path, kind):
    root, payload = _asset_tree(tmp_path)
    if kind == 'file':
        relative = 'directory-not-file'
        (_deploy(root) / relative).mkdir()
    else:
        relative = 'file-not-directory/notice.txt'
        _put(_deploy(root) / 'file-not-directory', b'file')
    payload['notices'][0]['path'] = relative
    _save(root, payload)
    with pytest.raises(ValueError, match='not a regular'):
        collect_local_llm_assets(root)


@pytest.mark.parametrize('layout', ['bundled', 'external'])
@pytest.mark.parametrize('kind', ['notice', 'case', 'prefix', 'runtime', 'cross', 'manifest', 'model'])
def test_duplicate_and_conflicting_destinations_fail(tmp_path, layout, kind):
    root, payload = _asset_tree(tmp_path)
    if kind in {'notice', 'case', 'prefix'}:
        record = copy.deepcopy(payload['notices'][0])
        if kind == 'case':
            record['path'] = record['path'].upper()
        elif kind == 'prefix':
            record['path'] += '/child.txt'
        payload['notices'].append(record)
    elif kind == 'runtime':
        payload['runtime']['files'].append(copy.deepcopy(payload['runtime']['files'][0]))
    elif kind == 'cross':
        payload['notices'].append(_record('runtime/fixture-cpu/llama-server.exe', b'server'))
    elif kind == 'manifest':
        payload['notices'].append(_record('local_llm_assets.json', b'x'))
    else:
        payload['models'][0]['directory'] = payload['runtime']['directory']
        payload['models'][0]['file']['path'] = 'llama-server.exe'
    _save(root, payload)
    with pytest.raises(ValueError, match='duplicate or conflicting destination'):
        collect_local_llm_assets(root, runtime_layout=layout)


@pytest.mark.parametrize('owner', ['runtime', 'model'])
@pytest.mark.parametrize('layout', ['bundled', 'external'])
def test_required_licenses_must_already_be_listed_notices(tmp_path, owner, layout):
    root, payload = _asset_tree(tmp_path)
    record = payload['runtime'] if owner == 'runtime' else payload['models'][0]
    # This file exists, but must not be silently added to the notice plan.
    record['license_path'] = 'licenses/undeclared.txt'
    _save(root, payload)
    with pytest.raises(ValueError, match='license must be listed in notices'):
        collect_local_llm_assets(root, runtime_layout=layout)


@pytest.mark.parametrize('layout', ['bundled', 'external'])
def test_missing_listed_license_fails(tmp_path, layout):
    root, payload = _asset_tree(tmp_path)
    payload['notices'][1]['path'] = 'licenses/missing-MIT.txt'
    payload['runtime']['license_path'] = 'licenses/missing-MIT.txt'
    _save(root, payload)
    with pytest.raises(FileNotFoundError):
        collect_local_llm_assets(root, runtime_layout=layout)


@pytest.mark.parametrize('keys', [
    ('notices', 0, 'path'), ('runtime', 'files', 1, 'path'),
])
def test_gguf_cannot_be_smuggled_into_packaged_declarations(tmp_path, keys):
    root, payload = _asset_tree(tmp_path)
    _set(payload, keys, 'unexpected.GGUF')
    _save(root, payload)
    with pytest.raises(ValueError, match='GGUF'):
        collect_local_llm_assets(root)


def test_runtime_executable_must_be_declared(tmp_path):
    root, payload = _asset_tree(tmp_path)
    payload['runtime']['executable'] = 'undeclared.exe'
    _save(root, payload)
    with pytest.raises(ValueError, match='executable must be declared'):
        collect_local_llm_assets(root)


@pytest.mark.parametrize('kind', ['file', 'directory', 'project'])
def test_symlink_files_and_ancestors_fail(tmp_path, kind):
    root, payload = _asset_tree(tmp_path)
    deploy = _deploy(root)
    if kind == 'project':
        link, target, directory = tmp_path / 'project-link', root, True
    elif kind == 'file':
        link, target, directory = deploy / 'notice-link', deploy / 'THIRD_PARTY_NOTICES.md', False
        payload['notices'][0]['path'] = 'notice-link'
    else:
        link, target, directory = deploy / 'notice-link', deploy / 'licenses', True
        payload['notices'][0]['path'] = 'notice-link/llama.cpp-MIT.txt'
    try:
        link.symlink_to(target, target_is_directory=directory)
    except (OSError, NotImplementedError) as error:
        pytest.skip(f'symlink creation unavailable: {error}')
    if kind == 'project':
        root = link
    else:
        _save(root, payload)
    with pytest.raises(ValueError, match='symlink or reparse point'):
        collect_local_llm_assets(root)


@pytest.mark.parametrize('relative', [
    'local_llm_assets.json', 'THIRD_PARTY_NOTICES.md', 'licenses',
])
def test_reparse_attribute_on_files_or_ancestors_fails(tmp_path, monkeypatch, relative):
    root, _ = _asset_tree(tmp_path)
    target = _deploy(root) / relative
    original_lstat = Path.lstat

    def lstat_with_reparse(path, *args, **kwargs):
        info = original_lstat(path, *args, **kwargs)
        if path == target:
            return SimpleNamespace(
                st_mode=info.st_mode,
                st_size=info.st_size,
                st_file_attributes=(
                    getattr(info, 'st_file_attributes', 0)
                    | getattr(stat, 'FILE_ATTRIBUTE_REPARSE_POINT', 0x400)
                ),
            )
        return info

    monkeypatch.setattr(Path, 'lstat', lstat_with_reparse)
    with pytest.raises(ValueError, match='symlink or reparse point'):
        collect_local_llm_assets(root)


def test_beichen_spec_uses_approved_helper_and_preserves_existing_data_collection():
    # Deliberately static: this test does not import PyInstaller or execute specs.
    tree = ast.parse((_SIDECAR / 'beichen-sidecar.spec').read_text(encoding='utf-8'))
    assignments = {
        target.id: node.value
        for node in tree.body if isinstance(node, ast.Assign)
        for target in node.targets if isinstance(target, ast.Name)
    }
    helper = assignments['local_llm_datas']
    assert isinstance(helper, ast.Call)
    assert isinstance(helper.func, ast.Subscript)
    assert ast.literal_eval(helper.func.slice) == 'collect_local_llm_assets'
    loader = helper.func.value
    assert isinstance(loader, ast.Call) and isinstance(loader.func, ast.Name)
    assert loader.func.id == 'run_path'
    assert any(
        isinstance(node, ast.Constant) and node.value == 'pyinstaller_local_llm.py'
        for node in ast.walk(loader)
    )
    assert len(helper.args) == 1 and isinstance(helper.args[0], ast.Name)
    assert helper.args[0].id == 'project_root'
    assert len(helper.keywords) == 1
    assert helper.keywords[0].arg == 'runtime_layout'
    assert isinstance(helper.keywords[0].value, ast.Name)
    assert helper.keywords[0].value.id == 'runtime_layout'

    environment = assignments['runtime_layout']
    assert isinstance(environment, ast.Call)
    assert ast.unparse(environment.func) == 'os.environ.get'
    assert [ast.literal_eval(arg) for arg in environment.args] == [
        'YICHEN_LOCAL_RUNTIME_LAYOUT', 'bundled'
    ]
    guards = [
        node for node in tree.body
        if isinstance(node, ast.If) and isinstance(node.test, ast.Compare)
        and isinstance(node.test.left, ast.Name)
        and node.test.left.id == 'runtime_layout'
    ]
    assert len(guards) == 1
    guard = guards[0]
    assert len(guard.test.ops) == 1 and isinstance(guard.test.ops[0], ast.NotIn)
    assert ast.literal_eval(guard.test.comparators[0]) == {'bundled', 'external'}
    assert isinstance(guard.body[0], ast.Raise)
    assert isinstance(guard.body[0].exc, ast.Call)
    assert isinstance(guard.body[0].exc.func, ast.Name)
    assert guard.body[0].exc.func.id == 'ValueError'

    analysis = next(
        node for node in ast.walk(tree)
        if isinstance(node, ast.Call) and isinstance(node.func, ast.Name)
        and node.func.id == 'Analysis'
    )
    keywords = {keyword.arg: keyword.value for keyword in analysis.keywords}
    datas = keywords['datas']
    assert isinstance(datas, ast.List)
    assert any(
        isinstance(node, ast.Starred) and isinstance(node.value, ast.Name)
        and node.value.id == 'local_llm_datas'
        for node in datas.elts
    )
    collected_packages = {
        ast.literal_eval(node.args[0])
        for node in ast.walk(datas)
        if isinstance(node, ast.Call) and isinstance(node.func, ast.Name)
        and node.func.id == 'collect_data_files'
    }
    assert 'core.shared' in collected_packages
    assert 'core.llm_core' in collected_packages
    assert 'core.yichen_llm_workbench' not in collected_packages
    assert 'core.yichen_llm_workbench' in ast.literal_eval(keywords['excludes'])
