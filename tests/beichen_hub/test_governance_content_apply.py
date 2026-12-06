from __future__ import annotations

import hashlib
import json
import threading
from pathlib import Path
from types import SimpleNamespace

import pytest

from core.beichen_hub import (
    CapabilityKind,
    JsonPersonaStateStore,
    WorkModeDefinition,
    WorkModeSelectionSource,
)
from core.beichen_hub.errors import HubRuntimeError
from core.beichen_hub.governance.content_apply import (
    CONTENT_APPLY_OPERATION,
    CONTENT_FREEZE_OPERATION,
    CONTENT_READ_OPERATION,
    ContentApplyOwner,
    ContentApplyTransportError,
    GovernanceApplyCommand,
)
from core.beichen_hub.sidecar import SidecarRoots
from core.beichen_hub.sidecar_application import SidecarApplicationRuntime
from core.beichen_hub.sidecar_protocol import SidecarRequest


class _SwitchBarrier:
    def __init__(self) -> None:
        self.events: list[str] = []

    def begin_personality_model_switch(self) -> None:
        self.events.append("begin")

    def finish_personality_model_switch(self) -> None:
        self.events.append("finish")


class _Responder:
    def __init__(self) -> None:
        self.result: dict[str, object] | None = None
        self.failure: tuple[str, bool] | None = None

    def complete(self, payload: dict[str, object]) -> bool:
        self.result = payload
        return True

    def fail(self, code: str, *, retryable: bool = False) -> bool:
        self.failure = (code, retryable)
        return True


def _write_candidate(root: Path, name: str, payload: object) -> tuple[str, int]:
    encoded = (json.dumps(payload, ensure_ascii=False, indent=2) + "\n").encode(
        "utf-8"
    )
    path = root / name
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(encoded)
    return hashlib.sha256(encoded).hexdigest(), len(encoded)


def _static_target(store: JsonPersonaStateStore) -> dict[str, object]:
    state = store.snapshot()
    return {
        "schema_version": "1.0",
        "personality": state.personality,
        "work_modes": [
            {
                "mode_id": mode.mode_id,
                "title": mode.title,
                "prompt": mode.prompt,
            }
            for mode in state.work_modes
        ],
    }


def _command(
    *,
    kind: str,
    candidate_ref: str,
    candidate_sha256: str,
    candidate_byte_length: int,
    base_revision: str,
    proposal_id: str = "proposal-1",
) -> GovernanceApplyCommand:
    return GovernanceApplyCommand.model_validate(
        {
            "proposal_id": proposal_id,
            "kind": kind,
            "candidate_ref": candidate_ref,
            "candidate_sha256": candidate_sha256,
            "candidate_byte_length": candidate_byte_length,
            "base_revision": base_revision,
            "governance_revision": 7,
        }
    )


def test_current_static_migration_freeze_applies_whole_modes_preserving_target_runtime_and_appearance(tmp_path):
    from core.beichen_hub.contracts.work_mode import PersonaAppearance
    store = JsonPersonaStateStore(tmp_path / "persona.json")
    baseline = store.snapshot().model_copy(update={"appearance": PersonaAppearance(ai_name="Target name")})
    store.replace_governed_static_state(baseline, expected_base_revision=store.static_revision())
    store.upsert_work_mode(WorkModeDefinition(mode_id=2, title="Current mode", prompt="Current prompt"))
    store.switch_work_mode("synthetic-target-scope", 2, source=WorkModeSelectionSource.USER_ACTION)
    for kind in (CapabilityKind.TOOL, CapabilityKind.PLUGIN, CapabilityKind.SKILL):
        store.set_capability_enabled(2, kind, "synthetic-preserved-switch", False)
    before = store.snapshot()
    barrier = _SwitchBarrier()
    owner = ContentApplyOwner(candidate_root=tmp_path / "candidates", persona_store=store, switch_barrier=barrier)
    source = {"schema_version": "1.0", "personality": "Current source Persona", "work_modes": [
        {"mode_id": 1, "title": "Imported default", "prompt": "Imported default prompt"},
        {"mode_id": 2, "title": "Imported selected", "prompt": "Imported selected prompt"},
        {"mode_id": 3, "title": "Imported new", "prompt": "Imported new prompt"}]}
    frozen = owner.freeze_migration_static_candidate(source)
    assert store.snapshot() == before and "applied" not in frozen
    command = _command(kind="persona_update", **frozen["frozen"])
    receipt = owner.execute(command)
    assert receipt.applied and barrier.events == ["begin", "finish"]
    actual = store.snapshot()
    assert actual.personality == source["personality"] and actual.active_work_modes == before.active_work_modes
    assert actual.appearance == before.appearance
    assert [{"mode_id": mode.mode_id, "title": mode.title, "prompt": mode.prompt} for mode in actual.work_modes] == source["work_modes"]
    for field in ("tools", "plugins", "skills"):
        assert getattr(actual.work_modes[1], field) == getattr(before.work_modes[1], field)
    readback = owner.read_migration_static_receipt(command=command.model_dump(mode="json"),
        owner_receipt_sha256=receipt.owner_receipt_sha256, target_static_sha256=frozen["target_static_sha256"])
    assert readback["matched"] and readback["owner_revision"] == frozen["target_static_sha256"]
    duplicate = owner.execute(command)
    assert duplicate.applied and duplicate.owner_receipt_sha256 == receipt.owner_receipt_sha256
    store.update_personality("A later normal Persona edit")
    # Before a durable confirmation this is a conflict; the native ledger,
    # not this live read, preserves already confirmed historical completion.
    assert owner.read_migration_static_receipt(command=command.model_dump(mode="json"),
        owner_receipt_sha256=receipt.owner_receipt_sha256, target_static_sha256=frozen["target_static_sha256"])["matched"] is False


def test_current_static_migration_rejects_imported_grants_selections_and_active_mode_deletion(tmp_path):
    store = JsonPersonaStateStore(tmp_path / "persona.json")
    store.upsert_work_mode(WorkModeDefinition(mode_id=2, title="Live mode"))
    store.switch_work_mode("synthetic-scope", 2, source=WorkModeSelectionSource.USER_ACTION)
    owner = ContentApplyOwner(candidate_root=tmp_path / "candidates", persona_store=store, switch_barrier=_SwitchBarrier())
    source = _static_target(store)
    for field, value in (("active_work_modes", {"copied-scope": 1}), ("work_mode_selection", {"scope_key": "copied", "mode_id": 1}),
                         ("schema_version", "old-unsupported")):
        with pytest.raises(ValueError):
            owner.freeze_migration_static_candidate({**source, field: value})
    grant = {**source, "work_modes": [{**source["work_modes"][0], "tools": {"default_enabled": True}}]}
    with pytest.raises(ValueError):
        owner.freeze_migration_static_candidate(grant)
    with pytest.raises(ValueError, match="active_work_mode_delete_forbidden"):
        owner.freeze_migration_static_candidate({**source, "work_modes": source["work_modes"][:1]})
    assert store.snapshot().active_work_modes["synthetic-scope"] == 2


def test_current_static_migration_base_conflict_and_foreign_owner_receipt_never_confirm(tmp_path):
    store = JsonPersonaStateStore(tmp_path / "persona.json")
    owner = ContentApplyOwner(candidate_root=tmp_path / "candidates", persona_store=store, switch_barrier=_SwitchBarrier())
    frozen = owner.freeze_migration_static_candidate({**_static_target(store), "personality": "Imported"})
    command = _command(kind="persona_update", **frozen["frozen"])
    store.update_personality("Concurrent target edit")
    receipt = owner.execute(command)
    assert receipt.applied is False and "base_revision_mismatch" in receipt.failure_code
    with pytest.raises(ValueError, match="receipt_changed"):
        owner.read_migration_static_receipt(command=command.model_dump(mode="json"),
            owner_receipt_sha256="0" * 64, target_static_sha256=frozen["target_static_sha256"])
    assert store.snapshot().personality == "Concurrent target edit"


def test_current_static_migration_source_appearance_is_part_of_whole_owner_readback(tmp_path):
    from core.beichen_hub.contracts.work_mode import PersonaAppearance
    store = JsonPersonaStateStore(tmp_path / "persona.json")
    owner = ContentApplyOwner(candidate_root=tmp_path / "candidates", persona_store=store, switch_barrier=_SwitchBarrier())
    source = {**_static_target(store), "appearance": PersonaAppearance(ai_name="Imported current name").model_dump(mode="json")}
    frozen = owner.freeze_migration_static_candidate(source)
    command = _command(kind="persona_update", **frozen["frozen"])
    receipt = owner.execute(command)
    assert receipt.applied and store.snapshot().appearance.ai_name == "Imported current name"
    assert owner.read_migration_static_receipt(command=command.model_dump(mode="json"),
        owner_receipt_sha256=receipt.owner_receipt_sha256, target_static_sha256=frozen["target_static_sha256"])["matched"]
    with pytest.raises(ValueError, match="receipt_changed"):
        owner.read_migration_static_receipt(command=command.model_dump(mode="json"),
            owner_receipt_sha256=receipt.owner_receipt_sha256, target_static_sha256="a" * 64)


def test_reflection_freeze_rejects_target_changed_since_model_read(tmp_path):
    store = JsonPersonaStateStore(tmp_path / "persona.json")
    owner = ContentApplyOwner(candidate_root=tmp_path / "candidates", persona_store=store, switch_barrier=_SwitchBarrier())
    with pytest.raises(ValueError, match="reflection_target_changed"):
        owner.freeze_candidate(kind="persona_update", personality="New candidate", expected_prompt_sha256="0" * 64)
    frozen = owner.freeze_candidate(
        kind="persona_update", personality="New candidate",
        expected_prompt_sha256=hashlib.sha256(store.snapshot().personality.encode()).hexdigest(),
    )
    assert frozen["base_revision"] == store.static_revision()


def test_candidate_freeze_builds_internal_binding_from_simple_persona_text(
    tmp_path: Path,
) -> None:
    store = JsonPersonaStateStore(tmp_path / "persona.json")
    owner = ContentApplyOwner(
        candidate_root=tmp_path / "candidate-root",
        persona_store=store,
        switch_barrier=_SwitchBarrier(),
    )

    frozen = owner.freeze_candidate(
        kind="persona_update",
        personality="你的名字叫小明",
    )

    path = (tmp_path / "candidate-root" / str(frozen["candidate_ref"]))
    content = path.read_bytes()
    payload = json.loads(content)
    assert payload["personality"] == "你的名字叫小明"
    assert payload["work_modes"]
    assert frozen["candidate_sha256"] == hashlib.sha256(content).hexdigest()
    assert frozen["candidate_byte_length"] == len(content)
    assert frozen["base_revision"] == store.static_revision()


def test_work_mode_freeze_replaces_only_the_selected_prompt(tmp_path: Path) -> None:
    store = JsonPersonaStateStore(tmp_path / "persona.json")
    owner = ContentApplyOwner(
        candidate_root=tmp_path / "candidate-root",
        persona_store=store,
        switch_barrier=_SwitchBarrier(),
    )

    frozen = owner.freeze_candidate(
        kind="work_mode_update",
        work_mode_id=1,
        work_mode_prompt="专注处理当前工程。",
    )

    payload = json.loads(
        (tmp_path / "candidate-root" / str(frozen["candidate_ref"])).read_bytes()
    )
    assert str(frozen["candidate_ref"]).split("/")[-1].startswith("work-mode-1-")
    assert payload["personality"] == store.snapshot().personality
    assert payload["work_modes"] == [
        {"mode_id": 1, "title": "日常模式", "prompt": "专注处理当前工程。"}
    ]


@pytest.mark.parametrize("title", [None, "Research"])
def test_new_work_mode_freezes_and_applies_without_switching_current_mode(
    tmp_path: Path, title: str | None
) -> None:
    store = JsonPersonaStateStore(tmp_path / "persona.json")
    store.update_personality("Unchanged primary personality")
    store.resolve_work_mode("current-session")
    before = store.snapshot()
    owner = ContentApplyOwner(
        candidate_root=tmp_path / "candidates",
        persona_store=store,
        switch_barrier=_SwitchBarrier(),
    )
    frozen = owner.freeze_candidate(
        kind="work_mode_update",
        work_mode_id=7,
        work_mode_prompt="Read before acting",
        work_mode_title=title,
    )
    assert store.snapshot() == before
    receipt = owner.execute(_command(kind="work_mode_update", **frozen))
    assert receipt.applied is True
    after = store.snapshot()
    assert after.personality == before.personality
    assert after.active_work_modes == before.active_work_modes
    assert after.work_modes[0] == before.work_modes[0]
    assert after.work_modes[1].mode_id == 7
    assert after.work_modes[1].title == (title or "Work state 7")
    assert after.work_modes[1].prompt == "Read before acting"


def test_persona_apply_preserves_runtime_state_and_retry_is_idempotent(
    tmp_path: Path,
) -> None:
    store = JsonPersonaStateStore(tmp_path / "persona.json")
    store.upsert_work_mode(
        WorkModeDefinition(mode_id=2, title="教学", prompt="旧提示")
    )
    store.set_capability_enabled(2, CapabilityKind.TOOL, "write_file", False)
    store.switch_work_mode(
        "thread-1",
        2,
        source=WorkModeSelectionSource.USER_ACTION,
    )
    base_revision = store.static_revision()
    candidate = _static_target(store)
    candidate["personality"] = "新主人格"
    candidate_root = tmp_path / "candidates"
    digest, length = _write_candidate(
        candidate_root,
        "persona.json",
        candidate,
    )
    command = _command(
        kind="persona_update",
        candidate_ref="persona.json",
        candidate_sha256=digest,
        candidate_byte_length=length,
        base_revision=base_revision,
    )
    # Runtime capability policy is not part of the governed static revision.
    store.set_capability_enabled(2, CapabilityKind.TOOL, "read_file", False)
    barrier = _SwitchBarrier()
    owner = ContentApplyOwner(
        candidate_root=candidate_root,
        persona_store=store,
        switch_barrier=barrier,
    )

    first = owner.execute(command)
    history_before_retry = [
        path.read_bytes() if path.exists() else None
        for path in store.governed_history_paths()
    ]
    replay = owner.execute(command)

    state = store.snapshot()
    assert first.applied is True
    assert replay.applied is True
    assert replay.owner_receipt_sha256 == first.owner_receipt_sha256
    assert state.personality == "新主人格"
    assert state.active_work_modes == {"thread-1": 2}
    assert state.work_modes[1].title == "教学"
    assert not store.capability_allowed(2, CapabilityKind.TOOL, "write_file")
    assert not store.capability_allowed(2, CapabilityKind.TOOL, "read_file")
    assert [
        path.read_bytes() if path.exists() else None
        for path in store.governed_history_paths()
    ] == history_before_retry
    assert barrier.events == ["begin", "finish"]


def _persona_command(store, root, proposal_id, personality):
    candidate = {**_static_target(store), "personality": personality}
    name = f"{proposal_id}.json"
    digest, length = _write_candidate(root, name, candidate)
    return _command(kind="persona_update", candidate_ref=name, candidate_sha256=digest,
                    candidate_byte_length=length, base_revision=store.static_revision(),
                    proposal_id=proposal_id)


@pytest.mark.parametrize("unchanged", [False, True], ids=["effect", "already-satisfied"])
def test_lost_owner_reply_replays_exact_receipt_after_successor_and_restart(tmp_path, unchanged):
    path = tmp_path / "persona.json"
    root = tmp_path / "candidates"
    store = JsonPersonaStateStore(path)
    barrier = _SwitchBarrier()
    observed = []
    owner = ContentApplyOwner(candidate_root=root, persona_store=store, switch_barrier=barrier,
                              on_applied=observed.append)
    a = _persona_command(store, root, "first", store.snapshot().personality if unchanged else "A")
    # Simulate the host losing the first reply before storing it in PostgreSQL.
    first = owner.execute(a)
    b = _persona_command(store, root, "second", "B")
    assert first.applied and owner.execute(b).applied
    before = path.read_bytes()
    history_before = [p.read_bytes() if p.exists() else None for p in store.governed_history_paths()]
    (root / a.candidate_ref).write_bytes(b"candidate is no longer usable")

    restarted = JsonPersonaStateStore(path)
    recovered = ContentApplyOwner(candidate_root=root, persona_store=restarted, switch_barrier=barrier,
                                  on_applied=observed.append)
    assert recovered.execute(a) == first
    with pytest.raises(ContentApplyTransportError, match="persona_apply_command_conflict") as conflict:
        recovered.execute(a.model_copy(update={"base_revision": b.base_revision, "governance_revision": 8}))
    assert conflict.value.retryable is False
    assert path.read_bytes() == before
    assert [p.read_bytes() if p.exists() else None for p in restarted.governed_history_paths()] == history_before
    assert restarted.snapshot().personality == "B"
    assert barrier.events == ["begin", "finish"] * 2
    assert observed == [a, b, a]


@pytest.mark.parametrize("version", [True, 1.0, "1", 0, 2, None])
def test_persona_apply_proof_requires_the_exact_integer_schema(tmp_path, version):
    store = JsonPersonaStateStore(tmp_path / "persona.json")
    root = tmp_path / "candidates"
    owner = ContentApplyOwner(candidate_root=root, persona_store=store, switch_barrier=_SwitchBarrier())
    command = _persona_command(store, root, "first", "A")
    original = owner.execute(command)
    assert original.applied
    proof = store._governed_apply_receipt_path(command.proposal_id)
    original_bytes = proof.read_bytes()
    malformed = json.loads(original_bytes)
    malformed["schema_version"] = version
    proof.write_text(json.dumps(malformed), encoding="utf-8")
    with pytest.raises(ContentApplyTransportError, match="content_apply_unavailable"):
        owner.execute(command)
    assert store.snapshot().personality == "A"
    proof.write_bytes(original_bytes)
    assert owner.execute(command) == original


@pytest.mark.parametrize("reopen", [False, True], ids=["same-owner", "restarted-owner"])
def test_interruption_after_persona_replace_keeps_proof_before_later_writes(tmp_path, monkeypatch, reopen):
    path = tmp_path / "persona.json"
    root = tmp_path / "candidates"
    store = JsonPersonaStateStore(path)
    owner = ContentApplyOwner(candidate_root=root, persona_store=store, switch_barrier=_SwitchBarrier())
    a = _persona_command(store, root, "first", "A")

    def promotion_unavailable(record):
        raise OSError("receipt publication interrupted")

    with monkeypatch.context() as fault:
        fault.setattr(store, "_promote_governed_apply", promotion_unavailable)
        with pytest.raises(ContentApplyTransportError, match="content_apply_unavailable"):
            owner.execute(a)
        assert store.snapshot().personality == "A"
        revision_a = store.static_revision()
        b = _persona_command(store, root, "second", "B")
        with pytest.raises(ContentApplyTransportError, match="content_apply_unavailable"):
            owner.execute(b)
        with pytest.raises(HubRuntimeError, match="apply could not be recovered"):
            store.update_personality("not allowed past the unsettled proof")
        assert store.snapshot().personality == "A"

    if reopen:
        store = JsonPersonaStateStore(path)
        owner = ContentApplyOwner(candidate_root=root, persona_store=store, switch_barrier=_SwitchBarrier())
    assert owner.execute(b).applied
    assert owner.execute(a) == owner._success_receipt(a, owner_revision=revision_a)
    assert store.snapshot().personality == "B"


def test_interruption_before_persona_replace_does_not_fabricate_success(tmp_path, monkeypatch):
    path = tmp_path / "persona.json"
    root = tmp_path / "candidates"
    store = JsonPersonaStateStore(path)
    owner = ContentApplyOwner(candidate_root=root, persona_store=store, switch_barrier=_SwitchBarrier())
    a = _persona_command(store, root, "first", "A")
    b = _persona_command(store, root, "second", "B")
    before = path.read_bytes()

    def replace_unavailable(state):
        raise OSError("active file replacement interrupted")

    monkeypatch.setattr(store, "_write_governed", replace_unavailable)
    with pytest.raises(ContentApplyTransportError, match="content_apply_unavailable"):
        owner.execute(a)
    assert path.read_bytes() == before

    store = JsonPersonaStateStore(path)
    owner = ContentApplyOwner(candidate_root=root, persona_store=store, switch_barrier=_SwitchBarrier())
    assert owner.execute(b).applied
    rejected = owner.execute(a)
    assert not rejected.applied
    assert rejected.failure_code == "beichen.governance.persona.base_revision_mismatch"
    assert store.snapshot().personality == "B"


def test_work_mode_apply_changes_only_title_and_prompt_and_keeps_two_snapshots(
    tmp_path: Path,
) -> None:
    store = JsonPersonaStateStore(tmp_path / "persona.json")
    candidate_root = tmp_path / "candidates"
    barrier = _SwitchBarrier()
    owner = ContentApplyOwner(
        candidate_root=candidate_root,
        persona_store=store,
        switch_barrier=barrier,
    )
    for index in range(3):
        candidate = _static_target(store)
        candidate["work_modes"][0]["title"] = f"日常模式 {index}"  # type: ignore[index]
        candidate["work_modes"][0]["prompt"] = f"提示 {index}"  # type: ignore[index]
        name = f"work-mode-{index}.json"
        digest, length = _write_candidate(
            candidate_root,
            name,
            candidate,
        )
        receipt = owner.execute(
            _command(
                kind="work_mode_update",
                candidate_ref=name,
                candidate_sha256=digest,
                candidate_byte_length=length,
                base_revision=store.static_revision(),
                proposal_id=f"proposal-{index}",
            )
        )
        assert receipt.applied is True

    state = store.snapshot()
    assert state.work_modes[0].title == "日常模式 2"
    assert state.work_modes[0].prompt == "提示 2"
    assert state.work_modes[0].tools.default_enabled is True
    previous_1, previous_2 = store.governed_history_paths()
    assert json.loads(previous_1.read_text(encoding="utf-8"))["work_modes"][0][
        "title"
    ] == "日常模式 1"
    assert json.loads(previous_2.read_text(encoding="utf-8"))["work_modes"][0][
        "title"
    ] == "日常模式 0"


def test_work_mode_apply_allows_static_set_changes_but_not_active_mode_delete(
    tmp_path: Path,
) -> None:
    store = JsonPersonaStateStore(tmp_path / "persona.json")
    store.upsert_work_mode(WorkModeDefinition(mode_id=2, title="活动模式"))
    store.upsert_work_mode(WorkModeDefinition(mode_id=3, title="可删除模式"))
    store.set_capability_enabled(2, CapabilityKind.SKILL, "focus", False)
    store.switch_work_mode(
        "thread-active",
        2,
        source=WorkModeSelectionSource.USER_ACTION,
    )
    root = tmp_path / "candidates"
    barrier = _SwitchBarrier()
    owner = ContentApplyOwner(
        candidate_root=root,
        persona_store=store,
        switch_barrier=barrier,
    )
    target = _static_target(store)
    target["work_modes"] = [
        item for item in target["work_modes"] if item["mode_id"] != 3  # type: ignore[index]
    ]
    target["work_modes"].append(  # type: ignore[union-attr]
        {"mode_id": 4, "title": "新模式", "prompt": "新提示"}
    )
    digest, length = _write_candidate(root, "set-change.json", target)

    applied = owner.execute(
        _command(
            kind="work_mode_update",
            candidate_ref="set-change.json",
            candidate_sha256=digest,
            candidate_byte_length=length,
            base_revision=store.static_revision(),
        )
    )

    assert applied.applied is True
    assert [mode.mode_id for mode in store.snapshot().work_modes] == [1, 2, 4]
    assert not store.capability_allowed(2, CapabilityKind.SKILL, "focus")
    assert store.capability_allowed(4, CapabilityKind.SKILL, "focus")

    delete_active = _static_target(store)
    delete_active["work_modes"] = [
        item
        for item in delete_active["work_modes"]  # type: ignore[index]
        if item["mode_id"] != 2
    ]
    digest, length = _write_candidate(root, "delete-active.json", delete_active)
    rejected = owner.execute(
        _command(
            kind="work_mode_update",
            candidate_ref="delete-active.json",
            candidate_sha256=digest,
            candidate_byte_length=length,
            base_revision=store.static_revision(),
            proposal_id="proposal-delete-active",
        )
    )
    assert rejected.applied is False
    assert (
        rejected.failure_code
        == "beichen.governance.active_work_mode_delete_forbidden"
    )


def test_candidate_escape_symlink_and_hash_mismatch_fail_closed(
    tmp_path: Path,
) -> None:
    store = JsonPersonaStateStore(tmp_path / "persona.json")
    root = tmp_path / "candidates"
    root.mkdir()
    outside = tmp_path / "outside.json"
    outside.write_text("{}", encoding="utf-8")
    barrier = _SwitchBarrier()
    owner = ContentApplyOwner(
        candidate_root=root,
        persona_store=store,
        switch_barrier=barrier,
    )
    for candidate_ref in ("../outside.json", "missing.json"):
        receipt = owner.execute(
            _command(
                kind="persona_update",
                candidate_ref=candidate_ref,
                candidate_sha256="0" * 64,
                candidate_byte_length=2,
                base_revision=store.static_revision(),
                proposal_id=f"proposal-{len(candidate_ref)}",
            )
        )
        assert receipt.applied is False
        assert receipt.failure_code is not None

    digest, length = _write_candidate(
        root,
        "valid.json",
        _static_target(store),
    )
    mismatch = owner.execute(
        _command(
            kind="persona_update",
            candidate_ref="valid.json",
            candidate_sha256="f" * 64,
            candidate_byte_length=length,
            base_revision=store.static_revision(),
            proposal_id="proposal-hash",
        )
    )
    assert mismatch.applied is False
    assert mismatch.failure_code == "beichen.governance.candidate_sha256_mismatch"
    assert barrier.events == []
    assert digest != "f" * 64


def test_base_revision_rejection_releases_personality_fence(tmp_path: Path) -> None:
    store = JsonPersonaStateStore(tmp_path / "persona.json")
    store.reset_personality()
    root = tmp_path / "candidates"
    target = _static_target(store)
    target["personality"] = "不会采用"
    digest, length = _write_candidate(root, "stale.json", target)
    barrier = _SwitchBarrier()
    owner = ContentApplyOwner(
        candidate_root=root,
        persona_store=store,
        switch_barrier=barrier,
    )

    receipt = owner.execute(
        _command(
            kind="persona_update",
            candidate_ref="stale.json",
            candidate_sha256=digest,
            candidate_byte_length=length,
            base_revision="0" * 64,
        )
    )

    assert receipt.applied is False
    assert receipt.failure_code == "beichen.governance.persona.base_revision_mismatch"
    assert barrier.events == ["begin", "finish"]
    assert store.snapshot().personality == ""


def test_canvas_candidate_uses_atomic_workspace_owner_and_graph_hash_receipt(
    tmp_path: Path,
) -> None:
    store = JsonPersonaStateStore(tmp_path / "persona.json")
    root = tmp_path / "candidates"
    digest, length = _write_candidate(root, "canvas.json", {"schema_version": 1})
    calls: list[tuple[dict[str, object], dict[str, object]]] = []

    class _CanvasOwner:
        def validate_and_publish_governed_candidate(
            self,
            payload: dict[str, object],
            **kwargs: object,
        ) -> object:
            calls.append((payload, kwargs))
            return SimpleNamespace(graph_hash="d" * 64)

    owner = ContentApplyOwner(
        candidate_root=root,
        persona_store=store,
        switch_barrier=_SwitchBarrier(),
        design_workspace=_CanvasOwner(),
    )

    receipt = owner.execute(
        _command(
            kind="canvas_replace",
            candidate_ref="canvas.json",
            candidate_sha256=digest,
            candidate_byte_length=length,
            base_revision="e" * 64,
            proposal_id="proposal-canvas",
        )
    )

    assert receipt.applied is True
    assert receipt.executor_kind == "canvas_replace"
    assert calls == [
        (
            {"schema_version": 1},
            {
                "expected_base_graph_hash": "e" * 64,
                "proposal_id": "proposal-canvas",
                "candidate_sha256": digest,
                "governance_revision": 7,
            },
        )
    ]


def test_sidecar_reserved_operation_uses_the_same_owner_helper(tmp_path: Path) -> None:
    roots = SidecarRoots.resolve(
        str(tmp_path / "data"),
        str(tmp_path / "resources"),
    )
    sidecar = SidecarApplicationRuntime(roots)
    store = JsonPersonaStateStore(tmp_path / "persona.json")
    barrier = _SwitchBarrier()
    sidecar.application = SimpleNamespace(
        persona_store=store,
        runtime=barrier,
        xingshi_design_workspace=SimpleNamespace(),
        xingshi_graph=SimpleNamespace(notebook_v3_repository=SimpleNamespace(
            reconcile_reflection_proposal_application=lambda **kwargs: None
        )),
    )
    candidate_root = (
        roots.data_root
        / "runtime_state"
        / "beichen_hub"
        / "governance"
        / "candidates"
    )
    candidate = _static_target(store)
    candidate["personality"] = "采用人格"
    digest, length = _write_candidate(
        candidate_root,
        "persona.json",
        candidate,
    )
    command = _command(
        kind="persona_update",
        candidate_ref="persona.json",
        candidate_sha256=digest,
        candidate_byte_length=length,
        base_revision=store.static_revision(),
    )
    request = SidecarRequest(
        request_id="governance-content-apply",
        operation=CONTENT_APPLY_OPERATION,
        trace={},
        payload=command.model_dump(mode="json"),
        max_output_bytes=4096,
    )
    responder = _Responder()

    sidecar._dispatch_request(
        request,
        responder,  # type: ignore[arg-type]
        threading.Event(),
    )

    assert responder.failure is None
    assert responder.result is not None
    assert responder.result["applied"] is True
    assert store.snapshot().personality == "采用人格"
    assert barrier.events == ["begin", "finish"]


@pytest.mark.parametrize("work_mode", [False, True])
def test_sidecar_freezes_and_reads_human_visible_persona_candidate(tmp_path: Path, work_mode: bool) -> None:
    roots = SidecarRoots.resolve(str(tmp_path / "data"), str(tmp_path / "resources"))
    sidecar = SidecarApplicationRuntime(roots)
    store = JsonPersonaStateStore(tmp_path / "persona.json")
    store.reset_personality()
    sidecar.application = SimpleNamespace(
        persona_store=store,
        runtime=_SwitchBarrier(),
        xingshi_design_workspace=SimpleNamespace(),
    )
    freeze_request = SidecarRequest(
        request_id="governance-content-freeze",
        operation=CONTENT_FREEZE_OPERATION,
        trace={},
        payload=({"kind": "work_mode_update", "work_mode_id": 3,
                  "work_mode_title": "Research", "work_mode_prompt": "Investigate first"}
                 if work_mode else {"kind": "persona_update", "personality": "你的名字叫小明"}),
        max_output_bytes=4096,
    )
    freeze_responder = _Responder()

    sidecar._dispatch_request(
        freeze_request,
        freeze_responder,  # type: ignore[arg-type]
        threading.Event(),
    )

    assert freeze_responder.failure is None
    frozen = freeze_responder.result
    assert frozen is not None
    read_request = SidecarRequest(
        request_id="governance-content-read",
        operation=CONTENT_READ_OPERATION,
        trace={},
        payload={
            "candidate_ref": frozen["candidate_ref"],
            "candidate_sha256": frozen["candidate_sha256"],
            "candidate_byte_length": frozen["candidate_byte_length"],
        },
        max_output_bytes=4096,
    )
    read_responder = _Responder()

    sidecar._dispatch_request(
        read_request,
        read_responder,  # type: ignore[arg-type]
        threading.Event(),
    )

    assert read_responder.failure is None
    assert read_responder.result is not None
    assert read_responder.result["personality"] == ("" if work_mode else "你的名字叫小明")
    expected_modes = [
        {"mode_id": 1, "title": "日常模式", "prompt": ""}
    ]
    if work_mode:
        expected_modes.append({"mode_id": 3, "title": "Research", "prompt": "Investigate first"})
    assert read_responder.result["work_modes"] == expected_modes
