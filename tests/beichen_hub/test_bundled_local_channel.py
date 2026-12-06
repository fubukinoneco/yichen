from __future__ import annotations

import json
from contextlib import contextmanager
from dataclasses import dataclass, field
from pathlib import Path
from types import SimpleNamespace

import pytest
from pydantic import ValidationError

from core.llm_core import bundled_local_channel as bundled
from core.llm_core.channel_registry import ChannelRegistry, ChannelRegistryError
from core.llm_core.config_store import ConfigStore
from core.llm_core.contracts import ChannelConfig, ChannelsConfig, ModelSpec, Operation
from core.shared.local_llm.assets import LocalLlmAssetError
from core.yichen_llm_workbench.contracts import ChannelConfig as WorkbenchChannelConfig
from core.yichen_llm_workbench.v2.shared_channel_catalog import SharedWorkbenchProviderCatalog


MODEL_ID = 'qwen3_5_0_8b_q8_0'


@dataclass
class _SyntheticCatalog:
    calls: list[tuple[object, ...]] = field(default_factory=list)
    failure_stage: str | None = None
    failure: Exception | None = None

    def _fail(self, stage: str) -> None:
        if self.failure_stage == stage:
            assert self.failure is not None
            raise self.failure

    def from_resource_root(self, resource_root, *, model_asset_root=None):
        self.calls.append(('catalog', resource_root, model_asset_root))
        self._fail('catalog')
        return self

    def verify_runtime(self, *, strict_hash):
        self.calls.append(('runtime', strict_hash))
        assert strict_hash is False
        self._fail('runtime')
        return {}

    def verify_model(self, model_id, *, strict_hash):
        self.calls.append(('model', model_id, strict_hash))
        assert strict_hash is False
        self._fail('model')
        return {}


@pytest.fixture
def assets(monkeypatch):
    catalog = _SyntheticCatalog()

    def factory(cls, resource_root, *, model_asset_root=None):
        return catalog.from_resource_root(resource_root, model_asset_root=model_asset_root)

    monkeypatch.setattr(
        bundled.LocalLlmAssetCatalog, 'from_resource_root', classmethod(factory),
    )
    return catalog


@pytest.fixture
def roots(tmp_path):
    return {
        'resource_root': tmp_path / 'resources',
        'model_asset_root': tmp_path / 'model-assets',
    }


@pytest.fixture
def make_registry(tmp_path):
    def make(channels=(), *, allow_management=True):
        store = ConfigStore(tmp_path / 'catalog', channels_default_available=True)
        store.initialize_channels(seed=ChannelsConfig(channels=list(channels)))
        return ChannelRegistry(store, allow_management=allow_management)

    return make


def _model(**changes) -> ModelSpec:
    return ModelSpec.model_validate({
        'model_id': MODEL_ID,
        'provider_model': MODEL_ID,
        'operations': {Operation.CHAT},
        'capabilities': {'local', 'structured_output'},
        **changes,
    })


def _local(**changes) -> ChannelConfig:
    return ChannelConfig.model_validate({
        'channel_id': 'yichen_local',
        'provider_id': 'yichen_local',
        'adapter': 'llama_cpp',
        'channel_role': 'chat',
        'base_url': 'local://llama.cpp',
        'enabled': True,
        'activation_explicit': False,
        'models': [_model()],
        **changes,
    })


def _other(channel_id='user_chat', adapter='openai') -> ChannelConfig:
    return ChannelConfig(
        channel_id=channel_id,
        provider_id='user_provider',
        adapter=adapter,
        channel_role='chat',
        base_url=(
            'http://127.0.0.1:11434/v1' if adapter == 'ollama'
            else 'https://example.invalid/v1'
        ),
        auth_kind='bearer' if adapter == 'openai' else 'none',
        enabled=True,
        activation_explicit=True,
        models=[ModelSpec(
            model_id='user_model', provider_model='user-model', operations={Operation.CHAT},
        )],
    )


@pytest.mark.parametrize('separate_model_root', [False, True])
def test_available_seed_uses_owner_and_shared_projection(
    make_registry, roots, assets, separate_model_root,
) -> None:
    registry = make_registry([_other()])
    before = registry.store.load_registered_channels()
    runtime_path = registry.store.config_dir / 'runtime.json'
    sentinel = b'host-owned default and reviewer selection sentinel'
    runtime_path.write_bytes(sentinel)
    host_roots = {
        'resource_root': roots['resource_root'],
        'model_asset_root': roots['model_asset_root'] if separate_model_root else None,
    }

    report = bundled.bootstrap_bundled_local_channel(registry, **host_roots)

    config = registry.store.load_registered_channels()
    assert report == {
        'channel_id': 'yichen_local',
        'status': 'seeded',
        'assets_available': True,
        'reason': None,
        'catalog_revision': before.catalog_revision + 1,
    }
    assert config.catalog_revision == before.catalog_revision + 1
    assert config.channels[0] == before.channels[0]
    assert len(config.channels) == 2
    channel = config.channels[1]
    assert channel.channel_id == channel.provider_id == 'yichen_local'
    assert channel.adapter == 'llama_cpp'
    assert channel.base_url == 'local://llama.cpp'
    assert channel.channel_role == 'chat'
    assert channel.enabled is True
    assert channel.activation_explicit is False
    assert channel.auth_kind == 'none'
    assert channel.api_key == channel.credential_ref == ''
    assert channel.headers == {}
    assert channel.max_concurrent == 1
    assert channel.native_web_search_enabled is False
    assert channel.options == {}
    assert channel.models == [_model()]
    assert registry.store.load_channels().channels[1].enabled is True
    assert runtime_path.read_bytes() == sentinel
    assert assets.calls == [
        ('catalog', host_roots['resource_root'], host_roots['model_asset_root']),
        ('runtime', False),
        ('model', MODEL_ID, False),
    ]
    assert not roots['resource_root'].exists()
    assert not roots['model_asset_root'].exists()

    projected = next(
        row for row in registry.snapshot()['channels']
        if row['channel']['channel_id'] == 'yichen_local'
    )
    assert projected['channel']['system_managed'] is True
    assert projected['credential'] is None
    assert projected['routable'] is True
    draft = SharedWorkbenchProviderCatalog._draft(channel)
    assert draft is not None
    physical = WorkbenchChannelConfig.model_validate({
        **draft.model_dump(mode='python'), 'api_key': '',
    })
    assert physical.system_managed is True
    assert physical.channel_id == physical.provider_id == 'yichen_local'
    assert physical.base_url == 'local://llama.cpp'
    assert len(physical.models) == 1
    assert physical.models[0].model_id == physical.models[0].provider_model == MODEL_ID
    assert {operation.value for operation in physical.models[0].operations} == {'chat'}


@pytest.mark.parametrize('available', [False, True])
def test_restart_is_byte_and_revision_idempotent(make_registry, roots, assets, available) -> None:
    registry = make_registry()
    if not available:
        assets.failure_stage = 'model'
        assets.failure = LocalLlmAssetError('llm.local.model_missing', 'synthetic missing asset')
    first = bundled.bootstrap_bundled_local_channel(registry, **roots)
    before = registry.store.channels_path.read_bytes()

    restarted = ChannelRegistry(ConfigStore(
        registry.store.config_dir, channels_default_available=True,
    ))
    second = bundled.bootstrap_bundled_local_channel(restarted, **roots)

    assert second['status'] == 'unchanged'
    assert second['assets_available'] is available
    assert second['catalog_revision'] == first['catalog_revision']
    assert restarted.store.channels_path.read_bytes() == before
    assert len(assets.calls) == 6


def test_available_explicitly_disabled_channel_is_exactly_unchanged(
    make_registry, roots, assets, monkeypatch,
) -> None:
    channel = _local(
        enabled=False,
        activation_explicit=True,
        options={'user_extension': {'keep': [1, 2]}, 'configuration_state': 'unavailable'},
        models=[_model(default_parameters={
            'temperature': 0.2, 'user_extension': {'keep': True},
        })],
    )
    registry = make_registry([channel])
    current = registry.store.load_registered_channels()
    before = registry.store.channels_path.read_bytes()

    def unexpected_write(updated):
        pytest.fail('an existing canonical channel must not be rewritten')

    monkeypatch.setattr(registry.store, 'write_channel_transaction', unexpected_write)
    report = bundled.bootstrap_bundled_local_channel(registry, **roots)

    assert report['status'] == 'unchanged'
    assert report['assets_available'] is True
    assert report['catalog_revision'] == current.catalog_revision
    assert registry.store.channels_path.read_bytes() == before
    assert registry.store.load_registered_channels() == current
    assert registry.store.load_channels().channels[0].enabled is False
    assert registry.snapshot()['channels'][0]['routable'] is False
    assert assets.calls[-2:] == [('runtime', False), ('model', MODEL_ID, False)]


def test_unknown_extensions_are_not_rewritten_or_hidden(make_registry, roots, assets) -> None:
    registry = make_registry([_local(enabled=False, activation_explicit=True)])
    path = registry.store.channels_path
    raw = json.loads(path.read_text(encoding='utf-8'))
    raw['future_catalog_field'] = {'keep': True}
    raw['channels'][0]['future_user_field'] = {'keep': [1, 2]}
    raw['channels'][0]['models'][0]['future_model_field'] = 'keep'
    path.write_text(json.dumps(raw, indent=2), encoding='utf-8')
    before = path.read_bytes()

    # Extension acceptance belongs to the schema. If accepted, preserve even
    # fields omitted from its in-memory projection; if rejected, do not hide it.
    try:
        registry.store.load_registered_channels()
    except ValidationError:
        with pytest.raises(ValidationError):
            bundled.bootstrap_bundled_local_channel(registry, **roots)
    else:
        report = bundled.bootstrap_bundled_local_channel(registry, **roots)
        assert report['status'] == 'unchanged'
    assert path.read_bytes() == before


@pytest.mark.parametrize('stage,code,expected_reason', [
    ('catalog', 'llm.local.manifest_invalid', 'llm.local.manifest_invalid'),
    ('runtime', 'llm.local.runtime_missing', 'llm.local.runtime_missing'),
    ('runtime', 'llm.local.runtime_integrity_failed', 'llm.local.runtime_integrity_failed'),
    ('model', 'llm.local.model_missing', 'llm.local.model_missing'),
    ('model', 'llm.local.model_integrity_failed', 'llm.local.model_integrity_failed'),
    ('model', 'llm.local.model_unknown', 'llm.local.model_unknown'),
    ('model', 'untrusted-code', 'llm.local.assets_unavailable'),
])
def test_missing_or_corrupt_assets_seed_fail_closed_without_path_disclosure(
    make_registry, roots, assets, caplog, stage, code, expected_reason,
) -> None:
    registry = make_registry([_other()])
    before = registry.store.load_registered_channels()
    diagnostic_path = str(roots['model_asset_root'] / 'model.gguf')
    detail = 'synthetic diagnostic at ' + diagnostic_path
    assets.failure_stage = stage
    assets.failure = LocalLlmAssetError(code, detail)

    report = bundled.bootstrap_bundled_local_channel(registry, **roots)

    config = registry.store.load_registered_channels()
    channel = config.channels[-1]
    assert report['status'] == 'seeded'
    assert report['assets_available'] is False
    assert report['reason'] == expected_reason
    assert report['catalog_revision'] == before.catalog_revision + 1
    assert config.channels[0] == before.channels[0]
    assert channel.enabled is False
    assert channel.activation_explicit is False
    assert channel.options == {'configuration_state': 'unavailable'}
    assert channel.models == [_model()]
    assert ConfigStore.available_channels(config).channels[-1].enabled is False
    assert registry.store.load_channels().channels[-1].enabled is False
    projected = next(
        row for row in registry.snapshot()['channels']
        if row['channel']['channel_id'] == 'yichen_local'
    )
    assert projected['routable'] is False
    assert projected['credential'] is None
    assert detail not in json.dumps(report)
    assert diagnostic_path not in json.dumps(report)
    assert diagnostic_path not in caplog.text
    for root in roots.values():
        assert str(root) not in registry.store.channels_path.read_text(encoding='utf-8')


@pytest.mark.parametrize('error_type', [OSError, ValueError])
def test_asset_io_and_metadata_errors_are_local_unavailability(
    make_registry, roots, assets, error_type,
) -> None:
    registry = make_registry()
    assets.failure_stage = 'runtime'
    assets.failure = error_type('synthetic asset diagnostic at ' + str(roots['resource_root']))

    report = bundled.bootstrap_bundled_local_channel(registry, **roots)

    assert report['assets_available'] is False
    assert report['reason'] == 'llm.local.assets_unavailable'
    assert registry.store.load_channels().channels[0].enabled is False
    assert str(roots['resource_root']) not in json.dumps(report)


@pytest.mark.parametrize('adapter', ['openai', 'ollama'])
def test_collision_retains_remote_or_other_local_model_without_global_failure(
    make_registry, roots, assets, caplog, adapter,
) -> None:
    registry = make_registry([_other(channel_id='yichen_local', adapter=adapter)])
    current = registry.store.load_registered_channels()
    before = registry.store.channels_path.read_bytes()
    assets.failure_stage = 'catalog'
    assets.failure = OSError('synthetic unavailable assets')

    report = bundled.bootstrap_bundled_local_channel(registry, **roots)

    assert report == {
        'channel_id': 'yichen_local',
        'status': 'collision',
        'assets_available': None,
        'reason': 'channel_id_collision',
        'catalog_revision': current.catalog_revision,
    }
    assert registry.store.channels_path.read_bytes() == before
    assert registry.store.load_registered_channels() == current
    assert assets.calls == []
    assert 'channel_id_collision' in caplog.text


@pytest.mark.parametrize('corruption', ['json', 'schema'])
def test_channel_configuration_corruption_is_not_swallowed(
    make_registry, roots, assets, corruption,
) -> None:
    registry = make_registry([_local()])
    path = registry.store.channels_path
    if corruption == 'json':
        path.write_text('{', encoding='utf-8')
        expected_error = json.JSONDecodeError
    else:
        raw = json.loads(path.read_text(encoding='utf-8'))
        raw['channels'][0]['max_concurrent'] = 2
        path.write_text(json.dumps(raw), encoding='utf-8')
        expected_error = ValidationError
    before = path.read_bytes()
    assets.failure_stage = 'catalog'
    assets.failure = LocalLlmAssetError('llm.local.manifest_invalid', 'synthetic asset error')

    with pytest.raises(expected_error):
        bundled.bootstrap_bundled_local_channel(registry, **roots)

    assert path.read_bytes() == before
    assert assets.calls == []


def test_requires_an_actual_management_registry(make_registry, roots, assets) -> None:
    registry = make_registry(allow_management=False)
    before = registry.store.channels_path.read_bytes()

    with pytest.raises(ChannelRegistryError) as error:
        bundled.bootstrap_bundled_local_channel(registry, **roots)
    assert error.value.code == 'beichen.channels.management_unavailable'

    duck = SimpleNamespace(store=registry.store, allow_management=True)
    with pytest.raises(TypeError):
        bundled.bootstrap_bundled_local_channel(duck, **roots)

    assert registry.store.channels_path.read_bytes() == before
    assert assets.calls == []


@pytest.mark.parametrize('field_name', ['resource_root', 'model_asset_root'])
def test_requires_absolute_host_roots(make_registry, roots, assets, field_name) -> None:
    registry = make_registry()
    roots[field_name] = Path('relative-root')

    with pytest.raises(ValueError, match='absolute host-owned Path'):
        bundled.bootstrap_bundled_local_channel(registry, **roots)

    assert assets.calls == []


def test_one_transaction_and_owner_write_only_for_a_change(
    make_registry, roots, assets, monkeypatch,
) -> None:
    registry = make_registry()
    store = registry.store
    initial_revision = store.load_registered_channels().catalog_revision
    original_transaction = store.channel_transaction
    original_next = store.next_channels
    original_write = store.write_channel_transaction
    counts = {'transactions': 0, 'next': 0, 'writes': 0}
    active = False

    @contextmanager
    def counted_transaction():
        nonlocal active
        counts['transactions'] += 1
        assert active is False
        with original_transaction():
            active = True
            try:
                yield
            finally:
                active = False

    def counted_next(current, channels):
        assert active is True
        counts['next'] += 1
        return original_next(current, channels)

    def counted_write(updated):
        assert active is True
        counts['writes'] += 1
        original_write(updated)

    monkeypatch.setattr(store, 'channel_transaction', counted_transaction)
    monkeypatch.setattr(store, 'next_channels', counted_next)
    monkeypatch.setattr(store, 'write_channel_transaction', counted_write)

    first = bundled.bootstrap_bundled_local_channel(registry, **roots)
    assert counts == {'transactions': 1, 'next': 1, 'writes': 1}
    second = bundled.bootstrap_bundled_local_channel(registry, **roots)
    assert counts == {'transactions': 2, 'next': 1, 'writes': 1}
    assert first['catalog_revision'] == second['catalog_revision'] == initial_revision + 1
