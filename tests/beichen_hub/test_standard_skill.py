import hashlib
import json

import pytest

from core.beichen_hub.contracts.sequence_protocol import (
    AbilityProtocol,
    ProtocolNodeType,
    sequence_canonical_hash,
)
from core.beichen_hub.sequence_protocol import standard_skill as material


_BASE = "name: demo\ndescription: Demo\n"


def _files(frontmatter=_BASE, body="# Instructions\n"):
    return {"SKILL.md": ("---\n" + frontmatter + "---\n" + body).encode("utf-8")}


def _read(files):
    return material.read_standard_skill(files, directory_name="demo")


def _graph():
    return {
        "schema_version": 1,
        "nodes": [
            {"id": "a", "type": "llm_step", "title": "First"},
            {"id": "b", "type": "output", "title": "Last"},
        ],
        "edges": [{"from": "a", "to": "b"}],
    }


@pytest.mark.parametrize(("style", "description"), [
    ("|", "First line.\nSecond line.\n"),
    (">", "First line. Second line.\n"),
])
def test_standard_skill_progressive_material(style, description):
    body = "# Guide\n\nOnly anchor instructions.\n"
    files = _files(
        f"name: demo\ndescription: {style}\n  First line.\n  Second line.\n"
        'metadata: {author: "读者", allowed-tools: "display only"}\n'
        'license: MIT\ncompatibility: "Python 3.11"\nallowed-tools: "Read Bash"\n'
        'x-display: {kind: "guide", labels: [one, two]}\n',
        body,
    )
    files.update({
        "assets/raw.bin": b"\x00\xff\x01asset",
        "references/guide.md": b"Resource instructions stay on demand.",
    })
    skill = _read(files)
    assert skill.metadata["description"] == description
    assert skill.metadata["metadata"] == {
        "author": "读者", "allowed-tools": "display only",
    }
    assert skill.metadata["allowed-tools"] == "Read Bash"
    assert skill.metadata["x-display"] == {"kind": "guide", "labels": ["one", "two"]}
    assert skill.body == body
    assert skill.graph()["status"] == "absent"
    assert not hasattr(skill, "grants")
    manifest = {item.path: item for item in skill.manifest}
    assert list(manifest) == sorted(files)
    for path, content in files.items():
        assert skill.resource(path) == content
        assert manifest[path].size == len(content)
        assert manifest[path].sha256 == hashlib.sha256(content).hexdigest()
    assert manifest["assets/raw.bin"].binary
    assert not manifest["SKILL.md"].binary
    assert skill.tree_hash == _read(dict(reversed(list(files.items())))).tree_hash


def test_binary_changes_tree_pin_and_input_mapping_is_snapshotted():
    files = _files()
    files["asset.bin"] = b"\x00before"
    original = _read(files)
    files["asset.bin"] = b"\x00after"
    changed = _read(files)
    assert original.resource("asset.bin") == b"\x00before"
    assert original.tree_hash != changed.tree_hash
    assert original.metadata == changed.metadata
    assert original.body == changed.body


def test_safe_aliases_and_inert_json_extensions():
    skill = _read(_files(
        _BASE + 'metadata: {author: &author "读者", reviewer: *author}\n'
        'x-date: 2025-01-01\nx-display: {active: true, items: [1, null, "two"]}\n'
    ))
    assert skill.metadata["metadata"] == {"author": "读者", "reviewer": "读者"}
    assert "x-date" not in skill.metadata
    assert skill.metadata["x-display"] == {"active": True, "items": [1, None, "two"]}
    assert b"x-date" in skill.resource("SKILL.md")


@pytest.mark.parametrize("reference", [None, "missing.json"])
def test_missing_graph_is_absent_without_discovering_other_json(reference):
    extra = "" if reference is None else f"metadata: {{yichen-flow: {reference}}}\n"
    files = _files(_BASE + extra)
    files["unused.json"] = json.dumps(_graph()).encode()
    skill = _read(files)
    assert skill.metadata["name"] == "demo"
    assert skill.body == "# Instructions\n"
    assert skill.graph() == {"status": "absent", "display_only": True}


def test_optional_graph_is_display_only_and_accepts_registered_types():
    nodes = [
        {"id": f"n{index}", "type": kind.value, "title": f"Display {index}"}
        for index, kind in enumerate(ProtocolNodeType)
    ]
    graph = {
        "schema_version": 1, "nodes": nodes,
        "edges": [{"from": nodes[0]["id"], "to": nodes[-1]["id"]}],
    }
    files = _files(_BASE + 'metadata: {yichen-flow: flow.json}\nallowed-tools: "Read"\n')
    files["flow.json"] = json.dumps(graph).encode()
    skill = _read(files)
    view = skill.graph()
    assert view["status"] == "available"
    assert view["display_only"] is True
    assert view["nodes"] == nodes
    assert view["edges"] == graph["edges"]
    assert skill.body == "# Instructions\n"
    assert skill.metadata["allowed-tools"] == "Read"


def _assert_unavailable(payload):
    files = _files(_BASE + "metadata: {yichen-flow: flow.json}\n")
    files["flow.json"] = payload
    skill = _read(files)
    assert skill.metadata["description"] == "Demo"
    assert skill.body == "# Instructions\n"
    view = skill.graph()
    assert view["status"] == "unavailable"
    assert view["display_only"] is True
    assert 0 < len(view["reason"]) <= 128


@pytest.mark.parametrize("update", [
    {"schema_version": True},
    {"nodes": [{"id": "a", "type": "unregistered", "title": "A"}], "edges": []},
    {"nodes": [{"id": "a", "type": "output", "title": "A"}] * 2, "edges": []},
    {"edges": [{"from": "a", "to": "missing"}]},
    {"nodes": [
        {"id": f"n{index}", "type": "output", "title": "A"} for index in range(129)
    ], "edges": []},
    {"edges": [{"from": "a", "to": "b"}] * 257},
])
def test_invalid_optional_graph_does_not_block_skill(update):
    graph = _graph()
    graph.update(update)
    _assert_unavailable(json.dumps(graph).encode())


@pytest.mark.parametrize("payload", [
    b"{", bytes([255]),
    b'{"schema_version":1,"schema_version":1,"nodes":[],"edges":[]}',
])
def test_unreadable_optional_graph_does_not_block_skill(payload):
    _assert_unavailable(payload)


@pytest.mark.parametrize("reference", ["../flow.json", "/flow.json", "a" + chr(92) + "b"])
def test_optional_graph_cannot_escape_supplied_tree(reference):
    files = _files(_BASE + f"metadata: {{yichen-flow: {json.dumps(reference)}}}\n")
    assert _read(files).graph()["status"] == "unavailable"


@pytest.mark.parametrize("path", ["../escape", "/absolute", "a//b", "a/../b", "a" + chr(92) + "b"])
def test_malicious_material_paths_are_rejected(path):
    files = _files()
    files[path] = b"data"
    with pytest.raises(ValueError):
        _read(files)
    with pytest.raises(ValueError):
        _read(_files()).resource(path)


@pytest.mark.parametrize("extra", [
    {"skill.md": b"case conflict"},
    {"assets/A": b"one", "assets/a": b"two"},
    {"assets/é": b"one", "assets/e" + chr(0x301): b"two"},
    {"assets": b"file", "assets/child": b"child"},
])
def test_case_unicode_and_file_directory_conflicts_are_rejected(extra):
    files = _files()
    files.update(extra)
    with pytest.raises(ValueError):
        _read(files)


@pytest.mark.parametrize(("name", "directory"), [
    ("demo", "other"), ("Demo", "Demo"), ("a--b", "a--b"),
    ("-a", "-a"), ("a-", "a-"), ("a_b", "a_b"), ("a" * 65, "a" * 65),
])
def test_name_and_parent_directory_rules(name, directory):
    files = _files(f"name: {json.dumps(name)}\ndescription: Demo\n")
    with pytest.raises(ValueError):
        material.read_standard_skill(files, directory_name=directory)


@pytest.mark.parametrize("name", ["1-demo", "a" * 64])
def test_valid_name_boundaries(name):
    files = _files(f"name: {json.dumps(name)}\ndescription: Demo\n")
    assert material.read_standard_skill(files, directory_name=name).metadata["name"] == name


@pytest.mark.parametrize("extra", [
    "description: duplicate\n",
    "metadata: {author: first, author: second}\n",
    "x: &loop [*loop]\n",
    "x: &loop {again: *loop}\n",
    "x: !!python/object:builtins.object {}\n",
])
def test_duplicate_keys_recursive_aliases_and_object_tags_are_rejected(extra):
    with pytest.raises(ValueError):
        _read(_files(_BASE + extra))


@pytest.mark.parametrize("fields", [
    "", 'description: " "\n', "description: " + "x" * 1025 + "\n",
    'description: Demo\ncompatibility: ""\n',
    "description: Demo\ncompatibility: " + "x" * 501 + "\n",
    "description: Demo\nmetadata: {author: 1}\n",
    "description: Demo\nallowed-tools: [Read]\n",
    "description: Demo\nlicense: [MIT]\n",
])
def test_standard_fields_are_strict(fields):
    with pytest.raises(ValueError):
        _read(_files("name: demo\n" + fields))


@pytest.mark.parametrize("limit", [
    "MAX_PACKAGE_FILES", "MAX_FILE_BYTES", "MAX_PACKAGE_BYTES", "MAX_ANCHOR_BYTES",
])
def test_material_budgets(monkeypatch, limit):
    monkeypatch.setattr(material, limit, 0 if limit == "MAX_PACKAGE_FILES" else 1)
    with pytest.raises(ValueError):
        _read(_files())


@pytest.mark.parametrize("anchor", [bytes([255]), b"# No frontmatter\n", b"---\nname: demo\n"])
def test_anchor_requires_utf8_and_closed_frontmatter(anchor):
    with pytest.raises(ValueError):
        _read({"SKILL.md": anchor})


def test_legacy_protocol_projection_preserves_graph_identity_and_canonical_pin():
    protocol = AbilityProtocol.model_validate({
        "protocol_id": "test.legacy", "protocol_name": "Legacy", "version": "0.0.0",
        "description": "Original protocol", "disclosure": "on_request", "group_id": None,
        "entry_node": "call",
        "nodes": [
            {"node_id": "call", "node_type": "tool", "title": "Original tool",
             "interface_ref": {"kind": "tool", "ref_id": "example.tool"},
             "metadata": {"argument_bindings": {"request": {"context_key": "request"}}}},
            {"node_id": "output", "node_type": "output", "title": "Original output"},
        ],
        "bindings": [{"from_node": "call", "to_node": "output", "label": "done",
                      "is_default": True}],
        "allowed_node_types": [kind.value for kind in ProtocolNodeType],
        "when_to_use": "Existing conditions", "when_not_to_use": "Existing exclusions",
        "output_contract": "Keep output", "repair_notes": "Keep repairs",
        "allow_normal_users": False, "frontend_fields": {"materials": ["entry.json"]},
        "metadata": {"preserve": "yes"}, "tags": ["legacy"],
    })
    before = protocol.model_dump(mode="json")
    pin = sequence_canonical_hash(before)
    views = material.projection_for_protocol(protocol)
    assert set(views) == {"description", "files", "graph"}
    assert views["description"]["description"] == protocol.description
    assert views["files"] == {"status": "absent", "manifest": ()}
    assert views["graph"]["display_only"] is True
    assert views["graph"]["nodes"] is protocol.nodes
    assert views["graph"]["bindings"] is protocol.bindings
    assert views["graph"]["entry_node"] == protocol.entry_node
    assert protocol.model_dump(mode="json") == before
    assert sequence_canonical_hash(protocol.model_dump(mode="json")) == pin
