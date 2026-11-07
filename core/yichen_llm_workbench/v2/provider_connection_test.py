from __future__ import annotations

from core.shared.model_connection_test import (
    CONNECTION_TEST_TIMEOUT_SECONDS,
    ConnectionTestUnavailable,
    require_connection_output,
)

from ..contracts import ChannelConfig, JobRequest, Operation, RuntimeConfig
from ..providers import ProviderClient, adapter_supported_operations
from .credential_store import CredentialStoreError
from .provider_management import ProviderCatalogAuthority


def prepare_provider_connection_test(authority: ProviderCatalogAuthority, channel_id: str, model_id: str):
    snapshot = authority.snapshot()
    projection = next((item for item in snapshot.channels if item.channel.channel_id == channel_id), None)
    draft = projection.channel if projection else None
    model = next((item for item in draft.models if item.model_id == model_id), None) if draft else None
    if projection is None or model is None:
        raise ConnectionTestUnavailable("model_not_found")
    if draft.adapter == "llama_cpp":
        raise ConnectionTestUnavailable("bounded_local_test_unavailable", unsupported=True)
    operation = {"chat": Operation.CHAT, "vision": Operation.CHAT, "embedding": Operation.EMBEDDING,
                 "rerank": Operation.RERANK}.get(draft.channel_role)
    if operation is None or operation not in model.operations:
        code = "audio_sample_required" if draft.channel_role == "speech_to_text" else "operation_unsupported"
        raise ConnectionTestUnavailable(code, unsupported=True)
    if operation not in adapter_supported_operations(draft.adapter):
        raise ConnectionTestUnavailable("operation_unsupported", unsupported=True)
    secret = ""
    if projection.credential is not None:
        if not projection.credential.credential_present:
            raise ConnectionTestUnavailable("credential_missing")
        try:
            secret = authority.credential_store.resolve_for_provider(
                projection.credential.credential_ref,
                expected_generation=projection.credential.generation,
            ).get_secret_value()
        except CredentialStoreError:
            raise ConnectionTestUnavailable("credential_missing") from None
    channel = ChannelConfig.model_validate({**draft.model_dump(mode="json"), "enabled": True, "api_key": secret})
    test_input = {
        Operation.CHAT: {"messages": [{"role": "user", "content": "Reply OK."}]},
        Operation.EMBEDDING: {"texts": ["OK"]},
        Operation.RERANK: {"query": "OK", "documents": ["OK"]},
    }[operation]
    request = JobRequest(job_id="connection-test", step_id="connection-test", channel_id=channel_id,
                         model_id=model_id, operation=operation, input=test_input,
                         parameters={"features": {"thinking": False}} if draft.adapter == "ollama" else {})

    def call() -> None:
        client = ProviderClient(channel, RuntimeConfig(
            request_timeout_seconds=CONNECTION_TEST_TIMEOUT_SECONDS,
            generation_read_timeout_seconds=CONNECTION_TEST_TIMEOUT_SECONDS, max_retries=0,
        ))
        try:
            # Do not carry saved generation options/tools into a connection probe.
            output = client.execute(request, model.model_copy(update={"default_parameters": {}}))
            require_connection_output(operation.value, output.get("data"))
        finally:
            client.close()

    return operation.value, call
