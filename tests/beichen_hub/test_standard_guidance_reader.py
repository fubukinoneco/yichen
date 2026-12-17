import json
from pathlib import Path
import re
import subprocess
import sys

from jsonschema import Draft202012Validator
import pytest

from core.beichen_hub.agent.messages import TOOL_RESULT_INLINE_MAX_BYTES, _bounded_tool_output
from core.beichen_hub.contracts import ProtocolNodeType
from core.beichen_hub.sequence_protocol.guidance import (
    BEICHEN_OPERATING_GUIDE_ID,
    SEQUENCE_AUTHORING_GUIDE_ID,
    STANDARD_GUIDE_IDS,
    XINGSHI_OPERATING_GUIDE_ID,
    YICHEN_OPERATING_GUIDE_ID,
    StandardGuidanceProvider,
)
from core.beichen_hub.sequence_protocol.guidance_locators import (
    resolve_guidance_locator,
    standard_guidance_locators,
)
from core.beichen_hub.sequence_protocol import guidance_reader
from core.beichen_hub.sequence_protocol.guidance_reader import (
    GUIDANCE_OUTPUT_MAX_BYTES,
    GuidanceReadError,
    StandardGuidanceReader,
    guidance_output_size_bytes,
    require_guidance_output_budget,
    standard_guidance_read_input_schema,
    standard_guidance_read_output_schema,
)
from core.beichen_hub.sequence_protocol.protocol_pin import protocol_content_hash


ROOT = Path(__file__).resolve().parents[2]
DRAFTS = ROOT / "nascabos-research-20261003/guide-consolidation-20261009/drafts"


@pytest.fixture
def reader():
    return StandardGuidanceReader()


def _nodes(protocol):
    return {node.node_id: node for node in protocol.nodes}


def _review_sections(text):
    headers = list(re.finditer(r"(?m)^#{2,3} [^\n]+", text))
    sections = {}
    for index, header in enumerate(headers):
        match = re.match(r"^(?:### ([ABC]-[A-Z]*[0-9]{2}[a-z]?)\b|## ([ABC]-00)\b)", header.group())
        if match is None:
            continue
        section_id = match.group(1) or match.group(2)
        end = headers[index + 1].start() if index + 1 < len(headers) else len(text)
        assert section_id not in sections
        sections[section_id] = text[header.start():end].strip()
    return sections


def test_provider_has_exact_roots_and_semantic_materials_not_a_second_body_registry():
    protocols = StandardGuidanceProvider().load()
    assert tuple(item.protocol_id for item in protocols) == STANDARD_GUIDE_IDS
    assert XINGSHI_OPERATING_GUIDE_ID not in STANDARD_GUIDE_IDS
    for protocol in protocols:
        assert not protocol.bindings
        assert protocol.entry_node == "index"
        assert protocol.allowed_node_types == (ProtocolNodeType.OUTPUT,)
        assert "protocol_markdown" not in protocol.metadata
        workbench = protocol.protocol_id == "yichen.workbench.use_guide"
        assert len(protocol.nodes) > 1
        assert all(node.node_type == ProtocolNodeType.OUTPUT for node in protocol.nodes)
        assert all(node.interface_ref is None for node in protocol.nodes)
        sections = sum(len(node.metadata["guidance_sections"]) for node in protocol.nodes)
        assert sections == 2 if workbench else len(protocol.nodes) < sections
        assert all(len(node.instruction) <= 8192 for node in protocol.nodes)
        nodes = _nodes(protocol)
        used = set()
        for plan in protocol.metadata["standard_guidance"]["purposes"]:
            assert set(plan) == {"purpose", "title", "node_ids"}
            assert len(plan["node_ids"]) == len(set(plan["node_ids"]))
            assert set(plan["node_ids"]) <= nodes.keys()
            used.update(plan["node_ids"])
        assert used == nodes.keys()


def test_compiled_node_materials_preserve_every_review_section_exactly_once():
    for protocol in StandardGuidanceProvider().load():
        if protocol.protocol_id == "yichen.workbench.use_guide":
            from core.beichen_hub.sequence_protocol.official_skills import read_official_skill

            _, skill = read_official_skill(protocol)
            assert skill.body.strip() == _nodes(protocol)["use"].instruction.strip()
            assert "## 对话工作台无头子智能体" in skill.body
            assert "## 北辰快捷提交" in skill.body
            continue
        sources = {node.metadata["guidance_source_review"] for node in protocol.nodes}
        assert len(sources) == 1
        sections = _review_sections((DRAFTS / sources.pop()).read_text(encoding="utf-8"))
        included = []
        for node in protocol.nodes:
            identifiers = node.metadata["guidance_sections"]
            # Compiled raw literals retain exactly one terminal source newline.
            expected = "\n\n".join(sections[section_id] for section_id in identifiers) + "\n"
            if node.node_id == "index":
                assert node.instruction.startswith(expected)
            else:
                assert node.instruction == expected
            included.extend(identifiers)
        assert len(included) == len(set(included))
        assert set(included) == sections.keys()


def test_updated_author_materials_match_review_and_complete_final_output(reader):
    protocol = reader._protocols[SEQUENCE_AUTHORING_GUIDE_ID]
    nodes = _nodes(protocol)
    sections = _review_sections((DRAFTS / "01-SEQUENCE-GUIDE.md").read_text(encoding="utf-8"))
    for node_id in ("mcp", "skill", "composition", "evolution"):
        node = nodes[node_id]
        expected = "\n\n".join(sections[section_id] for section_id in node.metadata["guidance_sections"]) + "\n"
        assert node.instruction == expected
        assert len(node.instruction) <= 8192
    assert "binding_preparation" in nodes["mcp"].instruction
    assert "mcp_program_pin_required" in nodes["mcp"].instruction
    assert "managed_python_factory_stdio_v1" in nodes["mcp"].instruction
    assert "首次执行才在原北辰治理下初始化" in nodes["mcp"].instruction
    assert "beichen_tools_prepare_package" in nodes["skill"].instruction
    assert "不要求普通工具登记" in nodes["skill"].instruction
    assert "owner_binding_pin={definition_hash,owner_pin,program_pins_read}" in nodes["composition"].instruction
    assert "validation_performed=false" in nodes["composition"].instruction
    assert "auto_registered=false" in nodes["composition"].instruction
    assert "definition.content_pin" in nodes["composition"].instruction
    assert "metadata.material_execution_ref=material_ref" in nodes["composition"].instruction
    assert "runtime_dependencies_verified=false" in nodes["composition"].instruction
    assert "withdrawal_superseded" in nodes["evolution"].instruction
    assert "execution_authorized=false" in nodes["evolution"].instruction
    assert "不恢复 active" in nodes["evolution"].instruction
    plans = {plan["purpose"]: plan for plan in protocol.metadata["standard_guidance"]["purposes"]}
    for purpose in ("script", "mcp", "skill", "compose", "evolve_export"):
        plan = plans[purpose]
        output = reader.read(SEQUENCE_AUTHORING_GUIDE_ID, purpose)
        expected = f"# {protocol.protocol_name}\n\n" + "\n\n".join(
            nodes[node_id].instruction for node_id in plan["node_ids"]
        )
        assert output["content"] == expected
        assert output["complete"] is True and output["read_only"] is True
        assert output["included_nodes"] == plan["node_ids"]
        assert output["definition_hash"] == protocol_content_hash(protocol)
        assert guidance_output_size_bytes(output) <= TOOL_RESULT_INLINE_MAX_BYTES
        assert _bounded_tool_output(output) is output
        assert output["content"].endswith(nodes[plan["node_ids"][-1]].instruction)


def test_identity_and_social_relation_guides_expose_offline_qq_without_forged_source(reader):
    identity = reader.read(BEICHEN_OPERATING_GUIDE_ID, "identity_persona")["content"]
    relations = reader.read(BEICHEN_OPERATING_GUIDE_ID, "xingshi_relations")["content"]
    assert "external_channel / qq / 人物QQ号" in identity
    assert "未接入机器人" in identity
    assert "前导零" in identity
    assert "用户填写的 source 字符串" in identity
    assert "明确冲突" in identity
    assert "`stable_endpoint=qq`" in relations
    assert "无须先连接机器人或知道机器人QQ号" in relations
    assert "其他自定义渠道" in relations
    assert "不要求端点在线" in relations
    assert "不能静默选一个或自动重绑" in relations


def test_meme_section_is_discoverable_and_keeps_read_send_and_human_library_boundaries(reader):
    index = reader.read(BEICHEN_OPERATING_GUIDE_ID, "index")["content"]
    result = reader.read(BEICHEN_OPERATING_GUIDE_ID, "memes")
    assert "B-18b" in index and "`memes`" in index
    assert result["included_nodes"] == ["position", "memes"]
    content = result["content"]
    assert "### B-18b 表情库" in content
    assert "每次正文输出最多1个表情包" in content
    assert "默认指令与显式发送工具共享该限制" in content
    assert "只有没有合适表情包时才使用普通 emoji" in content
    assert "无须先调用 catalog、query 或 send" in content
    assert "不展开，不代表没有合适表情包" in content
    assert "自动解析不生成或伪装工具执行" in content
    assert "任一请求标签不匹配即排除" in content
    assert "preview_unavailable" in content
    assert "对话用表情库（非北辰中枢用）" in content
    assert "没有 AI 工具、序轨包或提示注入" in content
    for operation in ("catalog", "query", "inspect", "manage", "import", "send"):
        assert f"`beichen.memes.{operation}`" in content


def test_all_purpose_outputs_are_complete_single_body_and_survive_the_actual_message_gate(reader):
    assert GUIDANCE_OUTPUT_MAX_BYTES <= TOOL_RESULT_INLINE_MAX_BYTES
    input_schema = standard_guidance_read_input_schema()
    output_schema = standard_guidance_read_output_schema()
    Draft202012Validator.check_schema(input_schema)
    Draft202012Validator.check_schema(output_schema)
    validator = Draft202012Validator(output_schema)
    for protocol in StandardGuidanceProvider().load():
        nodes = _nodes(protocol)
        for plan in protocol.metadata["standard_guidance"]["purposes"]:
            result = reader.read(protocol.protocol_id, plan["purpose"])
            validator.validate(result)
            assert result["guide_id"] == protocol.protocol_id
            assert result["definition_hash"] == protocol_content_hash(protocol)
            assert result["complete"] is True
            assert result["read_only"] is True
            assert result["included_nodes"] == plan["node_ids"]
            assert "nodes" not in result and "definition" not in result
            assert guidance_output_size_bytes(result) <= TOOL_RESULT_INLINE_MAX_BYTES
            assert _bounded_tool_output(result) is result
            for node_id in plan["node_ids"]:
                assert result["content"].count(nodes[node_id].instruction) == 1
            assert result["content"].endswith(nodes[plan["node_ids"][-1]].instruction)


@pytest.mark.parametrize("identifier", STANDARD_GUIDE_IDS)
def test_unknown_goal_returns_only_complete_short_index(reader, identifier):
    expected = reader.read(identifier, "index")
    result = reader.read(identifier, "unknown_goal")
    assert result["purpose"] == "index"
    assert result["resolution"] == "unknown_purpose_index"
    assert result["requested_purpose"] == "unknown_goal"
    assert result["included_nodes"] == ["index"]
    assert result["content"] == expected["content"]
    assert result["complete"] is True
    assert len(result["content"]) < 2048


def test_workbench_default_still_reads_the_full_official_skill(reader):
    identifier = "yichen.workbench.use_guide"
    implicit = reader.read(identifier)
    assert implicit["included_nodes"] == ["use"]
    assert implicit["content"] == reader.read(identifier, "use")["content"]
    assert "## 对话工作台无头子智能体" in implicit["content"]
    assert "查看另一对话（包括同项目）按当前权限模式核准" in implicit["content"]
    assert "补充回答不是批准" in implicit["content"]
    assert "不接收插话。追加任务排到下一轮" in implicit["content"]
    assert "过期未执行不等于技能未安装" in implicit["content"]
    assert "yichen-plugin.json" in implicit["content"]


@pytest.mark.parametrize("purpose", ["script", "mcp", "skill"])
def test_author_templates_include_same_source_structure_and_full_common_tail(reader, purpose):
    protocol = StandardGuidanceProvider().load()[0]
    nodes = _nodes(protocol)
    result = reader.read(SEQUENCE_AUTHORING_GUIDE_ID, purpose)
    assert result["included_nodes"] == ["orientation", purpose, "composition", "registration", "use"]
    assert nodes["composition"].instruction in result["content"]
    assert "A-15" in nodes["composition"].instruction
    assert result["content"].endswith(nodes["use"].instruction)


def test_xingshi_first_entry_and_structural_change_include_the_complete_single_boundary(reader):
    protocol = StandardGuidanceProvider().load()[1]
    boundary = _nodes(protocol)["xingshi_boundary"].instruction
    first = reader.read(BEICHEN_OPERATING_GUIDE_ID, "xingshi")
    legacy = reader.read(XINGSHI_OPERATING_GUIDE_ID)
    assert first["content"].count(boundary) == 1
    assert legacy["content"] == first["content"]
    assert legacy["guide_id"] == BEICHEN_OPERATING_GUIDE_ID
    assert legacy["requested_locator"] == XINGSHI_OPERATING_GUIDE_ID
    assert legacy["locator_kind"] == "guide_ref"
    change = reader.read(BEICHEN_OPERATING_GUIDE_ID, "xingshi_change")
    assert change["content"].count(boundary) == 1
    assert change["included_nodes"] == [
        "xingshi_boundary", "xingshi_overview", "xingshi_change", "xingshi_recovery",
    ]
    assert "易辰官方无法提供支援" in change["content"]
    assert "阅读和理解本节不等于获得修改数据库的授权" in change["content"]
    for purpose in ("xingshi_query", "xingshi_revision"):
        routine = reader.read(BEICHEN_OPERATING_GUIDE_ID, purpose)
        assert "xingshi_boundary" not in routine["included_nodes"]
        assert boundary not in routine["content"]
    assert tuple(root["guide_id"] for root in reader.roots()) == STANDARD_GUIDE_IDS


@pytest.mark.parametrize("purpose", ["pixel_character", "pixel_furniture"])
def test_pixel_making_includes_complete_common_material_without_a_copy(reader, purpose):
    protocol = StandardGuidanceProvider().load()[2]
    common = _nodes(protocol)["pixel_common"].instruction
    result = reader.read(YICHEN_OPERATING_GUIDE_ID, purpose)
    assert result["included_nodes"] == ["pixel_common", purpose, "pixel_room"]
    assert result["content"].count(common) == 1
    assert "500..10000 ms" in result["content"]


def test_compatibility_is_an_exact_reference_map_not_wildcard_or_pin_rewrite(reader):
    protocols = {protocol.protocol_id: protocol for protocol in StandardGuidanceProvider().load()}
    for reference in standard_guidance_locators():
        resolved = resolve_guidance_locator(reference)
        assert resolved is not None
        assert resolved.requested_locator == reference
        assert resolved.guide_id in STANDARD_GUIDE_IDS
        purposes = {item["purpose"] for item in protocols[resolved.guide_id].metadata["standard_guidance"]["purposes"]}
        assert resolved.default_purpose in purposes
    design = reader.read("handbooks/xingshi_graph_design_install.md")
    assert design["purpose"] == "xingshi_change"
    assert "xingshi_boundary" in design["included_nodes"]
    workbench = reader.read("manual.yichen.workbench.task_submit")
    assert workbench["guide_id"] == YICHEN_OPERATING_GUIDE_ID
    assert workbench["purpose"] == "workbench_task"
    recovery = reader.read("xingshi.recovery.handbook")
    assert recovery["requested_locator"] == "xingshi.recovery.handbook"
    assert recovery["purpose"] == "xingshi_recovery"
    for unknown in (
        "manual.dynamic_user_package",
        "manual.testing",
        "beichen.unknown.protocol",
        "../../00_project_guidance/README.md",
        str(DRAFTS / "01-SEQUENCE-GUIDE.md"),
    ):
        assert resolve_guidance_locator(unknown) is None
        with pytest.raises(GuidanceReadError) as error:
            reader.read(unknown)
        assert error.value.code == "guidance_locator_unknown"


def test_budget_counts_utf8_json_and_the_final_output_wrapper(reader, monkeypatch):
    non_ascii = {"content": "汉" * 10_000}
    assert len(non_ascii["content"]) < GUIDANCE_OUTPUT_MAX_BYTES
    assert guidance_output_size_bytes(non_ascii) > GUIDANCE_OUTPUT_MAX_BYTES
    with pytest.raises(GuidanceReadError) as error:
        require_guidance_output_budget(non_ascii)
    assert error.value.code == "guidance_output_too_large"
    assert "content" not in error.value.details
    output = reader.read(SEQUENCE_AUTHORING_GUIDE_ID, "script")
    exact = guidance_output_size_bytes(output)
    monkeypatch.setattr(guidance_reader, "GUIDANCE_OUTPUT_MAX_BYTES", exact)
    assert reader.read(SEQUENCE_AUTHORING_GUIDE_ID, "script") == output
    with pytest.raises(GuidanceReadError) as error:
        require_guidance_output_budget({"guide": output})
    assert error.value.details["output_bytes"] == guidance_output_size_bytes({"guide": output})
    assert error.value.details["limit_bytes"] == exact
    monkeypatch.setattr(guidance_reader, "GUIDANCE_OUTPUT_MAX_BYTES", exact - 1)
    with pytest.raises(GuidanceReadError):
        reader.read(SEQUENCE_AUTHORING_GUIDE_ID, "script")


def test_missing_required_source_node_fails_instead_of_returning_partial_content(reader):
    protocol = reader._protocols[BEICHEN_OPERATING_GUIDE_ID]
    reader._protocols[BEICHEN_OPERATING_GUIDE_ID] = protocol.model_copy(update={
        "nodes": [node for node in protocol.nodes if node.node_id != "xingshi_boundary"],
    })
    with pytest.raises(GuidanceReadError) as error:
        reader.read(BEICHEN_OPERATING_GUIDE_ID, "xingshi_change")
    assert error.value.code == "guidance_source_invalid"


def test_cold_read_in_empty_directory_needs_no_services_models_source_markdown_or_writes(tmp_path):
    # Runtime code and declared import archives are not business data.
    # Other resources remain an exact metadata/schema whitelist, never UI/Markdown.
    script = r"""
import builtins, importlib.machinery, io, json, os, pathlib, site, socket, sqlite3, subprocess, sys, sysconfig
sys.dont_write_bytecode = True
sys.path.insert(0, sys.argv[1])
violations = []
def forbidden(*args, **kwargs):
    violations.append(kwargs)
    raise AssertionError("cold guide read crossed the business-data or side-effect fence: " + repr(kwargs))
library_roots = {
    pathlib.Path(path).resolve()
    for path in (
        sysconfig.get_path("purelib"), sysconfig.get_path("platlib"),
        *site.getsitepackages(),
        *( [site.getusersitepackages()] if site.ENABLE_USER_SITE else [] ),
    )
    if path and pathlib.Path(path).name == "site-packages"
}
stdlib_roots = {
    pathlib.Path(path).resolve()
    for path in (getattr(sys, "_stdlib_dir", None), sysconfig.get_path("stdlib"), sysconfig.get_path("platstdlib"))
    if path
}
runtime_prefixes = {
    pathlib.Path(path).resolve()
    for path in (sys.prefix, sys.exec_prefix, sys.base_prefix, sys.base_exec_prefix)
}
runtime_search_paths = {pathlib.Path(path).resolve() for path in sys.path if path}
editable_path_placeholders = {
    placeholder
    for name, module in tuple(sys.modules.items())
    if name.startswith("__editable__")
    and isinstance(placeholder := getattr(module, "PATH_PLACEHOLDER", None), str)
    and placeholder in sys.path
    and any(getattr(hook, "__module__", None) == name for hook in sys.path_hooks)
}
direct_code_roots = {
    path for path in runtime_search_paths
    if path in runtime_prefixes or (path.parent in runtime_prefixes and path.name.casefold() == "dlls")
}
code_suffixes = tuple(
    importlib.machinery.SOURCE_SUFFIXES
    + importlib.machinery.BYTECODE_SUFFIXES
    + importlib.machinery.EXTENSION_SUFFIXES
)

def is_declared_code_location(path):
    if any(path.is_relative_to(root) for root in library_roots):
        return True
    for root in stdlib_roots:
        if path.is_relative_to(root) and "site-packages" not in (part.casefold() for part in path.relative_to(root).parts):
            return True
    return path.parent in direct_code_roots

# Only actual interpreter import entries are archives; no directory-wide ZIP rule.
runtime_archives = {
    path for path in runtime_search_paths
    if path.suffix.lower() == ".zip" and is_declared_code_location(path)
}

def is_permitted_runtime_code(path):
    return path in runtime_archives or (
        path.name.casefold().endswith(code_suffixes) and is_declared_code_location(path)
    )

missing_runtime_archive_reads = []

def note_missing_runtime_archive(file, mode, error):
    if isinstance(file, (str, bytes, os.PathLike)):
        path = pathlib.Path(os.fsdecode(file)).resolve()
        if path in runtime_archives:
            missing_runtime_archive_reads.append((os.fspath(path), mode, error.errno))

official_schemas = (
    "draft3/metaschema.json", "draft4/metaschema.json",
    "draft6/metaschema.json", "draft7/metaschema.json",
    "draft201909/metaschema.json", "draft202012/metaschema.json",
    "draft201909/vocabularies/applicator", "draft201909/vocabularies/content",
    "draft201909/vocabularies/core", "draft201909/vocabularies/format",
    "draft201909/vocabularies/meta-data", "draft201909/vocabularies/validation",
    "draft202012/vocabularies/applicator", "draft202012/vocabularies/content",
    "draft202012/vocabularies/core", "draft202012/vocabularies/format-annotation",
    "draft202012/vocabularies/format-assertion", "draft202012/vocabularies/meta-data",
    "draft202012/vocabularies/unevaluated", "draft202012/vocabularies/validation",
)
schema_assets = set()
for root in library_roots:
    for relative in official_schemas:
        path = (root / "jsonschema_specifications/schemas" / relative).resolve()
        if path.is_relative_to(root) and path.is_file():
            schema_assets.add(path)
def is_permitted_library_resource(file):
    if not isinstance(file, (str, bytes, os.PathLike)):
        return False
    path = pathlib.Path(os.fsdecode(file)).resolve()
    return path in schema_assets or (
        path.name == "entry_points.txt"
        and path.parent.name.endswith((".dist-info", ".egg-info"))
        and path.parent.parent in library_roots
    )
missing_entry_point_probe = (
    pathlib.Path(sys.argv[1]) / "yichen_llm_core.egg-info/entry_points.txt"
).resolve()
def require_permitted_read(file, mode, encoding):
    path_label = os.fsdecode(file) if isinstance(file, (str, bytes, os.PathLike)) else repr(file)
    if any(flag in mode for flag in "wax+"):
        forbidden(path=path_label, mode=mode)
    if isinstance(file, (str, bytes, os.PathLike)):
        path = pathlib.Path(os.fsdecode(file)).resolve()
        if path_label in editable_path_placeholders:
            if mode in ("r", "rb") and encoding in (None, "utf-8") and not path.exists():
                # Editable namespace hooks are import tokens, not readable files.
                raise FileNotFoundError(2, "Editable namespace path is not a file", path_label)
            forbidden(path=path_label, mode=mode, encoding=encoding)
        if path == missing_entry_point_probe:
            if mode == "r" and encoding in (None, "utf-8") and not path.exists():
                # importlib.metadata normally catches this exact absent optional file.
                # Never open workspace metadata; newly present content remains denied.
                raise FileNotFoundError(2, "Optional distribution entry points are absent", os.fspath(path))
            forbidden(path=os.fspath(path), mode=mode, encoding=encoding)
        if is_permitted_runtime_code(path):
            return
    if not is_permitted_library_resource(file):
        forbidden(path=path_label, mode=mode, encoding=encoding)
original_open = builtins.open
original_io_open = io.open
def read_only_open(file, mode="r", buffering=-1, encoding=None, errors=None,
                   newline=None, closefd=True, opener=None):
    require_permitted_read(file, mode, encoding)
    try:
        return original_open(file, mode, buffering, encoding, errors, newline, closefd, opener)
    except FileNotFoundError as error:
        note_missing_runtime_archive(file, mode, error)
        raise
def read_only_io_open(file, mode="r", buffering=-1, encoding=None, errors=None,
                      newline=None, closefd=True, opener=None):
    require_permitted_read(file, mode, encoding)
    try:
        return original_io_open(file, mode, buffering, encoding, errors, newline, closefd, opener)
    except FileNotFoundError as error:
        note_missing_runtime_archive(file, mode, error)
        raise
builtins.open = read_only_open
io.open = read_only_io_open
# Preserve stdlib inheritance and descriptors; deny actual effects through audit.
original_effect_objects = (
    subprocess.Popen, socket.socket, socket.socket.connect, socket.socket.connect_ex,
    sqlite3.connect, pathlib.Path.mkdir, pathlib.Path.read_bytes, os.mkdir, os.makedirs,
)
denied_effect_events = {
    "subprocess.Popen", "os.system", "os.exec", "os.spawn", "os.posix_spawn",
    "os.fork", "os.forkpty", "os.startfile", "os.startfile/2",
    "_winapi.CreateProcess", "_winapi.CreatePipe", "_winapi.CreateNamedPipe",
    "_winapi.OpenProcess", "_winapi.TerminateProcess",
    "socket.__new__", "socket.connect", "socket.bind", "socket.sendto", "socket.sendmsg",
    "socket.getaddrinfo", "socket.gethostbyname", "socket.gethostbyaddr", "socket.getnameinfo",
    "sqlite3.connect", "sqlite3.connect/handle",
    "os.mkdir", "os.remove", "os.rename", "os.rmdir", "os.link", "os.symlink",
    "os.truncate", "os.chmod", "os.chown", "os.utime",
}
write_flags = os.O_WRONLY | os.O_RDWR | os.O_APPEND | os.O_CREAT | os.O_TRUNC | os.O_EXCL
write_flags |= getattr(os, "O_TEMPORARY", 0)
def audit_effect(event, arguments):
    if event in denied_effect_events:
        forbidden(event=event)
    if event == "open":
        path, mode, flags = arguments
        if (mode and any(flag in mode for flag in "wax+")) or flags & write_flags:
            forbidden(event=event, path=path, mode=mode, flags=flags)
        if mode is None:
            require_permitted_read(path, "r", None)
sys.addaudithook(audit_effect)

current_effect_objects = (
    subprocess.Popen, socket.socket, socket.socket.connect, socket.socket.connect_ex,
    sqlite3.connect, pathlib.Path.mkdir, pathlib.Path.read_bytes, os.mkdir, os.makedirs,
)
assert all(before is after for before, after in zip(original_effect_objects, current_effect_objects, strict=True))
class ImportShapePopen(subprocess.Popen):
    pass
class ImportShapeSocket(socket.socket):
    pass
assert issubclass(ImportShapePopen, subprocess.Popen)
assert issubclass(ImportShapeSocket, socket.socket)

# Synthetic audit events prove the hook is active without constructing resources.
effect_probes = (
    ("subprocess.Popen", (None, ["blocked"], None, None)),
    ("socket.__new__", (None, socket.AF_INET, socket.SOCK_STREAM, 0)),
    ("socket.connect", (None, ("127.0.0.1", 9))),
    ("sqlite3.connect", (":memory:",)),
    ("os.mkdir", ("blocked-directory", 0o777, -1)),
    ("_winapi.CreateProcess", (None, "blocked", None)),
    ("_winapi.CreatePipe", ()),
    ("_winapi.CreateNamedPipe", ("blocked", 0, 0)),
    ("open", ("runtime-business-data.json", "w", os.O_WRONLY | os.O_CREAT)),
    ("open", ("runtime-business-data.json", None, os.O_RDWR)),
    ("open", ("runtime-business-data.json", None, os.O_RDONLY)),
)
for event, arguments in effect_probes:
    try:
        sys.audit(event, *arguments)
    except AssertionError:
        pass
    else:
        raise AssertionError("audit effect fence did not reject " + event)
blocked = [
    pathlib.Path(sys.argv[1]) / "nascabos-research-20261003/guide-consolidation-20261009/drafts/01-SEQUENCE-GUIDE.md",
    pathlib.Path(sys.argv[1]) / "runtime-business-data.json",
    pathlib.Path(sys.argv[1]) / "runtime-business-data.py",
    pathlib.Path(sys.argv[1]) / "python313.zip",
    pathlib.Path(sys.argv[1]) / "core/beichen_hub/native_ui/index.html",
    pathlib.Path("entry_points.txt"),
]
for root in library_roots:
    blocked.extend([
        root / "arbitrary-data.json", root / "example.dist-info/METADATA",
        root / "jsonschema_specifications/schemas/not_official.json",
    ])
for root in stdlib_roots:
    assert is_permitted_runtime_code(root / "__init__.py")
    blocked.extend([
        root / "business-data.json", root / "manual.md", root / "ui.html",
        root / "ui.css", root / "ui.js", root / "unlisted-library.zip",
    ])
    if root / "site-packages" not in library_roots:
        blocked.append(root / "site-packages/unlisted/module.py")
for root in library_roots:
    assert is_permitted_runtime_code(root / "declared_module.py")
for root in runtime_prefixes:
    blocked.extend([root / "arbitrary-data.json", root / "unlisted-library.zip", root / "other-tree/module.py"])
assert all(is_permitted_runtime_code(path) for path in runtime_archives)
assert all(not is_permitted_runtime_code(path.resolve()) for path in blocked)
for path in runtime_archives | {root / "__init__.py" for root in stdlib_roots | library_roots}:
    try:
        require_permitted_read(path, "w", None)
    except AssertionError:
        pass
    else:
        raise AssertionError("runtime code allowance admitted a write mode")
for path in blocked:
    for read in (path.read_text, path.read_bytes, lambda: builtins.open(path, "r"), lambda: io.open(path, "rb")):
        try:
            read()
        except AssertionError:
            pass
        else:
            raise AssertionError("read fence allowed non-whitelisted data")
for root in library_roots:
    try:
        io.open(root / "example.dist-info/entry_points.txt", "w")
    except AssertionError:
        pass
    else:
        raise AssertionError("metadata exception allowed a write")
for open_file in (builtins.open, io.open):
    for placeholder in editable_path_placeholders:
        for mode in ("r", "rb"):
            try:
                open_file(placeholder, mode)
            except FileNotFoundError as error:
                assert error.errno == 2 and error.filename == placeholder
            else:
                raise AssertionError("editable path token did not preserve FileNotFoundError")
        for file, mode in ((placeholder, "w"), (placeholder, "r+"), (placeholder + "/business-data.json", "r")):
            try:
                open_file(file, mode)
            except AssertionError:
                pass
            else:
                raise AssertionError("editable path token admitted a file or write")
    for read in (
        lambda: open_file(missing_entry_point_probe),
        lambda: open_file(missing_entry_point_probe, "r", -1, None),
        lambda: open_file(missing_entry_point_probe, "r", -1, "utf-8"),
        lambda: open_file(missing_entry_point_probe, mode="r", encoding="utf-8"),
    ):
        try:
            read()
        except FileNotFoundError as error:
            assert error.errno == 2 and pathlib.Path(error.filename) == missing_entry_point_probe
        else:
            raise AssertionError("absent exact metadata probe did not preserve FileNotFoundError")
    for mode, encoding in (("rb", None), ("r", "utf-16"), ("w", "utf-8")):
        for read in (
            lambda: open_file(missing_entry_point_probe, mode, -1, encoding),
            lambda: open_file(missing_entry_point_probe, mode, encoding=encoding),
        ):
            try:
                read()
            except AssertionError:
                pass
            else:
                raise AssertionError("missing metadata probe allowed an unapproved mode")
before_reader_violations = len(violations)
before_reader_missing_archives = len(missing_runtime_archive_reads)
from core.beichen_hub.sequence_protocol.guidance_reader import StandardGuidanceReader
import core.beichen_hub as hub
assert "core.beichen_hub.native_frontend" not in sys.modules
assert {"NativeFrontendAdapter", "NativePseudoFrontend"}.issubset(hub.__all__)
assert {"NativeFrontendAdapter", "NativePseudoFrontend"}.issubset(dir(hub))
assert "core.beichen_hub.native_frontend" not in sys.modules
reader = StandardGuidanceReader()
result = reader.read("yichen.framework.operating_guide", "pixel_character")
assert result["complete"] is True and result["read_only"] is True
assert "C-P04" in result["content"] and "C-PC06" in result["content"]
assert os.listdir(".") == []
roots = [root["guide_id"] for root in reader.roots()]
assert "core.beichen_hub.native_frontend" not in sys.modules
assert len(violations) == before_reader_violations, violations[before_reader_violations:]
assert all(
    pathlib.Path(path) in runtime_archives and errno == 2
    for path, mode, errno in missing_runtime_archive_reads[before_reader_missing_archives:]
)
print(json.dumps(roots))
"""
    result = subprocess.run(
        [sys.executable, "-B", "-c", script, str(ROOT)],
        cwd=tmp_path,
        capture_output=True,
        text=True,
        timeout=30,
    )
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout) == list(STANDARD_GUIDE_IDS)
    assert list(tmp_path.iterdir()) == []


def test_native_frontend_public_exports_are_lazy_real_and_keep_factory_contract(tmp_path):
    # A fresh process checks discovery before loading the real UI exports.
    script = r"""
import json, os, pathlib, sys, types
sys.dont_write_bytecode = True
sys.path.insert(0, sys.argv[1])
ui_root = (pathlib.Path(sys.argv[1]) / "core/beichen_hub/native_ui").resolve()
ui_reads = set()
violations = []
denied_events = {
    "subprocess.Popen", "os.system", "os.exec", "os.spawn", "os.posix_spawn",
    "os.fork", "os.forkpty", "os.startfile", "os.startfile/2",
    "_winapi.CreateProcess", "_winapi.CreatePipe", "_winapi.CreateNamedPipe",
    "_winapi.OpenProcess", "_winapi.TerminateProcess",
    "socket.__new__", "socket.connect", "socket.bind", "socket.sendto", "socket.sendmsg",
    "socket.getaddrinfo", "socket.gethostbyname", "socket.gethostbyaddr", "socket.getnameinfo",
    "sqlite3.connect", "sqlite3.connect/handle",
    "os.mkdir", "os.remove", "os.rename", "os.rmdir", "os.link", "os.symlink",
    "os.truncate", "os.chmod", "os.chown", "os.utime",
}
write_flags = os.O_WRONLY | os.O_RDWR | os.O_APPEND | os.O_CREAT | os.O_TRUNC | os.O_EXCL
write_flags |= getattr(os, "O_TEMPORARY", 0)

def audit_effect(event, arguments):
    denied = event in denied_events
    if event == "open":
        path, mode, flags = arguments
        denied = bool((mode and any(flag in mode for flag in "wax+")) or flags & write_flags)
        if not denied and isinstance(path, (str, bytes, os.PathLike)):
            path = pathlib.Path(os.fsdecode(path)).resolve()
            if path.parent == ui_root and path.suffix in (".html", ".css", ".js"):
                ui_reads.add(path.name)
    if denied:
        violations.append(event)
        raise AssertionError("public export check attempted a business effect: " + event)
sys.addaudithook(audit_effect)

import core.beichen_hub as hub
names = ("NativeFrontendAdapter", "NativePseudoFrontend")
assert "core.beichen_hub.native_frontend" not in sys.modules
assert all(name in hub.__all__ and name not in vars(hub) for name in names)
assert set(names).issubset(dir(hub))
try:
    hub.unavailable_public_export
except AttributeError as error:
    assert "unavailable_public_export" in str(error)
else:
    raise AssertionError("unknown public export did not raise AttributeError")
assert "core.beichen_hub.native_frontend" not in sys.modules and not ui_reads

from core.beichen_hub import NativeFrontendAdapter, NativePseudoFrontend
from core.beichen_hub import native_frontend
assert NativeFrontendAdapter is native_frontend.NativeFrontendAdapter
assert NativePseudoFrontend is native_frontend.NativePseudoFrontend
assert isinstance(NativeFrontendAdapter, type) and isinstance(NativePseudoFrontend, type)
assert hub.NativeFrontendAdapter is vars(hub)[names[0]] is NativeFrontendAdapter
assert hub.NativePseudoFrontend is vars(hub)[names[1]] is NativePseudoFrontend
namespace = {}
exec("from core.beichen_hub import *", namespace)
assert all(name in namespace for name in hub.__all__)
assert namespace[names[0]] is NativeFrontendAdapter and namespace[names[1]] is NativePseudoFrontend
template = native_frontend._PAGE_TEMPLATE
assert isinstance(template, str) and "<html" in template
assert "{{NATIVE_UI_STYLES}}" not in template and "{{NATIVE_UI_SCRIPTS}}" not in template
assert "<style>" in template and "<script>" in template
assert template.partition("<style>")[2].partition("</style>")[0].strip()
assert template.partition("<script>")[2].partition("</script>")[0].strip()
assert {"index.html", "shell.css", "bootstrap.js", "standard-guidance.css", "standard-guidance.js"}.issubset(ui_reads)

# Only the application dependencies are fake; factory and both classes are real.
role_settings = object()
application = types.SimpleNamespace(
    project_root=pathlib.Path("."),
    available_model_routes=lambda: [],
    activate_model_routes=lambda *args, **kwargs: None,
    model_role_settings=role_settings,
)
submitter = lambda event: None
frontend = hub.BeichenApplication.create_native_frontend(
    application, port=0, access_token="public-export-test-token", embedded=True,
    event_submitter=submitter,
)
assert type(frontend) is NativePseudoFrontend
assert type(frontend.adapter) is NativeFrontendAdapter
assert frontend.application is application and frontend.adapter.application is application
assert frontend.adapter._event_submitter is submitter and frontend.settings._roles is role_settings
assert frontend.url == "http://127.0.0.1:0"
assert frontend.embed_url == frontend.access_url == frontend.url + "/settings#access_token=public-export-test-token"
assert frontend._server is None and frontend._thread is None
assert frontend._test_attachment_directory is None
assert not violations, violations
assert os.listdir(".") == []
print(json.dumps({"exports": list(names), "factory": True}))
"""
    result = subprocess.run(
        [sys.executable, "-B", "-c", script, str(ROOT)],
        cwd=tmp_path,
        capture_output=True,
        text=True,
        timeout=30,
    )
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout) == {
        "exports": ["NativeFrontendAdapter", "NativePseudoFrontend"],
        "factory": True,
    }
    assert list(tmp_path.iterdir()) == []
