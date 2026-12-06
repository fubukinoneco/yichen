from __future__ import annotations

import json
from threading import Thread
from types import SimpleNamespace
from uuid import uuid4

import pytest

from core.conversation_framework import ConversationFramework, FrameworkActor, FrameworkError
from core.conversation_framework.plugins import PluginConversationPort
from core.yichen_llm_workbench.v2.plugins import catalog, interactive_data
from core.yichen_llm_workbench.v2.plugins.interactive_data import PageDataScope
from core.yichen_llm_workbench.v2.plugins.manifest import MANIFEST_NAME, load_package


PREFIX = 'conversation.framework.'
PLUGIN_ID = 'fixture.inventory'


def definition():
    return {
        'schema_id': 'yichen.llm_workbench.plugin-page.v1', 'title': 'Inventory',
        'allow_conversation_context': False,
        'collections': [{'id': 'stock', 'title': 'Stock', 'item_label': 'Item', 'fields': [
            {'id': 'name', 'label': 'Name', 'kind': 'text', 'required': True},
            {'id': 'count', 'label': 'Count', 'kind': 'number'},
        ]}],
    }


def write_package(source, *, version='installed-label', plugin_id=PLUGIN_ID, page=None, extra=None):
    source.mkdir(exist_ok=True)
    manifest = {
        'schema_id': 'yichen.llm_workbench.plugin.v1', 'plugin_id': plugin_id,
        'version': version, 'display_name': 'Inventory',
        'files': ['page.json'], 'interactive_page': 'page.json',
    }
    manifest.update(extra or {})
    (source / MANIFEST_NAME).write_text(json.dumps(manifest), encoding='utf-8')
    (source / 'page.json').write_text(json.dumps(definition() if page is None else page), encoding='utf-8')


@pytest.fixture
def local(tmp_path, monkeypatch):
    # Capture the actual owner-created port without assuming an undocumented
    # ConversationFramework accessor. Dispatch/storage/authorization stay real.
    ports = []
    original = PluginConversationPort.__init__

    def capture(port, *args, **kwargs):
        original(port, *args, **kwargs)
        ports.append(port)

    monkeypatch.setattr(PluginConversationPort, '__init__', capture)
    h = SimpleNamespace(source=tmp_path / 'package', owner=None, port=None,
                        actor=[FrameworkActor('admin', 'workspace', core_admin=True)],
                        details=[], confirm=[lambda details: True])
    write_package(h.source)

    def call(command, **payload):
        return h.owner.dispatch(PREFIX + command, payload)

    def restart():
        if h.owner is not None:
            h.owner.close()
        before = len(ports)
        h.owner = ConversationFramework(
            tmp_path / 'framework', resolve_actor=lambda: h.actor[0],
            model_options=lambda: (), tool_options=lambda: (),
            plugin_data_root=tmp_path / 'plugins', select_plugin_directory=lambda: h.source)
        call('plugin.list')
        assert len(ports) == before + 1
        h.port = ports[-1]

        def confirm(details):
            h.details.append(details)
            return h.confirm[0](details)

        h.port.attach_upgrade_confirmation(confirm)

    h.call, h.restart = call, restart
    restart()
    try:
        yield h
    finally:
        h.owner.close()


def install(h):
    preview = h.call('plugin.import.preview', request_id=uuid4().hex)
    installed = h.call('plugin.import.commit', mutation_id=uuid4().hex,
                       preview_id=preview['preview_id'], expected_revision=preview['revision'])
    return h.call('plugin.enable', plugin_id=installed['plugin']['plugin_id'], enabled=True,
                  expected_revision=installed['revision'], mutation_id=uuid4().hex)


def entry(h):
    return h.port._catalog.state.entries[PLUGIN_ID]


def scope(h, row):
    return PageDataScope(workspace_id=h.actor[0].workspace_id, subject_id=h.actor[0].subject_id,
                         plugin_id=row.plugin_id, version=row.version, package_digest=row.package_digest,
                         installation_id=row.installation_id)


def open_page(h, row):
    return h.call('plugin.interactive.open', plugin_id=row.plugin_id, expected_digest=row.package_digest)


def seed(h, row, name):
    opened = open_page(h, row)
    h.call('plugin.interactive.update', instance_id=opened['instance_id'], expected_revision=opened['revision'],
           change={'kind': 'create', 'collection_id': 'stock', 'values': {'name': name, 'count': 3}})
    return opened


def saved(h, row):
    package = h.port._catalog.package(row)
    old_scope = scope(h, row)
    return package, old_scope, h.port._catalog.page_data.read(old_scope, package.page_definitions['legacy'])


def assert_old(h, row, package, old_scope, data):
    assert h.port._catalog.package(row).digest == package.digest
    assert h.port._catalog.page_data.read(old_scope, package.page_definitions['legacy']) == data


def request_upgrade(h, row):
    preview = h.call('plugin.import.preview', request_id=uuid4().hex)
    return {'mutation_id': uuid4().hex, 'expected_revision': preview['revision'],
            'preview_id': preview['preview_id'], 'expected_digest': row.package_digest}


def receipt(h, request):
    return h.call('plugin.mutation.receipt', operation='upgrade.commit', request=request)


def data_projection(opened):
    return {key: opened[key] for key in ('revision', 'records')}


def test_admitted_turn_retains_exact_plugin_version_until_explicit_revoke(local):
    h = local

    def package(version, skill):
        write_package(h.source, version=version, extra={'files': ['page.json', 'skill.md'], 'skills': ['skill.md']})
        (h.source / 'skill.md').write_text(skill, encoding='utf-8')

    package('original-version', 'sealed-original-skill')
    install(h)
    original = entry(h)
    session = h.call('session.create', mutation_id=uuid4().hex, project_id=None, title='Frozen plugin material')['session']
    selection = {'project_id': session['project_id'], 'conversation_id': session['session']['conversation_id']}
    h.call('plugin.selection.update', **selection, expected_revision=0, mutation_id=uuid4().hex, plugin_ids=[PLUGIN_ID])
    binding = h.owner.issue_binding(**selection)
    admitted = binding.capture_plugin_material('general', uuid4().hex, None)
    [ref] = admitted.skill_refs
    [first] = admitted.snapshot.sources
    package('replacement-version', 'new-skill-body')
    h.call('plugin.upgrade.commit', **request_upgrade(h, original))
    latest = binding.capture_plugin_material('general', uuid4().hex, None)
    assert ref not in latest.skill_refs
    assert latest.snapshot.sources[0].plugin_version == 'replacement-version'
    assert binding.current_plugin_material(admitted.loan).sources == (first,)
    assert admitted.loan.packages[0][3] == ((ref, 'skill.md', b'sealed-original-skill'),)

    disabled = h.call('plugin.enable', plugin_id=PLUGIN_ID, enabled=False,
                      expected_revision=h.port._catalog.state.revision, mutation_id=uuid4().hex)
    h.call('plugin.enable', plugin_id=PLUGIN_ID, enabled=True,
           expected_revision=disabled['revision'], mutation_id=uuid4().hex)
    state = h.call('plugin.selection.read', **selection)
    h.call('plugin.selection.update', **selection, expected_revision=state['revision'],
           mutation_id=uuid4().hex, plugin_ids=[PLUGIN_ID])
    assert not binding.current_plugin_material(admitted.loan).sources


@pytest.mark.parametrize('next_version', ['0', 'arbitrary-later-label'])
def test_exact_native_upgrade_copies_subjects_and_replays_after_restart(local, next_version):
    h = local
    install(h)
    old = entry(h)
    old_instance = seed(h, old, 'admin stock')
    old_package, old_scope, old_data = saved(h, old)
    admin = h.actor[0]
    second = FrameworkActor('second', 'workspace', core_admin=True)
    h.actor[0] = second
    seed(h, old, 'separate stock')
    second_package, second_scope, second_data = saved(h, old)
    h.actor[0] = admin

    write_package(h.source, version=next_version)
    candidate = load_package(h.source)
    request = request_upgrade(h, old)
    # The commit must use the picker capture, not these subsequently changed files.
    write_package(h.source, version='not-reviewed')

    def approve(details):
        assert set(details) == {
            'plugin_id', 'display_name', 'previous_version', 'previous_digest',
            'next_version', 'next_digest', 'added_features', 'retained_features',
            'removed_features', 'expected_revision',
        }
        assert details['plugin_id'] == PLUGIN_ID
        assert details['previous_digest'] == old.package_digest
        assert details['next_digest'] == candidate.digest
        assert details['next_version'] == next_version
        assert details['expected_revision'] == request['expected_revision']
        # A different thread must be able to enter the real owner during native wait.
        reads = []
        worker = Thread(target=lambda: reads.append(h.call('plugin.list')), daemon=True)
        worker.start()
        worker.join(timeout=2)
        assert not worker.is_alive()
        assert len(reads) == 1
        return True

    h.confirm[0] = approve
    response = h.call('plugin.upgrade.commit', **request)
    assert response['status'] == 'upgraded'
    assert response['plugin']['enabled'] is True
    assert response['plugin']['package_digest'] == candidate.digest
    new = entry(h)
    assert new.installation_id != old.installation_id
    assert len(new.upgrade_lineage) == 1
    link = new.upgrade_lineage[0]
    assert (link.previous_digest, link.next_digest) == (old.package_digest, candidate.digest)
    assert link.approved_subject_id == admin.subject_id
    assert link.expected_revision == request['expected_revision']
    assert 'installation_id' not in response['plugin']
    assert 'upgrade_lineage' not in response['plugin']
    assert data_projection(open_page(h, new)) == old_data
    assert_old(h, old, old_package, old_scope, old_data)
    with pytest.raises(FrameworkError, match='plugin_interactive_instance_unavailable'):
        h.call('plugin.interactive.update', instance_id=old_instance['instance_id'],
               expected_revision=old_data['revision'],
               change={'kind': 'create', 'collection_id': 'stock', 'values': {'name': 'stale'}})

    h.actor[0] = second
    assert data_projection(open_page(h, new)) == second_data
    assert_old(h, old, second_package, second_scope, second_data)
    h.actor[0] = admin
    encoded = json.loads(h.port._catalog.page_data._path.read_text(encoding='utf-8'))
    assert set(encoded['pages'][old_scope.key()]['scope']) == {
        'workspace_id', 'subject_id', 'plugin_id', 'version', 'package_digest', 'installation_id',
    }
    assert receipt(h, request) == {'status': 'committed'}
    h.confirm[0] = lambda details: pytest.fail('receipt replay opened a modal')
    page_bytes = h.port._catalog.page_data._path.read_bytes()
    assert h.call('plugin.upgrade.commit', **request) == response
    assert h.port._catalog.page_data._path.read_bytes() == page_bytes
    h.restart()
    h.port.attach_upgrade_confirmation(None)
    assert h.call('plugin.upgrade.commit', **request) == response
    assert len(h.details) == 1
    assert data_projection(open_page(h, entry(h))) == old_data
    assert_old(h, old, old_package, old_scope, old_data)
    h.actor[0] = second
    assert data_projection(open_page(h, entry(h))) == second_data


@pytest.mark.parametrize('digest_source', ['older', 'candidate'])
def test_old_expected_digest_is_exact_not_a_version_order(local, digest_source):
    h = local
    install(h)
    old = entry(h)
    seed(h, old, 'kept')
    package, old_scope, data = saved(h, old)
    write_package(h.source, version='older')
    older_digest = load_package(h.source).digest
    write_package(h.source, version='candidate')
    candidate_digest = load_package(h.source).digest
    request = request_upgrade(h, old)
    request['expected_digest'] = older_digest if digest_source == 'older' else candidate_digest
    with pytest.raises(FrameworkError, match='plugin_revision_conflict'):
        h.call('plugin.upgrade.commit', **request)
    assert not h.details
    assert entry(h) == old
    assert_old(h, old, package, old_scope, data)


@pytest.mark.parametrize('invalidation', ['actor', 'revision', 'preview'])
def test_native_wait_rechecks_actor_revision_and_preview(local, invalidation):
    h = local
    install(h)
    old = entry(h)
    seed(h, old, 'kept')
    package, old_scope, data = saved(h, old)
    admin = h.actor[0]
    write_package(h.source, version='candidate')
    request = request_upgrade(h, old)

    def approve(details):
        if invalidation == 'actor':
            h.actor[0] = FrameworkActor('another-admin', 'workspace', core_admin=True)
        elif invalidation == 'revision':
            h.call('plugin.enable', plugin_id=PLUGIN_ID, enabled=False,
                   expected_revision=request['expected_revision'], mutation_id=uuid4().hex)
        else:
            h.port._previews.clear()
        return True

    h.confirm[0] = approve
    error = {'actor': 'plugin_access_denied', 'revision': 'plugin_revision_conflict',
             'preview': 'plugin_preview_expired'}[invalidation]
    with pytest.raises(FrameworkError, match=error):
        h.call('plugin.upgrade.commit', **request)
    h.actor[0] = admin
    assert entry(h).package_digest == old.package_digest
    assert receipt(h, request) == {'status': 'unknown'}
    assert_old(h, old, package, old_scope, data)


def test_admin_only_same_id_and_no_renderer_consent(local):
    h = local
    install(h)
    old = entry(h)
    write_package(h.source, version='candidate')
    request = request_upgrade(h, old)
    admin = h.actor[0]
    h.actor[0] = FrameworkActor(admin.subject_id, admin.workspace_id, core_admin=False)
    with pytest.raises(FrameworkError, match='plugin_access_denied'):
        h.call('plugin.upgrade.commit', **request)
    h.actor[0] = admin
    for extra in ({'confirmed': True}, {'actor': 'admin'}, {'plugin_id': PLUGIN_ID}):
        with pytest.raises(FrameworkError, match='request_invalid'):
            h.call('plugin.upgrade.commit', **request, **extra)
    write_package(h.source, version='candidate', plugin_id='fixture.other')
    wrong_id = request_upgrade(h, old)
    with pytest.raises(FrameworkError, match='plugin_not_found'):
        h.call('plugin.upgrade.commit', **wrong_id)
    assert not h.details
    assert entry(h) == old


def test_import_duplicate_refusal_and_reinstall_do_not_inherit(local):
    h = local
    install(h)
    old = entry(h)
    seed(h, old, 'old installation')
    package, old_scope, data = saved(h, old)
    preview = h.call('plugin.import.preview', request_id=uuid4().hex)
    with pytest.raises(FrameworkError, match='plugin_exists'):
        h.call('plugin.import.commit', mutation_id=uuid4().hex, expected_revision=preview['revision'],
               preview_id=preview['preview_id'])
    unchanged = request_upgrade(h, old)
    with pytest.raises(FrameworkError, match='plugin_upgrade_unchanged'):
        h.call('plugin.upgrade.commit', **unchanged)
    h.call('plugin.remove', plugin_id=PLUGIN_ID, expected_revision=h.port._catalog.state.revision,
           mutation_id=uuid4().hex, confirm_internal_only=True)
    install(h)
    fresh = entry(h)
    assert fresh.package_digest == old.package_digest
    assert fresh.installation_id != old.installation_id
    assert fresh.upgrade_lineage == ()
    assert data_projection(open_page(h, fresh)) == {'revision': 0, 'records': []}
    assert_old(h, old, package, old_scope, data)
    assert not h.details


@pytest.mark.parametrize('invalid', ['field_type', 'required_field', 'schema'])
def test_incompatible_data_or_schema_preserves_old_registration_and_scope(local, invalid):
    h = local
    install(h)
    old = entry(h)
    seed(h, old, 'kept')
    package, old_scope, data = saved(h, old)
    page = definition()
    extra = {}
    if invalid == 'field_type':
        page['collections'][0]['fields'][0]['kind'] = 'number'
    elif invalid == 'required_field':
        page['collections'][0]['fields'].append(
            {'id': 'new', 'label': 'New', 'kind': 'text', 'required': True})
    else:
        extra.update(extension_api_version=1, data_schema_version=2)
    write_package(h.source, version='candidate', page=page, extra=extra)
    request = request_upgrade(h, old)
    error = 'plugin_data_schema_unsupported' if invalid == 'schema' else 'plugin_upgrade_data_incompatible'
    with pytest.raises(FrameworkError, match=error):
        h.call('plugin.upgrade.commit', **request)
    assert not h.details
    assert entry(h) == old
    assert_old(h, old, package, old_scope, data)
    h.restart()
    assert entry(h) == old
    assert_old(h, old, package, old_scope, data)


@pytest.mark.parametrize('answer', [False, 1])
def test_denial_is_dedicated_and_has_no_prepare_write(local, answer):
    h = local
    install(h)
    old = entry(h)
    seed(h, old, 'kept')
    package, old_scope, data = saved(h, old)
    before = h.port._catalog.page_data._path.read_bytes()
    write_package(h.source, version='candidate')
    request = request_upgrade(h, old)
    h.confirm[0] = lambda details: answer
    with pytest.raises(FrameworkError, match='plugin_upgrade_cancelled'):
        h.call('plugin.upgrade.commit', **request)
    assert h.port._catalog.page_data._path.read_bytes() == before
    assert receipt(h, request) == {'status': 'unknown'}
    assert entry(h) == old
    h.restart()
    assert_old(h, old, package, old_scope, data)


@pytest.mark.parametrize('boundary', ['before', 'after'])
def test_page_stage_fault_is_known_not_committed_and_preserves_old(local, monkeypatch, boundary):
    h = local
    install(h)
    old = entry(h)
    seed(h, old, 'kept')
    package, old_scope, data = saved(h, old)
    write_package(h.source, version='candidate')
    request = request_upgrade(h, old)
    original = interactive_data._atomic_write_bytes

    def fail(path, encoded, **kwargs):
        if kwargs.get('stage') == 'workbench.plugin.page_data.upgrade':
            if boundary == 'after':
                original(path, encoded, **kwargs)
            raise OSError('injected page staging boundary')
        return original(path, encoded, **kwargs)

    with monkeypatch.context() as fault:
        fault.setattr(interactive_data, '_atomic_write_bytes', fail)
        with pytest.raises(FrameworkError, match='plugin_upgrade_not_committed'):
            h.call('plugin.upgrade.commit', **request)
    assert entry(h) == old
    assert receipt(h, request) == {'status': 'unknown'}
    assert_old(h, old, package, old_scope, data)
    h.restart()
    assert entry(h) == old
    assert data_projection(open_page(h, old)) == data
    assert_old(h, old, package, old_scope, data)


@pytest.mark.parametrize('boundary', ['before', 'after'])
def test_catalog_fault_requires_receipt_recovery_without_rollback_or_replay(local, monkeypatch, boundary):
    h = local
    install(h)
    old = entry(h)
    seed(h, old, 'kept')
    package, old_scope, data = saved(h, old)
    write_package(h.source, version='candidate')
    candidate = load_package(h.source)
    request = request_upgrade(h, old)
    original = catalog._atomic_write_bytes

    def fail(path, encoded, **kwargs):
        if kwargs.get('stage') == 'workbench.plugin.catalog':
            if boundary == 'after':
                original(path, encoded, **kwargs)
            raise OSError('injected catalog boundary')
        return original(path, encoded, **kwargs)

    with monkeypatch.context() as fault:
        fault.setattr(catalog, '_atomic_write_bytes', fail)
        with pytest.raises(FrameworkError, match='plugin_result_unknown'):
            h.call('plugin.upgrade.commit', **request)
        with pytest.raises(FrameworkError, match='plugin_catalog_unavailable'):
            h.call('plugin.list')
        assert h.port._catalog.page_data.read(old_scope, package.page_definitions['legacy']) == data
    h.confirm[0] = lambda details: pytest.fail('recovery must not reopen confirmation')
    h.restart()
    assert_old(h, old, package, old_scope, data)
    if boundary == 'before':
        assert entry(h) == old
        assert receipt(h, request) == {'status': 'unknown'}
        assert data_projection(open_page(h, old)) == data
    else:
        assert entry(h).package_digest == candidate.digest
        assert receipt(h, request) == {'status': 'committed'}
        h.port.attach_upgrade_confirmation(None)
        replay = h.call('plugin.upgrade.commit', **request)
        assert replay['status'] == 'upgraded'
        assert replay['plugin']['package_digest'] == candidate.digest
        assert data_projection(open_page(h, entry(h))) == data
    assert len(h.details) == 1


@pytest.mark.parametrize('following, expected_enabled', [
    (['fixture.read'], True),
    ([], True),
    (['fixture.read', 'fixture.write'], False),
])
def test_permissions_diff_retains_or_disables_desired_state(local, monkeypatch, following, expected_enabled):
    h = local
    monkeypatch.setattr(h.owner, '_feature', lambda actor, feature: True)
    write_package(h.source, extra={'extension_api_version': 1, 'requested_features': ['fixture.read']})
    install(h)
    old = entry(h)
    seed(h, old, 'kept')
    package, old_scope, data = saved(h, old)
    write_package(h.source, version='candidate',
                  extra={'extension_api_version': 1, 'requested_features': following})
    request = request_upgrade(h, old)
    response = h.call('plugin.upgrade.commit', **request)
    assert response['plugin']['enabled'] is expected_enabled
    details = h.details[0]
    assert details['added_features'] == sorted({'feature:' + item for item in following} - {'feature:fixture.read'})
    assert details['removed_features'] == sorted({'feature:fixture.read'} - {'feature:' + item for item in following})
    assert_old(h, old, package, old_scope, data)
    new = entry(h)
    assert h.port._catalog.page_data.read(scope(h, new), package.page_definitions['legacy']) == data


@pytest.mark.parametrize('kind, expected', [
    ('plugin', 'plugin_dependency_missing'),
    ('component', 'plugin_dependency_component_owner_unavailable'),
])
def test_blocked_mandatory_dependency_never_prompts_or_commits(local, kind, expected):
    h = local
    install(h)
    old = entry(h)
    seed(h, old, 'kept')
    package, old_scope, data = saved(h, old)
    write_package(h.source, version='candidate', extra={
        'extension_api_version': 1,
        'dependencies': [{'dependency_id': 'needed', 'kind': kind, 'ref_id': 'fixture.missing'}],
    })
    request = request_upgrade(h, old)
    with pytest.raises(FrameworkError, match=expected):
        h.call('plugin.upgrade.commit', **request)
    assert not h.details
    assert entry(h) == old
    assert receipt(h, request) == {'status': 'unknown'}
    assert_old(h, old, package, old_scope, data)


def test_permission_diff_keeps_page_scopes_distinct():
    # Pure projection test; no synthetic package is admitted to a real catalog.
    def package(page_id):
        return SimpleNamespace(
            manifest=SimpleNamespace(requested_features=('fixture.read',), tool_packages=(), mcp_configs=(), lifecycle=(), dependencies=(),
                                     pages=(SimpleNamespace(page_id=page_id, required_features=('fixture.read',)),)),
            page_definitions={}, files={})

    old = PluginConversationPort._upgrade_requirements(package('first'))
    new = PluginConversationPort._upgrade_requirements(package('second'))
    assert new - old == {'page:second:feature:fixture.read'}
    assert old - new == {'page:first:feature:fixture.read'}
    assert old & new == {'feature:fixture.read'}


def test_mcp_upgrade_requires_fresh_live_pin_and_never_carries_an_admission(local):
    h = local
    install(h)
    old = entry(h)
    seed(h, old, 'kept through exact pin upgrade')
    old_package, old_scope, old_data = saved(h, old)
    dependency = dict(kind='mcp', dependency_id='sequence', ref_id='user.tools.fixture', version='one')
    extra = {'extension_api_version': 1, 'dependencies': [dependency]}
    write_package(h.source, version='candidate', extra=extra)
    unpinned = request_upgrade(h, old)
    with pytest.raises(FrameworkError, match='plugin_dependency_mcp_owner_unavailable'):
        h.call('plugin.upgrade.commit', **unpinned)
    assert not h.details
    assert 'resource_sha256' not in load_package(h.source).manifest.model_dump(mode='json')['dependencies'][0]

    dependency['resource_sha256'] = 'd' * 64
    write_package(h.source, version='candidate', extra=extra)
    current = [(8, 2)]
    observation = []
    exact = ('user.tools.fixture', 'one', 'd' * 64)

    def native_pin(*pin):
        observation.append(pin)
        return current[0] if pin == exact else None

    def approve_after_withdraw_and_restore(details):
        assert details['added_features'] == ['sequence:mcp:' + ':'.join(exact)]
        current[0] = (10, 2)
        return True

    request = request_upgrade(h, old)
    h.confirm[0] = approve_after_withdraw_and_restore
    with h.port.native_requirements(None, lambda: None, mcp_current=native_pin):
        with pytest.raises(FrameworkError, match='plugin_revision_conflict'):
            h.call('plugin.upgrade.commit', **request)
    assert observation == [exact, exact]
    assert entry(h) == old and receipt(h, request) == {'status': 'unknown'}
    assert_old(h, old, old_package, old_scope, old_data)

    h.confirm[0] = lambda _: True
    with h.port.native_requirements(None, lambda: None, mcp_current=native_pin):
        result = h.call('plugin.upgrade.commit', **request)
    newer = entry(h)
    assert result['status'] == 'upgraded' and result['plugin']['enabled'] is False
    assert newer.installation_id != old.installation_id and newer.activation_id != old.activation_id
    with h.port.native_requirements(None, lambda: None, mcp_current=native_pin):
        h.call('plugin.enable', plugin_id=PLUGIN_ID, enabled=True, expected_revision=result['revision'], mutation_id=uuid4().hex)
    newer = entry(h)
    with pytest.raises(FrameworkError, match='plugin_dependency_mcp_owner_unavailable'):
        open_page(h, newer)
    with h.port.native_requirements(None, lambda: None, mcp_current=native_pin):
        reopened = open_page(h, newer)
        assert data_projection(reopened) == old_data
    current[0] = (10, 4)  # The Workbench preference changed and was enabled again.
    with h.port.native_requirements(None, lambda: None, mcp_current=native_pin):
        with pytest.raises(FrameworkError, match='plugin_interactive_instance_unavailable'):
            h.call('plugin.interactive.update', instance_id=reopened['instance_id'], expected_revision=reopened['revision'],
                   change={'kind': 'create', 'collection_id': 'stock', 'values': {'name': 'stale'}})


@pytest.mark.parametrize('changed', ['skill', 'tool_group', 'channel'])
def test_dependency_authority_changes_while_upgrade_confirmation_is_open(local, changed):
    h = local
    install(h)
    old = entry(h)
    seed(h, old, 'keep original after dependency drift')
    package, old_scope, data = saved(h, old)
    kinds = {'skill': 'user.tools.fixture', 'tool_group': 'workbench.tools.schedule', 'channel': 'fixture.connector'}
    write_package(h.source, version='candidate', extra={'extension_api_version': 1, 'dependencies': [
        {'dependency_id': kind, 'kind': kind, 'ref_id': ref, 'version': '1'} for kind, ref in kinds.items()]})
    upgrade = request_upgrade(h, old)
    generation = {kind: 1 for kind in kinds}

    def approve(_):
        generation[changed] += 2
        return True

    h.confirm[0] = approve
    with h.port.native_requirements(None, lambda: (1, 1, generation['channel'], {'fixture.connector': '1'}),
            sequence_current=lambda kind, ref, version: ('1', 'a' * 64, generation[kind], 0)):
        with pytest.raises(FrameworkError, match='plugin_revision_conflict'):
            h.call('plugin.upgrade.commit', **upgrade)
    assert entry(h) == old and receipt(h, upgrade) == {'status': 'unknown'}
    assert_old(h, old, package, old_scope, data)
