"""Build passive project navigation for the existing Agent Skills importer."""
from __future__ import annotations

import json
import re

from ..capabilities.tool_package_contracts import ToolPackageDefinition
from .standard_skill_package import from_standard_skill_archive


_PLUGIN_ID = re.compile(r"[a-f0-9]{32}")
_MAX_NAVIGATION_BYTES = 16 * 1024


def prepare_project_plugin_navigation(
    plugin_id: str, *, summary: str, navigation: str,
) -> tuple[ToolPackageDefinition, dict[str, bytes]]:
    """Prepare a text-only candidate; this does not register it or grant access.

    The owner supplies the installation identity, never the model. User-provided
    replacements may instead follow the standard Skill import path.
    """
    if not isinstance(plugin_id, str) or _PLUGIN_ID.fullmatch(plugin_id) is None:
        raise ValueError("Expected an opaque project plugin identity")
    if (not isinstance(summary, str) or not 1 <= len(summary.strip()) <= 1024
            or len(summary.strip().splitlines()) != 1):
        raise ValueError("Expected a short project navigation summary")
    if not isinstance(navigation, str) or not navigation.strip():
        raise ValueError("Expected a project navigation body")

    name = f"yichen-project-{plugin_id}"
    # A JSON quoted string is also a YAML quoted scalar. Task output cannot
    # introduce frontmatter keys such as allowed-tools or an executable graph.
    description = json.dumps(summary.strip(), ensure_ascii=False)
    try:
        leaf = f"---\nname: {name}\ndescription: {description}\n---\n\n{navigation.strip()}\n".encode("utf-8")
    except UnicodeError as error:
        raise ValueError("Project navigation must be UTF-8 text") from error
    if len(leaf) > _MAX_NAVIGATION_BYTES or b"\x00" in leaf:
        raise ValueError("Project navigation exceeds its text budget")
    return from_standard_skill_archive({f"{name}/SKILL.md": leaf})
