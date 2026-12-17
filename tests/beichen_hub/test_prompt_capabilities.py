import pytest
from jsonschema import Draft202012Validator

from core.beichen_hub import (
    AbilityGroup,
    AbilityProtocolRegistry,
    CapabilityCatalogSnapshot,
    CapabilityDefinition,
    CapabilityPackage,
    CompositeContextProvider,
    JsonPersonaStateStore,
    PromptManager,
    PromptModuleId,
    PromptingConfig,
    ProtocolDisclosure,
    StaticAbilityProtocolProvider,
)
from core.beichen_hub.capabilities.builtins import FoundationCapabilityProvider
from core.beichen_hub.capabilities.packages import (
    DEFAULT_PACKAGE_OPERATION_GUIDE,
    package_operation_guide,
)
from core.beichen_hub.contracts import ControlMode, new_invocation_id, new_run_id
from core.beichen_hub.prompting.modules.tool_navigation import _render_capability_catalog
from core.llm_core import LLMInput, LLMRequest, LLMRoute, Operation

from .runtime_factories import dictionary_protocol, message_event


class CountingCatalogProvider:
    def __init__(self) -> None:
        self.calls = 0

    def snapshot(self, work_mode, control_mode):
        self.calls += 1
        return CapabilityCatalogSnapshot.create(
            generation=7,
            work_mode_id=work_mode.definition.mode_id,
            control_mode=control_mode,
            capabilities=[
                CapabilityDefinition(
                    capability_id="project.echo",
                    llm_name="project_echo",
                    description="Echo a value.",
                )
            ],
        )


class AuthorityCatalogProvider:
    def snapshot(self, work_mode, control_mode):
        return CapabilityCatalogSnapshot.create(
            generation=11,
            work_mode_id=work_mode.definition.mode_id,
            control_mode=control_mode,
            capabilities=[
                CapabilityDefinition(
                    capability_id="engineering.fs.read_file",
                    llm_name="engineering_fs_read_file",
                    description="Read a file directly.",
                ),
                CapabilityDefinition(
                    capability_id="beichen.explore.package",
                    llm_name="beichen_explore_package",
                    description="Explore capability packages.",
                ),
                CapabilityDefinition(
                    capability_id="beichen.sequence.run_protocol",
                    llm_name="beichen_sequence_run_protocol",
                    description="Run an approved ability protocol.",
                    package_id="beichen.core.package",
                ),
                CapabilityDefinition(
                    capability_id="beichen.sequence.list_protocols",
                    llm_name="beichen_sequence_list_protocols",
                    description="List ability protocols.",
                    package_id="beichen.core.package",
                ),
            ],
            packages=[
                CapabilityPackage(
                    package_id="beichen.core.package",
                    display_name="北辰中枢工具包",
                    description="北辰中枢非基础能力工具包。",
                    parent_package_id=None,
                ),
            ],
        )


def _event_with_authority(role: str):
    event = message_event(f"prompt:auth:{role}")
    source = event.source.model_copy(
        update={
            "metadata": {
                # Raw legacy metadata is intentionally not an authorization
                # input for Beichen's catalog.
                "authorization": {"role": role},
            }
        }
    )
    return event.model_copy(update={"source": source})


def test_prompt_uses_one_catalog_snapshot_for_navigation_and_tools(
    tmp_path,
) -> None:
    provider = CountingCatalogProvider()
    manager = PromptManager(
        config=PromptingConfig(),
        persona_store=JsonPersonaStateStore(tmp_path / "persona.json"),
        context_retriever=CompositeContextProvider(),
        tool_navigation_provider=provider,
    )
    event = _event_with_authority("core_admin")
    assembly = manager.assemble(
        root_event=event,
        trigger_event=event,
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
    )

    assert provider.calls == 1
    assert assembly.capability_catalog == (
        assembly.snapshot.capability_catalog
    )
    assert assembly.snapshot.control_mode.value == "project"
    navigation = next(
        module
        for module in assembly.snapshot.modules
        if module.module_id == PromptModuleId.TOOL_NAVIGATION
    )
    assert assembly.capability_catalog.catalog_hash not in navigation.rendered_content
    assert "hash=" not in navigation.rendered_content
    assert "generation=" not in navigation.rendered_content
    assert "project.echo" in navigation.rendered_content
    assert [tool.name for tool in assembly.capability_catalog.tools] == [
        "project_echo"
    ]

    request = LLMRequest(
        route=LLMRoute(channel_id="channel", model_id="model"),
        operation=Operation.CHAT,
        input=LLMInput(messages=assembly.messages),
        tools=assembly.capability_catalog.tools,
    )
    assert request.tools == assembly.snapshot.capability_catalog.tools


@pytest.mark.parametrize(
    ("root_ids", "shared"),
    [
        ((), False),
        (("beichen.behavior.governance",), False),
        (("beichen.behavior.automation", "beichen.behavior.governance"), False),
        (("beichen.behavior.automation", "beichen.behavior.governance", "beichen.behavior.system"), True),
        (("beichen.behavior.automation", "beichen.behavior.system"), True),
    ],
)
def test_navigation_only_shares_multiple_identical_root_package_guides(root_ids, shared) -> None:
    packages = [
        CapabilityPackage(package_id=package_id, display_name=f"Package {index}", description="Purpose.")
        for index, package_id in enumerate(root_ids)
    ]
    if root_ids:
        packages.append(CapabilityPackage(
            package_id=f"{root_ids[0]}.child", display_name="Nested only", description="Nested purpose.",
            parent_package_id=root_ids[0],
        ))
    catalog = CapabilityCatalogSnapshot.create(
        generation=1, work_mode_id=1, control_mode=ControlMode.PROJECT,
        capabilities=[CapabilityDefinition(capability_id="beichen.explore.package",
            llm_name="beichen_explore_package", description="Explore one package.")],
        packages=packages,
    )

    lines = _render_capability_catalog(catalog).splitlines()
    shared_line = "展开下方未单列专属 Guide 的根包时：" + DEFAULT_PACKAGE_OPERATION_GUIDE
    root_cards = [line for line in lines if line.startswith("- [tool_package]")]
    assert "Nested only" not in "\n".join(lines)
    assert len(root_cards) == len(root_ids)
    assert lines.count(shared_line) == int(shared)
    if shared:
        assert lines.index(shared_line) + 1 == lines.index(root_cards[0])
    for index, (card, package_id) in enumerate(zip(root_cards, root_ids, strict=True)):
        guide = package_operation_guide(package_id)
        suffix = "" if shared and guide == DEFAULT_PACKAGE_OPERATION_GUIDE else f" Guide: {guide}"
        assert card == f"- [tool_package] Package {index} (package_id={package_id}): Purpose.{suffix}"
    if root_ids:
        assert "需要查看已知工具包时，给 beichen_explore_package 传上面原样的 package_id，不传中文显示名。" in lines


def test_request_input_tool_description_limits_lookup_to_the_missing_information(tmp_path) -> None:
    persona = JsonPersonaStateStore(tmp_path / "persona.json")
    definition = next(
        item.definition for item in FoundationCapabilityProvider(persona).load()
        if item.definition.capability_id == "beichen.request_input"
    )
    tool = definition.to_tool_definition()
    assert tool.name == "beichen_request_input"
    assert tool.parameters["required"] == ["prompt"]
    assert set(tool.parameters["properties"]) == {"prompt", "expected_format", "options"}
    assert tool.parameters["additionalProperties"] is False
    assert tool.strict is True
    validator = Draft202012Validator(tool.parameters)
    question = {"prompt": "Which file?"}
    assert validator.is_valid(question)
    assert validator.is_valid({**question, "expected_format": {"type": "string"}, "options": ["A", "B", "C"]})
    for invalid_options in ("A", ["A", "B", "C", "D"], [1], [" \t"], ["A" * 241]):
        assert not validator.is_valid({**question, "options": invalid_options})
    assert "只核对有望补足当前缺口的可信来源，已有合用证据直接复用" in tool.description
    assert "仍缺只有用户能提供的必要信息" in tool.description
    assert "能力/记忆/状态检索" not in tool.description
    assert "已有记账且有需保留的新进展才先更新" in tool.description
    assert "唯一的工具调用" in tool.description
    assert "同一 Run 和逻辑线程恢复" in tool.description
    assert "不得索取密码、token 或其他认证秘密" in tool.description


def test_prompt_discloses_core_sequence_protocols_and_snapshots_them(
    tmp_path,
) -> None:
    provider = CountingCatalogProvider()
    protocol = dictionary_protocol(disclosure=ProtocolDisclosure.CORE)
    sequence_registry = AbilityProtocolRegistry(
        providers=(StaticAbilityProtocolProvider("test", (protocol,)),),
        groups=(
            AbilityGroup(
                group_id="language",
                group_name="Language",
                protocol_ids=["example.dictionary_answering"],
                disclosure=ProtocolDisclosure.CORE,
            ),
        ),
    )
    sequence_registry.start()
    try:
        manager = PromptManager(
            config=PromptingConfig(),
            persona_store=JsonPersonaStateStore(tmp_path / "persona.json"),
            context_retriever=CompositeContextProvider(),
            tool_navigation_provider=provider,
            sequence_protocol_provider=sequence_registry,
        )
        event = _event_with_authority("core_admin")
        assembly = manager.assemble(
            root_event=event,
            trigger_event=event,
            run_id=new_run_id(),
            invocation_id=new_invocation_id(),
        )

        navigation = next(
            module
            for module in assembly.snapshot.modules
            if module.module_id == PromptModuleId.TOOL_NAVIGATION
        )
        assert "Available ability protocols" in navigation.rendered_content
        assert "example.dictionary_answering" in navigation.rendered_content
        assert "normal_users=" not in navigation.rendered_content
        assert "Protocol packages" in navigation.rendered_content
        assert assembly.sequence_protocol_catalog is not None
        assert assembly.snapshot.sequence_protocol_catalog == (
            assembly.sequence_protocol_catalog
        )
        assert [
            item.protocol_id
            for item in assembly.sequence_protocol_catalog.protocols
        ] == ["example.dictionary_answering"]
    finally:
        sequence_registry.stop()


def test_prompt_keeps_tools_and_protocols_identical_for_all_speaker_roles(
    tmp_path,
) -> None:
    open_protocol = dictionary_protocol(
        disclosure=ProtocolDisclosure.CORE,
        allow_normal_users=True,
    )
    closed_protocol = dictionary_protocol(
        disclosure=ProtocolDisclosure.CORE,
    ).model_copy(
        update={
            "protocol_id": "example.closed_admin_protocol",
            "protocol_name": "Closed admin protocol",
            "allow_normal_users": False,
        }
    )
    third_protocol = dictionary_protocol(
        disclosure=ProtocolDisclosure.CORE,
        allow_normal_users=False,
    ).model_copy(
        update={
            "protocol_id": "example.third_protocol",
            "protocol_name": "Third protocol",
        }
    )
    sequence_registry = AbilityProtocolRegistry(
        providers=(
            StaticAbilityProtocolProvider(
                "test",
                (open_protocol, closed_protocol, third_protocol),
            ),
        ),
        groups=(
            AbilityGroup(
                group_id="language",
                group_name="Language",
                protocol_ids=[
                    "example.dictionary_answering",
                    "example.closed_admin_protocol",
                    "example.third_protocol",
                ],
                disclosure=ProtocolDisclosure.CORE,
            ),
        ),
    )
    sequence_registry.start()
    try:
        manager = PromptManager(
            config=PromptingConfig(),
            persona_store=JsonPersonaStateStore(tmp_path / "persona.json"),
            context_retriever=CompositeContextProvider(),
            tool_navigation_provider=AuthorityCatalogProvider(),
            sequence_protocol_provider=sequence_registry,
        )
        assemblies = []
        for role in (
            "core_admin",
            "secondary_admin",
            "user",
            "restricted_user",
            "denied",
        ):
            event = _event_with_authority(role)
            assemblies.append(
                manager.assemble(
                    root_event=event,
                    trigger_event=event,
                    run_id=new_run_id(),
                    invocation_id=new_invocation_id(),
                )
            )

        reference = assemblies[0]
        reference_navigation = next(
            module
            for module in reference.snapshot.modules
            if module.module_id == PromptModuleId.TOOL_NAVIGATION
        )
        rendered = reference_navigation.rendered_content
        assert "engineering.fs.read_file" in rendered
        assert "[tool_package] 北辰中枢工具包" in rendered
        assert "package_id=beichen.core.package" in rendered
        assert "beichen_list_capabilities" not in rendered
        assert "已在此列出的协议数量或清单，直接依据本目录回答" in rendered
        assert "yichen_current_capabilities" not in rendered
        assert "yichen_search_tools" not in rendered
        assert "beichen.explore.package" in rendered
        assert "example.dictionary_answering" in rendered
        assert "example.closed_admin_protocol" in rendered
        assert "normal_users" not in rendered
        assert "beichen_sequence_run_protocol" in {
            item.name for item in reference.capability_catalog.tools
        }
        assert len(reference.sequence_protocol_catalog.protocols) == 3

        for assembly in assemblies[1:]:
            navigation = next(
                module
                for module in assembly.snapshot.modules
                if module.module_id == PromptModuleId.TOOL_NAVIGATION
            )
            catalog = assembly.capability_catalog.model_dump(mode="json")
            reference_catalog = reference.capability_catalog.model_dump(
                mode="json"
            )
            catalog.pop("created_at", None)
            reference_catalog.pop("created_at", None)
            assert catalog == reference_catalog
            protocols = assembly.sequence_protocol_catalog.model_dump(
                mode="json"
            )
            reference_protocols = (
                reference.sequence_protocol_catalog.model_dump(mode="json")
            )
            protocols.pop("created_at", None)
            reference_protocols.pop("created_at", None)
            assert protocols == reference_protocols
            assert navigation.rendered_content == rendered
    finally:
        sequence_registry.stop()
