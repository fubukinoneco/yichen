"""Fixed names shared by the native Workbench adapters and Sequence."""

WORKBENCH_CONTROL_GROUP = "beichen.tools.workbench_control"
WORKBENCH_HEADLESS_TASK_GROUP = f"{WORKBENCH_CONTROL_GROUP}.headless_tasks"
WORKBENCH_SCHEDULE_GROUP = "workbench.tools.schedule"
WORKBENCH_CONTROL_GUIDE_ID = "yichen.workbench.use_guide"
WORKBENCH_CONVERSATION_RESOURCE = "conversation"
BEICHEN_CONTROL_GATEWAY = "beichen.workbench.control"
BEICHEN_CONTROL_INVOKE = "host.conversation.beichen_control"
BEICHEN_CONTROL_CURRENT = "conversation.framework.beichen_control.current"
SEQUENCE_CONTROL_ACCESS = "conversation.framework.sequence_control.access"
WORKBENCH_HEADLESS_TASK_ACTIONS = frozenset({"task_list", "task_get", "task_cancel", "task_logs"})


def workbench_control_package_id(action):
    if action in WORKBENCH_HEADLESS_TASK_ACTIONS:
        return WORKBENCH_HEADLESS_TASK_GROUP
    return WORKBENCH_SCHEDULE_GROUP if action.startswith("schedule_") else WORKBENCH_CONTROL_GROUP


def _object(properties, required=()):
    return {"type": "object", "properties": properties, "required": list(required), "additionalProperties": False}


_ID = {"type": "string", "pattern": "^[a-f0-9]{32}$"}
_EPOCH = {"type": "integer", "minimum": 0, "maximum": 2**53 - 1}
_TIME = {"type": "integer", "minimum": 0, "maximum": 253402300799999}
_NULL_ID = {"anyOf": [_ID, {"type": "null"}]}
_TEXT = {"type": "string", "minLength": 1, "maxLength": 24576}
_TITLE = {"type": "string", "minLength": 1, "maxLength": 128}
_TARGET = {"project_id": _ID, "conversation_id": _ID, "owner_epoch": _EPOCH}
_STOP = {**_TARGET, "expected_turn_id": _ID, "expected_turn_epoch": _ID}
_REVISION = {"type": "integer", "minimum": 1, "maximum": 2**53 - 1}
_SCHEDULE = {"schedule_id": _ID, "expected_revision": _REVISION}
_CALENDAR = {"kind": {"const": "calendar"}, "timezone": {"type": "string", "minLength": 1, "maxLength": 128},
             "local_time": {"type": "string", "pattern": "^(?:[01][0-9]|2[0-3]):[0-5][0-9]$"}}
_DAY = {"type": "integer", "minimum": 1, "maximum": 31}
_TASK_REF = {"type": "string", "pattern": "^task:[0-9a-f]{64}$"}
_TASK_LOCAL_ID = {"type": "string", "pattern": "^batk_[0-9a-f]{32}$"}
_TASK_PAGE = {
    "cursor": {"type": "string", "pattern": "^cursor:[0-9a-f]{64}:[0-9a-f]{64}$"},
    "limit": {"type": "integer", "minimum": 1, "maximum": 12},
}


def _task_target(fields=None, required=()):
    return {
        **_object({"execution_ref": _TASK_REF, "local_task_id": _TASK_LOCAL_ID, **(fields or {})}, required),
        "oneOf": [{"required": ["execution_ref"]}, {"required": ["local_task_id"]}],
    }


def _calendar(frequency, **extra):
    properties = {**_CALENDAR, "frequency": {"const": frequency}, **extra}
    return _object(properties, properties)


_DEFINITION = _object({
    "title": _TITLE, "prompt": _TEXT,
    "model_option_ref": {"type": ["string", "null"], "minLength": 1, "maxLength": 256},
    "target": {"oneOf": [
        _object({"kind": {"const": "existing_conversation"}, "project_id": _ID, "conversation_id": _ID},
                ("kind", "project_id", "conversation_id")),
        _object({"kind": {"const": "new_conversation"}, "project_id": _NULL_ID}, ("kind",)),
    ]},
    "timing": {"oneOf": [
        _object({"kind": {"const": "after"}, "delay_seconds": {"type": "integer", "minimum": 1,
                 "maximum": _TIME["maximum"] // 1000}}, ("kind", "delay_seconds")),
        _object({"kind": {"const": "once"}, "at_unix_ms": _TIME}, ("kind", "at_unix_ms")),
        _object({"kind": {"const": "interval"}, "start_unix_ms": _TIME,
                 "interval_seconds": {"type": "integer", "minimum": 60}}, ("kind", "start_unix_ms", "interval_seconds")),
        _calendar("daily"), _calendar("weekly", weekdays={"type": "array", "minItems": 1, "maxItems": 7,
            "uniqueItems": True, "items": {"type": "integer", "minimum": 0, "maximum": 6}}),
        _calendar("monthly", day=_DAY), _calendar("yearly", day=_DAY, month={"type": "integer", "minimum": 1, "maximum": 12}),
    ]},
    "missed_policy": {"enum": ["skip", "latest"]}, "enabled": {"type": "boolean"},
}, ("title", "prompt", "target", "timing"))


def action_schema(action, *, beichen=False):
    from copy import deepcopy

    def page_fields(limit):
        return {"after": _NULL_ID, "limit": {"type": "integer", "minimum": 1, "maximum": limit}}

    page = page_fields(24)
    schema = {
        "targets": _object({**page, "project_id": _NULL_ID, "agent_uid": _NULL_ID}),
        "projects": _object({**page, "all_projects": {"type": "boolean"}}),
        "create": _object({"title": _TITLE, "project_id": _NULL_ID}, ("title",)), "status": _object(_TARGET, _TARGET),
        "history": _object({**_TARGET, "after_sequence": _EPOCH, "limit": page["limit"]}, _TARGET),
        "agents": _object({**_TARGET, **page}, _TARGET),
        "delete": _object({**_TARGET, "expected_revision": _REVISION}, (*_TARGET, "expected_revision")),
        "send": _object({**_TARGET, "text": _TEXT}, (*_TARGET, "text")),
        "queue": _object({**_TARGET, "text": _TEXT}, (*_TARGET, "text")),
        "steer": _object({**_STOP, "text": _TEXT}, (*_STOP, "text")), "stop": _object(_STOP, _STOP),
        "resume_queue": _object({**_TARGET, "expected_revision": _EPOCH, "entry_id": _NULL_ID},
                                (*_TARGET, "expected_revision")),
        "receipt": _object({**_TARGET, "operation_id": _ID,
            "action": {"enum": ["send", "draft_send", "queue", "steer", "resume_queue", "stop"]}},
            (*_TARGET, "operation_id", "action")),
        "sidebar_show": _object({**_TARGET, "view": {"enum": ["info", "timeline", "files", "browser"]}}, (*_TARGET, "view")),
        "sidebar_hide": _object(_TARGET, _TARGET),
        "sidebar_preview": _object({**_TARGET, "attachment_id": _ID}, (*_TARGET, "attachment_id")),
        "presentation_receipt": _object({**_TARGET, "operation_id": _ID}, (*_TARGET, "operation_id")),
        "draft_read": _object({**_TARGET, "include_text": {"type": "boolean"}, "offset": _EPOCH,
                              "limit": {"type": "integer", "minimum": 1, "maximum": 2048}}, _TARGET),
        "draft_edit": _object({**_TARGET, "expected_revision": _EPOCH, "text": _TEXT},
                              (*_TARGET, "expected_revision", "text")),
        "draft_patch": _object({**_TARGET, "expected_revision": _EPOCH, "find": _TEXT,
                               "replace": {"type": "string", "maxLength": _TEXT["maxLength"]}},
                               (*_TARGET, "expected_revision", "find", "replace")),
        "draft_clear": _object({**_TARGET, "expected_revision": _EPOCH}, (*_TARGET, "expected_revision")),
        "draft_send": _object({**_TARGET, "expected_revision": _EPOCH}, (*_TARGET, "expected_revision")),
        "reload": _object({}), "reload_receipt": _object({"operation_id": _ID}, ("operation_id",)),
        "task_list": _object(_TASK_PAGE),
        "task_get": _task_target(),
        "task_cancel": _task_target({"reason": {"type": "string", "minLength": 1, "maxLength": 2048}}, ("reason",)),
        "task_logs": _task_target(_TASK_PAGE),
        "schedule_list": _object(page_fields(16)), "schedule_get": _object({"schedule_id": _ID}, ("schedule_id",)),
        "schedule_create": _object({"definition": _DEFINITION}, ("definition",)),
        "schedule_update": _object({**_SCHEDULE, "definition": _DEFINITION}, (*_SCHEDULE, "definition")),
        "schedule_set_enabled": _object({**_SCHEDULE, "enabled": {"type": "boolean"}}, (*_SCHEDULE, "enabled")),
        "schedule_remove": _object(_SCHEDULE, _SCHEDULE),
        "schedule_receipt": _object({"operation_id": _ID}, ("operation_id",)),
    }
    if beichen:
        # The two hosts share this package, not their authority. In particular
        # a Workbench model cannot disclose or submit its own pending cards.
        card = {**_TARGET, "card_id": _ID}
        queue = {**_TARGET, "expected_revision": _EPOCH}
        entry = {**queue, "entry_id": _ID}
        schema.update({
            "cards": _object({**_TARGET, **page_fields(8)}, _TARGET),
            "decide": _object({**card, "decision": {"enum": ["approve", "deny"]},
                "reason": {"type": "string", "minLength": 1, "maxLength": 480}}, (*card, "decision")),
            "answer": {
                **_object({**card, "option_id": {"enum": ["a", "b", "c"]}, "text": _TEXT}, card),
                "oneOf": [{"required": ["option_id"]}, {"required": ["text"]}],
            },
            "progress": {**_object({**_TARGET, "after_sequence": _EPOCH, "before_sequence": _REVISION,
                                    "limit": page["limit"]}, _TARGET),
                         "not": {"required": ["after_sequence", "before_sequence"]}},
            "queue_list": _object({**_TARGET, **page}, _TARGET),
            "queue_update": _object({**entry, "text": _TEXT}, (*entry, "text")),
            "queue_remove": _object(entry, entry),
            "queue_reorder": _object({**queue, "entry_ids": {
                "type": "array", "items": _ID, "minItems": 1, "maxItems": 100, "uniqueItems": True,
            }}, (*queue, "entry_ids")),
        })
        for name in ("send", "queue"):
            schema[name]["properties"]["text"] = {"type": "string", "maxLength": _TEXT["maxLength"]}
            schema[name]["properties"]["attachment_ids"] = {
                "type": "array", "items": _ID, "maxItems": 4, "uniqueItems": True,
            }
            schema[name]["anyOf"] = [{"properties": {"text": _TEXT}},
                {"required": ["attachment_ids"], "properties": {"attachment_ids": {"minItems": 1}}}]
        schema["resume_queue"]["properties"].update(expected_turn_id=_ID, expected_turn_epoch=_ID)
        schema["receipt"]["properties"]["before_sequence"] = _REVISION
        schema["receipt"]["properties"]["action"]["enum"].extend(
            ("decide", "answer", "queue_update", "queue_remove", "queue_reorder"))
    return deepcopy(schema[action])


def workbench_conversation_link(workspace_id: str, project_id: str, conversation_id: str, agent_uid: str) -> str:
    """Build the same local reference as the conversation list, never a bearer grant."""
    import re
    from urllib.parse import quote

    if (not isinstance(workspace_id, str) or not workspace_id or re.search(r"[\x00-\x1f\x7f]", workspace_id)
            or any(not isinstance(value, str) or not re.fullmatch("[0-9a-f]{32}", value)
                   for value in (project_id, conversation_id, agent_uid))):
        raise ValueError("invalid_workbench_conversation_reference")
    return f"yichen://workbench/{quote(workspace_id, safe='')}/{project_id}/{conversation_id}?agent_uid={agent_uid}"
