from __future__ import annotations

from collections import defaultdict
import re
from pathlib import Path


ROOT = Path(__file__).resolve().parents[2]
CONTRACTS = ROOT / "crates/yichen-contracts/src"


def test_contract_modules_have_one_declared_source_owner() -> None:
    library = (CONTRACTS / "lib.rs").read_text(encoding="utf-8")
    declared = set(re.findall(r"^mod ([a-z0-9_]+);$", library, flags=re.MULTILINE))
    sources = {path.stem for path in CONTRACTS.glob("*.rs")} - {"lib"}

    assert declared == sources


def test_public_contract_type_names_are_not_declared_by_multiple_modules() -> None:
    owners: dict[str, list[str]] = defaultdict(list)
    for source in CONTRACTS.glob("*.rs"):
        if source.name == "lib.rs":
            continue
        content = source.read_text(encoding="utf-8")
        for name in re.findall(
            r"^pub (?:struct|enum) ([A-Za-z_][A-Za-z0-9_]*)",
            content,
            flags=re.MULTILINE,
        ):
            owners[name].append(source.stem)

    duplicates = {name: modules for name, modules in owners.items() if len(modules) > 1}
    assert duplicates == {}


def test_literal_runtime_error_envelopes_keep_their_derived_message_key() -> None:
    constructor = re.compile(
        r'ErrorEnvelope::new\(\s*"(?P<code>[^"]+)"\s*,\s*[^,]+,\s*'
        r'"(?P<message_key>[^"]+)"',
        flags=re.DOTALL,
    )
    sources = [ROOT / "apps/yichen-desktop/src-tauri/src"]
    sources.extend(
        path
        for path in (ROOT / "crates").iterdir()
        if path.is_dir() and path.name != "yichen-contracts"
    )
    pairs: list[tuple[str, str, Path]] = []
    for source_root in sources:
        for source in source_root.rglob("*.rs"):
            if "/tests/" in source.as_posix():
                continue
            for match in constructor.finditer(source.read_text(encoding="utf-8")):
                pairs.append(
                    (
                        match.group("code"),
                        match.group("message_key"),
                        source.relative_to(ROOT),
                    )
                )

    assert pairs
    mismatches = [
        (code, message_key, path)
        for code, message_key, path in pairs
        if message_key != f"error.{code}"
    ]
    assert mismatches == []


def test_generic_contract_envelopes_validate_the_current_local_version() -> None:
    for source_name in ("command.rs", "event.rs", "task.rs"):
        source = (CONTRACTS / source_name).read_text(encoding="utf-8")
        assert "self.protocol_version.validate_current()?;" in source
    page = (CONTRACTS / "pagination.rs").read_text(encoding="utf-8")
    assert "pub fn validate(&self) -> Result<(), ContractValidationError>" in page
    assert "self.protocol_version.validate_current()" in page


def test_error_summaries_and_frontend_fallback_are_bounded_and_content_free() -> None:
    error = (CONTRACTS / "error.rs").read_text(encoding="utf-8")
    presentation = (
        ROOT / "apps/yichen-desktop-ui/src/core/error-message.ts"
    ).read_text(encoding="utf-8")
    feedback = (
        ROOT / "apps/yichen-desktop-ui/src/tools/operation-feedback.tsx"
    ).read_text(encoding="utf-8")

    assert "MAX_SAFE_PARAMETERS" in error
    assert "MAX_SAFE_VALUE_STRING_BYTES" in error
    assert "FORBIDDEN_SAFE_PARAMETER_KEYS" in error
    assert "validate_safe_summary" in error
    for protected in ('"body"', '"content"', '"draft"', '"raw"', '"token"'):
        assert protected in error
    assert "UNKNOWN_ERROR_MESSAGE_KEY" in presentation
    assert "DEFAULT_UNKNOWN_ERROR_MESSAGE" in presentation
    assert "resolveSafeMessage" in feedback


def test_idempotency_scopes_are_bound_to_the_operation_at_generic_and_remote_boundaries() -> None:
    command = (CONTRACTS / "command.rs").read_text(encoding="utf-8")
    remote = (CONTRACTS / "workspace_interconnect.rs").read_text(encoding="utf-8")

    assert "idempotency.scope != self.command" in command
    assert "RemoteRequestEffect::Mutation && self.idempotency.is_none()" in remote
    assert "idempotency.scope != self.operation" in remote
