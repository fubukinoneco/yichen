from __future__ import annotations

import ipaddress
import json
import socket
from functools import lru_cache
from importlib.resources import files
from typing import TypedDict, cast
from urllib.parse import parse_qsl, unquote, urlsplit


class FinancialPolicyDenied(ValueError):
    """A hard browser destination denial; tool/site approval cannot override it."""


class _FinancialPolicy(TypedDict):
    schema_version: int
    deny_unclassified_nonlocal_ip: bool
    blocked_domain_suffixes: list[str]
    blocked_host_labels: list[str]
    blocked_route_segments: list[str]
    route_query_keys: list[str]
    route_file_extensions: list[str]
    sources: list[str]


@lru_cache(maxsize=1)
def _policy() -> _FinancialPolicy:
    try:
        policy = json.loads(
            files(__package__).joinpath("financial_policy.json").read_text("utf-8")
        )
        expected = {
            "schema_version",
            "deny_unclassified_nonlocal_ip",
            "blocked_domain_suffixes",
            "blocked_host_labels",
            "blocked_route_segments",
            "route_query_keys",
            "route_file_extensions",
            "sources",
        }
        if (
            not isinstance(policy, dict)
            or set(policy) != expected
            or type(policy["schema_version"]) is not int
            or policy["schema_version"] != 1
            or policy["deny_unclassified_nonlocal_ip"] is not True
            or any(
                not isinstance(policy[key], list)
                or not policy[key]
                or any(not isinstance(item, str) or not item for item in policy[key])
                for key in expected
                - {"schema_version", "deny_unclassified_nonlocal_ip"}
            )
        ):
            raise ValueError("invalid browser financial policy")
        return cast(_FinancialPolicy, policy)
    except (OSError, ValueError, TypeError) as error:
        raise FinancialPolicyDenied(
            "browser_financial_policy.policy_unavailable"
        ) from error


def _route_is_blocked(value: str, policy: _FinancialPolicy) -> bool:
    for _ in range(4):
        decoded = unquote(value, errors="strict")
        if decoded == value:
            break
        value = decoded
    value = value.lower()
    for separator in ("\\", "?", "&", ";", "=", "#", "!"):
        value = value.replace(separator, "/")
    for segment in value.split("/"):
        stem, separator, extension = segment.rpartition(".")
        if separator and extension in policy["route_file_extensions"]:
            segment = stem
        if segment in policy["blocked_route_segments"]:
            return True
    return False


def _nonlocal_ip_literal(host: str) -> bool:
    try:
        address = ipaddress.ip_address(host)
    except ValueError:
        try:
            address = ipaddress.ip_address(socket.inet_aton(host))
        except OSError:
            return False
    if isinstance(address, ipaddress.IPv4Address):
        return not any(
            address in ipaddress.ip_network(network)
            for network in (
                "127.0.0.0/8",
                "10.0.0.0/8",
                "172.16.0.0/12",
                "192.168.0.0/16",
                "169.254.0.0/16",
            )
        )
    return not any(
        address in ipaddress.ip_network(network)
        for network in (
            "::1/128",
            "fc00::/7",
            "fe80::/10",
        )
    )


def require_nonfinancial_url(url: str) -> None:
    policy = _policy()
    try:
        if not isinstance(url, str) or not url or len(url.encode("utf-8")) > 8192:
            raise ValueError("invalid URL")
        if (
            any(ord(character) < 32 or ord(character) == 127 for character in url)
            or "\\" in url
        ):
            raise ValueError("invalid URL")
        parsed = urlsplit(url)
        if (
            parsed.scheme not in {"http", "https"}
            or parsed.hostname is None
            or parsed.username is not None
            or parsed.password is not None
        ):
            raise ValueError("invalid URL")
        _ = parsed.port
        # urllib does not share the browser's percent-host/Unicode normalization.
        # Refuse encoded authorities and normalize Unicode dots/fullwidth labels.
        if "%" in parsed.hostname:
            raise ValueError("ambiguous encoded authority")
        host = parsed.hostname.encode("idna").decode("ascii").lower().rstrip(".")
        if any(
            host == domain or host.endswith(f".{domain}")
            for domain in policy["blocked_domain_suffixes"]
        ):
            raise FinancialPolicyDenied("browser_financial_policy.financial_domain")
        if any(label in policy["blocked_host_labels"] for label in host.split(".")):
            raise FinancialPolicyDenied("browser_financial_policy.financial_route")
        if policy["deny_unclassified_nonlocal_ip"] and _nonlocal_ip_literal(host):
            raise FinancialPolicyDenied(
                "browser_financial_policy.unclassified_direct_ip"
            )
        routes = [parsed.path, parsed.fragment]
        routes.extend(
            value
            for key, value in parse_qsl(parsed.query)
            if key.lower() in policy["route_query_keys"]
        )
        if any(_route_is_blocked(route, policy) for route in routes):
            raise FinancialPolicyDenied("browser_financial_policy.financial_route")
    except FinancialPolicyDenied:
        raise
    except (ValueError, UnicodeError) as error:
        raise FinancialPolicyDenied(
            "browser_financial_policy.invalid_destination"
        ) from error


__all__ = ["FinancialPolicyDenied", "require_nonfinancial_url"]
