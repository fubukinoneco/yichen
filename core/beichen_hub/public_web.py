"""Private wire for Beichen's anonymous, exact-target desktop web read."""

from __future__ import annotations

import re
from hashlib import sha256
from urllib.parse import unquote

from .connectors.native import native_expression_reply_supported
from .contracts import EventType, InboundEvent


PUBLIC_WEB_CAPABILITY = "beichen.browser.public_read"
PUBLIC_WEB_TOOL = "beichen_read_public_web"
PUBLIC_WEB_POLICY_OPERATION = "beichen.browser.public_read_policy"
PUBLIC_WEB_EXACT_CONFIRMATION = "beichen.public_web_confirmation"
PUBLIC_WEB_CONVERSATION_CONFIRMATION = "beichen.public_web_conversation_confirmation"
PUBLIC_WEB_CONVERSATION_SUBJECT = "联网搜索与读取公开网页"
PUBLIC_WEB_MAX_URL_BYTES = 2048
PUBLIC_WEB_MAX_BODY_BYTES = 8192
PUBLIC_WEB_SOURCE_REF = re.compile(r"web-source:[a-f0-9]{64}")
PUBLIC_WEB_CITATION_MARKER = re.compile(r"\[\[cite:(" + PUBLIC_WEB_SOURCE_REF.pattern + r")\]\]")

_URL = re.compile(r"(?i:https)://([a-zA-Z0-9.-]+)(?::443)?(/[^?#\\]*)?")
_LABEL = re.compile(r"[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?")
_PATH = re.compile(r"(?:[A-Za-z0-9/._~!$&'()*+,:;=@-]|%[a-fA-F0-9]{2})*")
_NONPUBLIC_SUFFIXES = (".arpa", ".internal", ".invalid", ".lan", ".local", ".localhost", ".onion", ".test")
_LOGIN_SEGMENT = re.compile(
    r"(?:accounts?|auth(?:oriz(?:ation|e))?|idp|log[-_]?in|log[-_]?on|log[-_]?out|oauth2?|saml|sign[-_]?in|sso)",
    re.IGNORECASE,
)
_CREDENTIAL_SEGMENT = re.compile(r"(?:api[-_]?key|(?:access[-_]?)?token|secret|password|signature)", re.IGNORECASE)


def public_web_approval_prompt(url: str, *, conversation: bool) -> str:
    if not conversation:
        return f"读取公开网页正文（匿名 HTTPS，仅读取此地址）\n{url}"
    return (
        "同意后，当前账号在本机的这个对话中，本次登录期间可联网搜索和匿名读取允许访问的公开网页，"
        "不再重复询问。搜索词会发送给已配置的搜索渠道。\n"
        "站点限制仍生效。不包括登录网页、下载、控制浏览器或其他工具。退出登录、切换账号或撤回权限后须重新批准。\n"
        "附言会先交给模型，不会保存为本对话的免确认授权。\n"
        f"本次拟读取：{url}"
    )


def canonical_public_web_url(value: object) -> str | None:
    """Preflight syntax only; network and current site authority belong to Rust."""
    if type(value) is not str or not 1 <= len(value) <= PUBLIC_WEB_MAX_URL_BYTES or not value.isascii():
        return None
    match = _URL.fullmatch(value)
    if match is None:
        return None
    host = match[1].lower()
    labels = host.split(".")
    if (len(host) > 253 or len(labels) < 2 or not labels[-1][0:1].isalpha() or host.endswith(_NONPUBLIC_SUFFIXES)
            or any(not _LABEL.fullmatch(label) or _LOGIN_SEGMENT.fullmatch(label) for label in labels)):
        return None
    path = match[2] or "/"
    if not _PATH.fullmatch(path):
        return None
    for raw in path.split("/"):
        # No path rewrite, encoded delimiters or obvious authentication routes.
        # Keep the actual URL's case and percent escapes in the source identity.
        try:
            segment = unquote(raw, errors="strict")
        except UnicodeError:
            return None
        key = re.split(r"[=;.]", segment, maxsplit=1)[0]
        if (segment in {".", ".."} or _LOGIN_SEGMENT.fullmatch(key) or _CREDENTIAL_SEGMENT.fullmatch(key)
                or any(ord(char) < 32 or 127 <= ord(char) <= 159 or char in "/\\?#%" for char in segment)):
            return None
    result = "https://" + host + path
    return result if len(result) <= PUBLIC_WEB_MAX_URL_BYTES else None


def public_web_source_ref(canonical_url: str) -> str:
    return "web-source:" + sha256(canonical_url.encode("utf-8")).hexdigest()


def public_web_receipt(value: object, *, canonical_url: str) -> dict[str, str] | None:
    if type(value) is not dict or value.keys() != {"url", "source_identity_ref", "body_excerpt", "content_sha256"}:
        return None
    if value["url"] != canonical_url or value["source_identity_ref"] != public_web_source_ref(canonical_url):
        return None
    body = value["body_excerpt"]
    if (type(body) is not str or not body.strip() or len(body) > PUBLIC_WEB_MAX_BODY_BYTES
            or any((ord(char) < 32 and char not in "\t\r\n") or 127 <= ord(char) <= 159 for char in body)):
        return None
    try:
        body_bytes = body.encode("utf-8")
    except UnicodeError:
        return None
    if len(body_bytes) > PUBLIC_WEB_MAX_BODY_BYTES or value["content_sha256"] != sha256(body_bytes).hexdigest():
        return None
    return value


def native_public_web_scope(root: InboundEvent | None, trigger: InboundEvent | None) -> tuple[str, str, str, str, int] | None:
    if (root is None or trigger is None or trigger.reply_target is None
            or not native_expression_reply_supported(root, target=trigger.reply_target)):
        return None
    scope = root.source.metadata.get("beichen_trusted_host_scope")
    if (not isinstance(scope, dict) or scope.get("host_command_operator") is not True or not root.source.external_event_id
            or not trigger.source.external_event_id or not trigger.direct_user_interaction
            or trigger.event_type not in {EventType.MESSAGE, EventType.INTERACTION_RESPONSE}
            or trigger.event_type == EventType.MESSAGE and trigger.event_id != root.event_id
            or trigger.source.metadata.get("beichen_trusted_host_scope") != scope
            or trigger.source.adapter != root.source.adapter or trigger.source.module_id != root.source.module_id
            or trigger.source.instance_id != root.source.instance_id or trigger.actor != root.actor
            or trigger.session.session_id != root.session.session_id or trigger.session.scope != root.session.scope):
        return None
    return scope["owner_id"], scope["principal_id"], scope["workspace_id"], scope["desktop_session_id"], scope["desktop_worker_generation"]
