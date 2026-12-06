"""Project files are accessible only inside their original, active managed Skill child."""
import json
import re

from core.shared.project_skill_file_wire import ACTION, PACKAGE, ScopedRead
from ..capabilities.provider import CapabilityRegistration
from ..capabilities.tool_package_contracts import ToolBindingKind
from ..contracts import CapabilityDefinition, CapabilitySideEffect
from ..errors import HubRuntimeError
from .caller_access import CallerAccessTarget
from .project_navigation_owner import _registration


def _deny():
    raise ValueError("Project Skill child authority unavailable")


def _project_material(app, context):
    service, author = app.managed_skill_owner.service, app.tool_package_author
    req = service.current_skill_material(context)
    if not re.fullmatch(re.escape(PACKAGE) + "[a-f0-9]{32}", req.binding_ref):
        _deny()
    with author._lock:
        head = author.read_current_owned_head(req.binding_ref, ToolBindingKind.SKILL)
        if (head is None or head.candidate_id != req.skill_candidate_id
                or head.definition.binding.version != req.version
                or head.definition.binding.definition_hash != req.sha256):
            _deny()
        rows = author._read("""SELECT operations.operation_id, result_json FROM versions JOIN operations
            USING(operation_id) WHERE registration_id=? AND operations.action='register'""",
            (head.registration_id,))
        if len(rows) != 1 or not re.fullmatch("project-navigation:[a-f0-9]{64}", rows[0][0]):
            _deny()
        result = json.loads(rows[0][1])
        source = result["project_navigation_source"]
        proof = _registration(result, rows[0][0].split(":")[1])
        if (PACKAGE + source["plugin_id"] != req.binding_ref or head.revision != proof.registration_revision
                or proof.skill.content_pin != author.binding_hash(head.definition, head.manifest)):
            _deny()
    return req, head, source, proof


class ProjectFileReader:
    provider_id = "beichen.sequence.project_skill_files"

    def __init__(self, application, bridge):
        self.application, self.bridge = application, bridge

    def load(self):
        return (CapabilityRegistration(definition=CapabilityDefinition(
            capability_id=self.provider_id, llm_name="beichen_project_skill_files",
            description="In this active local project navigation Skill only, list its directory grants (roots), "
                        "list one relative directory, or read a UTF-8 file. No commands or package resource access.",
            input_schema={"type":"object", "properties":{
                "action":{"enum":["roots","list","read"]}, "grant_ref":{"type":"string"},
                "path":{"type":"string","maxLength":1024}, "offset":{"type":"integer","minimum":0},
                "limit":{"type":"integer","minimum":1,"maximum":60}}, "required":["action"],"additionalProperties":False},
            output_schema={"type":"object"}, side_effect=CapabilitySideEffect.READ, strict=False), handler=self),)

    def execute(self, arguments, context):
        try:
            app = self.application()
            args = ACTION.validate_python(arguments)
            service = app.managed_skill_owner.service
            access, author = app.sequence_resources_access, app.tool_package_author
            req, head, source, proof = _project_material(app, context)
            target = CallerAccessTarget(kind="skill", id=req.binding_ref)

            def live():
                # Monotonic registration revisions prevent replacement/reinstall
                # from resurrecting this read. Hold no owner locks across IPC.
                return (service.current_skill_material(context) == req and access.allows("beichen", target, "use")
                        and app.managed_skill_owner.allows_current_use(head.definition, context)
                        and author.read_current_owned_head(req.binding_ref, ToolBindingKind.SKILL) == head)

            if not live() or context.begin_effect() is not None:
                _deny()
            # The child has no desktop callback of its own. Only its actual
            # immediate parent may own one; never borrow a current or ancestor route.
            parent = service.original_monitoring_record(context.run_id).managed_child_binding.parent_run_id
            packet = ScopedRead(owner_person_id=source["owner_person_id"], workspace_id=source["workspace_id"],
                                registration=proof, arguments=args)
            reply = self.bridge.read_project_skill_files(parent, packet.model_dump(mode="json"))
            if not live() or not isinstance(reply, dict):
                _deny()
            return reply
        except (ValueError, TypeError, KeyError, AttributeError, OSError, RuntimeError, HubRuntimeError):
            raise HubRuntimeError("HUB-PROJECT-SKILL-FILE-DENIED", "Project Skill file access unavailable.") from None
