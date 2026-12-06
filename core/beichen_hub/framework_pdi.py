from __future__ import annotations

import hashlib
import json
from typing import Any

from .connectors.framework import (FRAMEWORK_ADAPTER, FRAMEWORK_CONNECTOR_ID, FrameworkPdiMessage,
    FrameworkPdiMessageV2, PdiHostSourceRef, PdiSoftwareSourceRef)
from .connectors.framework import PdiDeliveryRef, PdiPersonalOrigin, PdiServerOrigin
from .contracts import HubResponseKind, PayloadPartType, StandardOutputAction
from .run_repository import AdmissionAckKey
from .framework_content import content_bundle, has_media, native_content_text_event


PDI_ROUTE = "pdi.desktop.v1"
PDI_ROUTE_V2 = "pdi.desktop.v2"
PDI_ROUTE_KEY = "pdi_route"
PDI_PREPARATION_KEY = "pdi_publication"
PDI_DELIVERY_ADAPTER = "yichen_framework.pdi"
PDI_RECEIVER_KEY = "pdi_native_receiver"


def native_receiver(value: Any) -> dict:
    fields = {"version", "person_id", "device_id", "source_workspace_id", "native_principal_id",
              "data_binding", "host_workspace_id", "host_device_id"}
    if not isinstance(value, dict) or set(value) != fields or type(value.get("version")) is not int or value["version"] != 1:
        raise ValueError("framework.pdi_receiver_unknown")
    for key, size in (("person_id", 64), ("device_id", 32), ("native_principal_id", 64),
                      ("data_binding", 64), ("host_workspace_id", 32), ("host_device_id", 32)):
        field = value[key]
        if not isinstance(field, str) or len(field) != size or any(c not in "0123456789abcdef" for c in field):
            raise ValueError("framework.pdi_receiver_unknown")
    workspace = value["source_workspace_id"]
    if not isinstance(workspace, str) or not 1 <= len(workspace) <= 512 or any(c.isspace() or ord(c) < 32 for c in workspace):
        raise ValueError("framework.pdi_receiver_unknown")
    principal = hashlib.sha256(b"yichen.native-device-principal.v1\0" + value["person_id"].encode()
                              + b"\0" + value["device_id"].encode()).hexdigest()
    if principal != value["native_principal_id"]:
        raise ValueError("framework.pdi_receiver_unknown")
    return dict(value)


def receiver_scope_key(receiver: dict, route_version: str = PDI_ROUTE) -> str:
    if route_version not in {PDI_ROUTE,PDI_ROUTE_V2}:
        raise ValueError("framework.pdi_version_invalid")
    return digest(["pdi.desktop.ack.scope.v1" if route_version==PDI_ROUTE else "pdi.desktop.ack.scope.v2", native_receiver(receiver)])


def admission_ack_for(event) -> AdmissionAckKey | None:
    """Pure interpretation of frozen native-issued data; never native authorization."""
    route = native_event_route(event, event.metadata.get("standard_information"))
    reserved = (PDI_ROUTE_KEY in event.metadata or PDI_RECEIVER_KEY in event.source.metadata
                or str(event.source.external_event_id).startswith(("pdi-desktop:","pdi-desktop-v2:"))
                or str(event.session.session_id).startswith(f"framework:{PDI_ROUTE}:"))
    if route is None:
        if reserved:
            raise ValueError("framework.pdi_admission_unknown")
        return None
    receiver = native_receiver(event.source.metadata.get(PDI_RECEIVER_KEY))
    host = route.get("host_source_ref")
    if host is not None:
        target=route["delivery"]["target_source_ref"]
        if target!={"person_id":receiver["person_id"],"device_id":receiver["device_id"],
                    "source_workspace_id":receiver["source_workspace_id"],"software_id":"beichen"}:
            raise ValueError("framework.pdi_receiver_scope_mismatch")
    if (receiver["host_workspace_id"] != (host["source_workspace_id"] if host is not None else route["workspace_id"])
            or receiver["host_device_id"] != (host["device_id"] if host is not None else route["host_device_id"])):
        raise ValueError("framework.pdi_receiver_scope_mismatch")
    return AdmissionAckKey(receiver_scope_key(receiver,route["route_version"]), route["event_id"], digest(route))


def _valid_route(route: Any) -> bool:
    def hex_value(value, length):
        return isinstance(value, str) and len(value) == length and all(char in "0123456789abcdef" for char in value)
    required = {"route_version", "workspace_id", "host_device_id", "source_workspace_id",
        "source_device_id", "event_id", "account_id", "actor_kind", "conversation_id",
        "conversation_kind", "event_sha256"}
    return (isinstance(route, dict) and set(route) == required and route["route_version"] == PDI_ROUTE
        and all(hex_value(route[key], 32) for key in (
            "workspace_id", "host_device_id", "source_device_id", "event_id", "conversation_id"))
        and isinstance(route["actor_kind"], str) and route["actor_kind"] in {"user", "bot"}
        and hex_value(route["account_id"], 64 if route["actor_kind"] == "user" else 32)
        and isinstance(route["conversation_kind"], str) and route["conversation_kind"] in {"group", "direct"}
        and hex_value(route["event_sha256"], 64)
        and isinstance(route["source_workspace_id"], str) and 1 <= len(route["source_workspace_id"]) <= 512
        and not any(char.isspace() or ord(char) < 32 for char in route["source_workspace_id"]))


def _valid_route_v2(route:Any) -> bool:
    keys={"route_version","workspace_id","host_source_ref","account_id","actor_kind","conversation_id","conversation_kind",
          "event_id","origin","delivery","event_sha256"}
    try:
        if not isinstance(route,dict) or set(route)!=keys or route["route_version"]!=PDI_ROUTE_V2: return False
        PdiHostSourceRef.model_validate(route["host_source_ref"])
        delivery=PdiDeliveryRef.model_validate(route["delivery"])
        origin=(PdiPersonalOrigin if route["origin"]["kind"]=="personal" else PdiServerOrigin).model_validate(route["origin"])
        if (route["workspace_id"]!=origin.workspace_id or delivery.event_id!=route["event_id"]
                or delivery.scope.model_dump()!=origin.model_dump(include={"kind","workspace_id","server_id"})
                or route["actor_kind"] not in {"user","bot"} or route["conversation_kind"] not in {"direct","group"}): return False
        for key,size in (("conversation_id",32),("event_sha256",64),("account_id",64 if len(route["account_id"])==64 else 32)):
            value=route[key]
            if not isinstance(value,str) or len(value)!=size or any(c not in "0123456789abcdef" for c in value): return False
        return True
    except (ValueError,KeyError,TypeError,AttributeError): return False


def canonical_bytes(value: Any) -> bytes:
    return json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":"),
                      allow_nan=False).encode("utf-8")


def digest(value: Any) -> str:
    return hashlib.sha256(canonical_bytes(value)).hexdigest()


def route_for(message: FrameworkPdiMessage | FrameworkPdiMessageV2) -> dict:
    payload = message.model_dump(mode="json")
    if isinstance(message,FrameworkPdiMessageV2):
        return {key:payload[key] for key in ("route_version","workspace_id","host_source_ref","account_id","actor_kind",
            "conversation_id","conversation_kind","event_id","origin","delivery")} | {"event_sha256":digest(payload)}
    return {key: payload[key] for key in (
        "route_version", "workspace_id", "host_device_id", "source_workspace_id",
        "source_device_id", "event_id", "account_id", "actor_kind", "conversation_id",
        "conversation_kind",
    )} | {"event_sha256": digest(payload)}


def session_for(route: dict) -> str:
    if route.get("route_version")==PDI_ROUTE_V2:
        return f"framework:{PDI_ROUTE_V2}:{digest([route['host_source_ref'],route['delivery']['scope'],route['delivery']['target_source_ref']])}:{route['conversation_kind']}:{route['conversation_id']}"
    return (f"framework:{PDI_ROUTE}:{route['host_device_id']}:{route['workspace_id']}:"
            f"{route['conversation_kind']}:{route['conversation_id']}")


def source_event_for(route:dict) -> str:
    if route.get("route_version")==PDI_ROUTE_V2:
        delivery=route["delivery"]
        return "pdi-desktop-v2:"+digest([PDI_ROUTE_V2,route["host_source_ref"],delivery["scope"],
            delivery["recipient_actor_ref"],delivery["target_source_ref"],route["event_id"]])
    return "pdi-desktop:"+digest([PDI_ROUTE,route["workspace_id"],route["host_device_id"],
        route["source_workspace_id"],route["source_device_id"],route["event_id"]])


def inbound_for(connector,message,*,display_name:str,settings):
    route=route_for(message)
    information=connector.information(message,display_name=display_name,settings=settings)
    information=information.model_copy(update={"source":information.source.model_copy(update={"external_event_id":source_event_for(route)}),
        "routing_policy":information.routing_policy.model_copy(update={"session_id":session_for(route)})})
    event=connector.bridge.to_inbound_event(information)
    return event.model_copy(update={"metadata":{**event.metadata,PDI_ROUTE_KEY:route},
        "reply_target":event.reply_target.model_copy(update={"metadata":{**event.reply_target.metadata,PDI_ROUTE_KEY:route}})
            if event.reply_target is not None else None})


def _v2_route_message(route:Any, *, account_name:str, text:str, timestamp_ms:int) -> FrameworkPdiMessageV2:
    keys={"route_version","workspace_id","host_source_ref","account_id","actor_kind","conversation_id","conversation_kind",
          "event_id","origin","delivery","event_sha256"}
    if not isinstance(route,dict) or set(route)!=keys:
        raise ValueError("framework.pdi_route_invalid")
    message=FrameworkPdiMessageV2.model_validate({**{key:route[key] for key in keys-{"event_sha256"}},
        "account_name":account_name,"text":text,"timestamp_ms":timestamp_ms})
    if route_for(message)!=route:
        raise ValueError("framework.pdi_route_invalid")
    return message


def _native_event_route_v2(event,standard:Any) -> dict | None:
    route=event.metadata.get(PDI_ROUTE_KEY)
    try:
        actor,source,target=standard["actor"],standard["source"],standard["target"]
        parts=standard["payload_parts"]
        if len(parts)!=1 or parts[0]["part_type"]!="text": return None
        message=_v2_route_message(route,account_name=actor["display_name"],text=parts[0]["content"],
            timestamp_ms=round(event.occurred_at.timestamp()*1000))
        address=target["address"]
        if (event.source.adapter!=FRAMEWORK_ADAPTER or event.source.module_id!=FRAMEWORK_CONNECTOR_ID
                or event.source.instance_id!=message.workspace_id or standard["connector_id"]!=FRAMEWORK_CONNECTOR_ID
                or actor["kind"]!=message.actor_kind or actor["external_id"]!=message.account_id
                or event.actor.kind.value!={"user":"user","bot":"service"}[message.actor_kind]
                or event.actor.external_id!=message.account_id or event.actor.display_name!=message.account_name
                or event.session.session_id!=session_for(route) or source["platform"]!=FRAMEWORK_ADAPTER
                or source["channel"]!=message.transport or target["target_id"]!=message.conversation_id
                or target["kind"]!=("group_session" if message.conversation_kind=="group" else "direct_session")
                or address["workspace_id"]!=message.workspace_id or address["transport"]!=message.transport
                or address["account_id"]!=message.account_id or address["conversation_id"]!=message.conversation_id
                or address["scope"]!=message.conversation_kind
                or address["session_id"]!=f"framework:{message.workspace_id}:{message.conversation_kind}:{message.conversation_id}"
                or standard["routing_policy"]["session_id"]!=session_for(route)
                or standard["metadata"]["authenticated_pdi_origin"]!=route["origin"]
                or event.source.external_event_id!=source_event_for(route) or source["external_event_id"]!=source_event_for(route)
                or len(event.payload.content)!=1 or event.payload.content[0].text!=message.text):
            return None
        reply_requested=event.reply_target is not None
        reply_policy="should_reply" if reply_requested else "no_reply"
        if (standard["reply_policy"]!=reply_policy or event.source.metadata.get("reply_policy")!=reply_policy
                or standard["memory_policy"]!="write" or event.source.metadata.get("memory_policy")!="write"
                or standard["reply_decision"]["should_reply"] is not reply_requested
                or event.metadata["inbound_handling_candidate"]["should_reply"] is not reply_requested
                or standard["direct_user_interaction"] is not reply_requested
                or event.direct_user_interaction is not reply_requested):
            return None
        if reply_requested:
            if (event.reply_target.metadata.get(PDI_ROUTE_KEY)!=route
                    or any(event.reply_target.address.get(key)!=value for key,value in address.items())):
                return None
        elif (message.conversation_kind!="group" or event.execution is not None
                or standard["reply_decision"]["reason"]!="no_trigger"
                or event.metadata["inbound_handling_candidate"]["reason"]!="no_trigger"):
            return None
        return route
    except (ValueError,KeyError,TypeError,AttributeError,OverflowError):
        return None


def native_event_route(event, standard: Any) -> dict | None:
    """Recognize only the host service's complete frozen versioned event shape."""
    if "pdi_content_v1" in event.metadata:
        try:
            event = native_content_text_event(event)
            standard = event.metadata["standard_information"]
        except (ValueError, KeyError, TypeError, AttributeError):
            return None
    if isinstance(event.metadata.get(PDI_ROUTE_KEY),dict) and event.metadata[PDI_ROUTE_KEY].get("route_version")==PDI_ROUTE_V2:
        return _native_event_route_v2(event,standard)
    route = event.metadata.get(PDI_ROUTE_KEY)
    if not _valid_route(route) or not isinstance(standard, dict):
        return None
    actor, target, source = (standard.get(key) for key in ("actor", "target", "source"))
    if not all(isinstance(value, dict) for value in (actor, target, source)):
        return None
    address, parts = target.get("address"), standard.get("payload_parts")
    if (not isinstance(address, dict) or not isinstance(parts, list) or len(parts) != 1
            or not isinstance(parts[0], dict) or parts[0].get("part_type") != "text"
            or event.source.adapter != FRAMEWORK_ADAPTER or event.source.module_id != FRAMEWORK_CONNECTOR_ID
            or event.source.instance_id != route["workspace_id"]
            or standard.get("connector_id") != FRAMEWORK_CONNECTOR_ID
            or source.get("platform") != FRAMEWORK_ADAPTER or source.get("channel") != "personal"
            or actor.get("kind") != route["actor_kind"] or actor.get("external_id") != route["account_id"]
            or event.actor.external_id != route["account_id"]
            or event.actor.kind.value != {"user": "user", "bot": "service"}[route["actor_kind"]]
            or event.session.session_id != session_for(route)
            or target.get("target_id") != route["conversation_id"]
            or target.get("kind") != ("group_session" if route["conversation_kind"] == "group" else "direct_session")
            or address.get("workspace_id") != route["workspace_id"] or address.get("transport") != "personal"
            or address.get("conversation_id") != route["conversation_id"] or address.get("account_id") != route["account_id"]
            or address.get("scope") != route["conversation_kind"]
            or address.get("session_id") != f"framework:{route['workspace_id']}:{route['conversation_kind']}:{route['conversation_id']}"):
        return None
    try:
        message = FrameworkPdiMessage.model_validate({
            **{key: route[key] for key in ("route_version", "workspace_id", "host_device_id",
                "source_workspace_id", "source_device_id", "account_id", "actor_kind",
                "conversation_id", "conversation_kind", "event_id")},
            "account_name": actor.get("display_name"), "text": parts[0].get("content"),
            "timestamp_ms": round(event.occurred_at.timestamp() * 1000),
        })
    except (ValueError, TypeError, OverflowError):
        return None
    if route_for(message) != route:
        return None
    content = getattr(event.payload, "content", None)
    source_event = "pdi-desktop:" + digest([PDI_ROUTE, route["workspace_id"], route["host_device_id"],
        route["source_workspace_id"], route["source_device_id"], route["event_id"]])
    if (not isinstance(content, list) or len(content) != 1 or getattr(content[0], "text", None) != message.text
            or event.source.external_event_id != source_event or source.get("external_event_id") != source_event
            or standard.get("routing_policy", {}).get("session_id") != session_for(route)):
        return None
    return route


def response_route(response) -> dict | None:
    value = response.reply_target.metadata.get(PDI_ROUTE_KEY)
    return value if isinstance(value, dict) else None


def storage_instance(workspace_id: str, host_device_id: str) -> str:
    return f"{PDI_ROUTE}:{workspace_id}:{host_device_id}"


def host_storage_prefix(host_source_ref:dict,target_source_ref:dict) -> str:
    host=PdiHostSourceRef.model_validate(host_source_ref).model_dump(mode="json")
    target=PdiSoftwareSourceRef.model_validate(target_source_ref).model_dump(mode="json")
    return f"{PDI_ROUTE_V2}:{digest(host)}:{digest(target)}:"


def storage_route(response) -> tuple[str, str]:
    """An index key in the original outbox, never an execution/identity adapter.

    The frozen HubResponse keeps its logical adapter/instance unchanged. Every
    reserved marker, including an unknown version, stays out of legacy claims.
    """
    target = response.reply_target
    if target.adapter == FRAMEWORK_ADAPTER and PDI_ROUTE_KEY in target.metadata:
        route = response_route(response)
        if _valid_route_v2(route) and route["workspace_id"]==target.instance_id:
            delivery=route["delivery"]
            return PDI_DELIVERY_ADAPTER,host_storage_prefix(route["host_source_ref"],delivery["target_source_ref"])+digest(
                [delivery["scope"],delivery["recipient_actor_ref"]])
        if _valid_route(route) and route["workspace_id"] == target.instance_id:
            return PDI_DELIVERY_ADAPTER, storage_instance(route["workspace_id"], route["host_device_id"])
        return PDI_DELIVERY_ADAPTER, f"reserved:{target.instance_id}"
    return target.adapter, target.instance_id


def matches_route(response, selector: str | None, host_device_id: str | None = None) -> bool:
    if selector is None:
        return not (response.reply_target.adapter == FRAMEWORK_ADAPTER
                    and PDI_ROUTE_KEY in response.reply_target.metadata)
    marker = response.reply_target.metadata.get(PDI_ROUTE_KEY)
    if selector == "legacy":
        return PDI_ROUTE_KEY not in response.reply_target.metadata
    return (response.reply_target.adapter == FRAMEWORK_ADAPTER
            and ((selector==PDI_ROUTE and _valid_route(marker) and (host_device_id is None or marker["host_device_id"]==host_device_id))
                 or (selector==PDI_ROUTE_V2 and _valid_route_v2(marker)
                     and (host_device_id is None or marker["host_source_ref"]["device_id"]==host_device_id))))


def recoverable_preparation(response, prepared: dict | None) -> bool:
    if not (matches_route(response,PDI_ROUTE) or matches_route(response,PDI_ROUTE_V2)) or not isinstance(prepared, dict):
        return False
    publication = prepared.get(PDI_PREPARATION_KEY)
    return (prepared.get(PDI_ROUTE_KEY) == response_route(response)
            and isinstance(publication, dict)
            and isinstance(publication.get("output"), dict)
            and publication.get("output_sha256") == digest(publication["output"]))


def publication_for(connector, response, root_event) -> tuple[dict, dict]:
    route = root_event.metadata.get(PDI_ROUTE_KEY)
    target = response.reply_target
    v2=_valid_route_v2(route)
    if (not (v2 or _valid_route(route))
            or (v2 and native_event_route(root_event,root_event.metadata.get("standard_information"))!=route)
            or response_route(response) != route or target.adapter != FRAMEWORK_ADAPTER
            or target.instance_id != route.get("workspace_id")
            or root_event.source.adapter != FRAMEWORK_ADAPTER
            or root_event.source.instance_id != route.get("workspace_id")
            or root_event.actor.external_id != route.get("account_id")
            or root_event.actor.kind.value != {"user": "user", "bot": "service"}.get(route.get("actor_kind"))
            or response.inbound_event_id != root_event.event_id
            or target.address.get("workspace_id") != route.get("workspace_id")
            or target.address.get("transport") != (route["origin"]["kind"] if v2 else "personal")
            or target.address.get("conversation_id") != route.get("conversation_id")
            or target.address.get("account_id") != route.get("account_id")
            or target.address.get("scope") != route.get("conversation_kind")):
        raise ValueError("framework.pdi_delivery_scope_invalid")
    if response.kind not in {HubResponseKind.FINAL, HubResponseKind.PROGRESS, HubResponseKind.ERROR}:
        raise ValueError("framework.response_type_unsupported")
    if type(response.sequence) is not int or not 0 <= response.sequence <= (1 << 63) - 1:
        raise ValueError("framework.pdi_sequence_invalid")
    publication_id = "pdi-desktop-" + digest([
        PDI_ROUTE, route["workspace_id"], route["host_device_id"],
        route["source_workspace_id"], route["source_device_id"], route["event_id"],
        str(response.response_id),
    ]) if not v2 else "pdi-desktop-"+digest([PDI_ROUTE_V2,route["host_source_ref"],route["delivery"]["scope"],
        route["delivery"]["recipient_actor_ref"],route["delivery"]["target_source_ref"],route["event_id"],str(response.response_id)])
    # Start with the original connector action, then remove internal Run/source
    # details. Its public identity is stable across leases and process restarts.
    if response.kind == HubResponseKind.ERROR:
        from .contracts import ResponseErrorItem
        from .sidecar_application import _public_conversation_error_failure
        response = response.model_copy(update={"items": [
            item.model_copy(update={
                "code": _public_conversation_error_failure(item)[0],
                "message": f"Conversation failed ({_public_conversation_error_failure(item)[0]})",
                "details": {},
            }) if isinstance(item, ResponseErrorItem) else item for item in response.items
        ]})
    if has_media(response):
        content, _ = content_bundle(response, publication_id)
        public = {"version": 1, "content": content}
        return route, {"publication_id": publication_id, "event_id": route["event_id"],
                       "conversation_id": route["conversation_id"], "output": public,
                       "output_sha256": digest(public), **({"delivery": route["delivery"]} if v2 else {})}
    action = connector.bridge.response_to_output_action(response)
    if action.payload_refs or any(part.part_type not in {
            PayloadPartType.TEXT, PayloadPartType.SYSTEM_HINT} for part in action.payload_parts):
        raise ValueError("framework.response_type_unsupported")
    public = action.model_dump(mode="json")
    public["connector_id"] = FRAMEWORK_CONNECTOR_ID
    public["case_id"] = "run_" + digest(["pdi.external.case.v1", publication_id])[:32]
    public["action_id"] = "sout_" + digest(["pdi.external.action.v1", publication_id])[:32]
    public["metadata"] = {"response_kind": response.kind.value, "sequence": response.sequence}
    public["payload_refs"], public["send_policy"], public["tags"] = [], {}, []
    public["target"]["metadata"] = {}
    public["target"]["address"] = {key: value for key, value in public["target"]["address"].items()
        if key in {"workspace_id", "transport", "conversation_id", "account_id", "session_id",
                   "scope", "actor_id", "actor_display_name"}}
    for index, part in enumerate(public["payload_parts"]):
        part["part_id"] = "part_" + digest(["pdi.external.part.v1", publication_id, index])[:32]
        part["metadata"] = {key: value for key, value in part["metadata"].items()
                            if key in {"status", "code", "retryable"}}
        if not isinstance(part["content"], str) or not part["content"].strip():
            raise ValueError("framework.response_text_invalid")
    public = StandardOutputAction.model_validate(public).model_dump(mode="json")
    if not public["payload_parts"] or len(canonical_bytes(public)) > 160 * 1024:
        raise ValueError("framework.pdi_projection_too_large")
    return route, {"publication_id": publication_id, "event_id": route["event_id"],
                   "conversation_id": route["conversation_id"], "output": public,
                   "output_sha256": digest(public),**({"delivery":route["delivery"]} if v2 else {})}


def validate_receipt(receipt: Any, route: dict, publication: dict) -> None:
    v2=route.get("route_version")==PDI_ROUTE_V2
    required = {"status", "publication_id", "receipt_id", "source_workspace_id", "source_device_id",
                "event_id", "conversation_id", "output_sha256"}
    if v2: required.add("delivery")
    if (not isinstance(receipt, dict) or set(receipt) != required or receipt.get("status") != "published"
            or receipt.get("source_workspace_id") != (route["host_source_ref"]["source_workspace_id"] if v2 else route["workspace_id"])
            or receipt.get("source_device_id") != (route["host_source_ref"]["device_id"] if v2 else route["host_device_id"])
            or (v2 and receipt.get("delivery")!=route["delivery"])
            or any(receipt.get(key) != publication[key] for key in (
                "publication_id", "event_id", "conversation_id", "output_sha256"))
            or not isinstance(receipt.get("receipt_id"), str)
            or len(receipt["receipt_id"]) != 32
            or any(char not in "0123456789abcdef" for char in receipt["receipt_id"])):
        raise ValueError("framework.pdi_receipt_mismatch")
