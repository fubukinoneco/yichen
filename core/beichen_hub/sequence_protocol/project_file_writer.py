from contextlib import contextmanager
from hashlib import sha256
import os

from core.shared.project_skill_file_wire import CREATE_CAPABILITY, CreateText
from core.shared.project_skill_rendezvous import publication_barrier
from ..capabilities.provider import CapabilityRegistration
from ..contracts import CapabilityDefinition, CapabilitySideEffect
from ..errors import HUB_CAPABILITY_EXECUTION_UNCERTAIN, HubRuntimeError
from ..governance import BEICHEN_SOFTWARE_PRINCIPAL
from .project_file_reader import _deny, _project_material
from .project_file_write_authority import hold_original_child


class ProjectFileWriter:
    provider_id = CREATE_CAPABILITY

    def __init__(self, application, bridge):
        self.application, self.bridge = application, bridge

    def load(self):
        if os.name != "nt":
            return ()
        return (CapabilityRegistration(definition=CapabilityDefinition(capability_id=self.provider_id,
            llm_name="beichen_project_skill_create_text", description="Create one new UTF-8 text file in this active "
            "local project Skill's read_write directory. Never overwrite or execute a file.",
            input_schema=CreateText.model_json_schema(), output_schema={"type":"object"}, strict=False,
            side_effect=CapabilitySideEffect.WRITE), handler=self),)

    def execute(self, arguments, context):
        sent = False
        try:
            staged = CreateText.model_validate(arguments)
            data = staged.content.encode()
            # The private sidecar request still uses the original frame ceiling.
            if len(data) > 32 * 1024 or b"\0" in data:
                _deny()
            app = self.application()
            *_, registration = _project_material(app, context)
            def original():
                return hold_original_child(app, context, registration=registration, staged=staged)
            with original() as (source, principal, binding, check):
                check()
                issuer = {"software":principal == BEICHEN_SOFTWARE_PRINCIPAL, "principal":principal.principal_id,
                          "revision":binding.governance_revision or 1}
                packet = {"owner_person_id":source["owner_person_id"], "workspace_id":source["workspace_id"],
                    "arguments":staged.model_dump(mode="json"), "registration":registration.model_dump(mode="json")}
            @contextmanager
            def final():
                with original() as (live_source, live, live_binding, check):
                    if (live_source != source or live != principal or live_binding != binding):
                        _deny()
                    yield check()
            with publication_barrier(final) as gate:
                sent = True
                result = self.bridge.create_project_skill_file(binding.parent_run_id, packet, issuer, gate)
            expected = {"created":True, "path":staged.path, "size_bytes":len(data), "sha256":sha256(data).hexdigest()}
            if result == {"state":"denied"}:
                sent = False
            if result != expected:
                _deny()
            return expected
        except Exception:
            if sent:
                raise HubRuntimeError(HUB_CAPABILITY_EXECUTION_UNCERTAIN, "Project file creation outcome unknown.") from None
            raise HubRuntimeError("HUB-PROJECT-SKILL-FILE-DENIED", "Project Skill creation denied.") from None
