import pytest

from core.beichen_hub.native_frontend import NativeFrontendSettingsStore
from core.beichen_hub.model_roles import ModelRoleSettings


def test_tts_only_update_without_primary_is_rejected_before_activation_or_persistence(tmp_path):
    path = tmp_path / "roles.json"
    routes = [{"channel_id": "gpt_sovits_minimal", "model_id": "gpt_sovits_minimal_v2proplus",
               "operations": ["text_to_speech"], "enabled": True, "selectable": True, "credential_ready": True}]
    activated = []
    settings = ModelRoleSettings(path, lambda: routes)
    facade = NativeFrontendSettingsStore(path, lambda: routes, lambda value: activated.append(value), role_settings=settings)
    assert facade.get()["roles"]["primary_chat"] is None
    with pytest.raises(ValueError, match=r"^A primary chat model is required\.$"):
        facade.update_roles({"tts": {"enabled": True, "channel_id": "gpt_sovits_minimal", "model_id": "gpt_sovits_minimal_v2proplus"}})
    assert activated == []
    assert not path.exists()
