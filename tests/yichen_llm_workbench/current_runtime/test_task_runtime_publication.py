import pytest

from core.yichen_llm_workbench.contracts import JobRequest, Operation
from core.yichen_llm_workbench.v2.shared_channel_state import SharedChannelStateError

from ..channel_fixture import apply_fixture_channel, publish_fixture_channels, refresh_fixture_channels
from .current_kernel_fixture import current_kernel_fixture
from .test_current_task_flow import response


def test_beichen_dispatch_consumes_only_published_credentials(tmp_path, monkeypatch):
    with current_kernel_fixture(tmp_path, monkeypatch, lambda _request: response(), sidecar_facade=True) as fixture:
        kernel, runtime = fixture.kernel, fixture.sidecar
        store = kernel.credential_store

        def forbid_catalog_io(*_args):
            raise AssertionError("existing dispatch must not reread canonical credentials")

        binding = kernel._provider_routes[0].private_route_binding
        job = JobRequest.model_construct(job_id="fixture-dispatch", step_id="one", operation=Operation.CHAT,
            channel_id=binding.channel_id, model_id=binding.model_id,
            definition_fingerprint=binding.definition_fingerprint)
        with monkeypatch.context() as patch:
            patch.setattr(store.store, "load_registered_channels", forbid_catalog_io)
            assert kernel._provider_credentials_current(job)

        before = store.snapshot()
        saved = apply_fixture_channel(runtime, {
            "expected_revision": before.catalog_revision,
            "mutation": {"mutation_kind": "set_credential", "channel_id": binding.channel_id,
                         "expected_credential_generation": binding.credential_generation,
                         "credential_value": "other-fixture-secret"},
        }, refresh=False)
        # Borrower has not published the new credential, and the live host
        # grant now rejects the old physical route before the provider call.
        frozen = store.channel_for_dispatch(binding.channel_id)
        kernel._admitted_provider_routes[job.job_id] = (kernel._provider_routes[0], frozen)
        old_grant = store.grant_for_dispatch(frozen)
        with pytest.raises(SharedChannelStateError, match="revoked"):
            with store.fence.effect_permit(runtime._roots.channel_permit_root, binding.channel_id,
                                           frozen.max_concurrent, old_grant, timeout_seconds=1):
                pytest.fail("revoked credential reached a physical permit")
        assert store.snapshot() == before
        status = refresh_fixture_channels(runtime)
        assert status["catalog_revision"] == saved["catalog"]["snapshot"]["catalog_revision"]
        assert not kernel._provider_credentials_current(job) and not fixture.calls


def test_recovering_host_fence_keeps_cached_models_without_repair(tmp_path, monkeypatch):
    with current_kernel_fixture(tmp_path, monkeypatch, lambda _request: response(), sidecar_facade=True) as fixture:
        runtime, reader = fixture.sidecar, fixture.kernel._provider_catalog_authority
        before = reader.snapshot()
        publish_fixture_channels(runtime, status="unavailable")
        assert refresh_fixture_channels(runtime) == "llm.workbench.channels.unavailable"
        assert reader.snapshot() == before and not fixture.calls
