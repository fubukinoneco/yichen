from __future__ import annotations

import copy
import importlib.util
import json
from pathlib import Path
from unittest.mock import patch

import pytest


ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location(
    "check_u99_component_profile_catalog",
    ROOT / "tools/architecture/check_release_schema_matrix.py",
)
assert SPEC is not None and SPEC.loader is not None
CHECKER = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(CHECKER)

OWNER = "yichen.component_instance"
PROFILE_ROOT = "module-staging/component-realms/managed-v1"
REGISTRATION_FORMAT = "yichen.component-profile-registration.v1"
RELEASE_FORMAT = "yichen.component-profile-release.v1"
SOURCE_IDS = tuple(f"s{number:04d}" for number in range(286, 294))


def _catalog() -> dict:
    return json.loads(CHECKER.PERSISTENT_CATALOG_PATH.read_text(encoding="utf-8"))


def _leaves(catalog: dict) -> dict[str, dict]:
    owner = next(owner for owner in catalog["owners"] if owner["owner"] == OWNER)
    return {leaf["leaf_id"]: leaf for leaf in owner["leaves"]}


def _sources(catalog: dict) -> dict[str, dict]:
    return {source["source_id"]: source for source in catalog["source_bindings"]}


def _declared_snapshot(source: dict) -> dict:
    return {key: source[key] for key in ("sha256", "value") if key in source}


def _virtual_snapshot(source: dict, old: str, new: str) -> dict:
    path = ROOT / source["path"]
    original_read = Path.read_text
    text = original_read(path, encoding="utf-8")
    assert text.count(old) == 1
    changed = text.replace(old, new, 1)

    def read_text(selected: Path, *args, **kwargs) -> str:
        return changed if selected == path else original_read(selected, *args, **kwargs)

    with patch.object(Path, "read_text", read_text):
        return CHECKER.source_snapshot(path, source["selector"])


def test_u99_catalog_reuses_data_root_and_preserves_original_instance_metadata() -> None:
    catalog = _catalog()
    CHECKER.validate_persistent_catalog(catalog)
    CHECKER.validate_catalog_coverage(catalog)
    leaves = _leaves(catalog)
    assert list(leaves) == ["browser-profile", "metadata", "profile-registration", "profile-release"]
    assert next(root for root in catalog["roots"] if root["root_id"] == "DATA") == {
        "root_id": "DATA", "backup_scope": "whole_data",
        "path_template": "resolved-data-root", "construction_sources": ["s0001"],
    }
    metadata = leaves["metadata"]
    assert metadata["root_binding"] == {
        "root_id": "IDENTITY",
        "paths": ["components/instances-v2.json", "components/instances-v2.recovery.json"],
        "construction_sources": ["s0156"],
    }
    assert metadata["writer_bindings"] == metadata["reader_bindings"] == metadata["codec_bindings"] == [
        "s0156", "s0216", "s0217",
    ]
    assert metadata["format_descriptor"] == {
        "kind": "integer", "read_versions": [1, 2], "write_versions": [2],
        "source_bindings": ["s0156", "s0157"],
    }
    assert metadata["preservation"] == "authoritative"
    for name in ("browser-profile", "profile-registration", "profile-release"):
        leaf = leaves[name]
        assert leaf["root_binding"]["root_id"] == "DATA"
        assert leaf["scope_binding"] == "instance" and leaf["parent"] is None
        assert leaf["preservation"] == "pending_responsibility"
        assert leaf["admission_status"] == "same_contract_only"
        assert leaf["probe_binding"]["runtime_status"] == "not_runtime_verified"
        assert "unknown" in leaf["probe_binding"]["gap"].lower()
    families = json.loads(CHECKER.SIDECAR_MATRIX_PATH.read_text(encoding="utf-8"))["families"]
    assert len(families) == 9
    assert not any(family["owner"] == OWNER for family in families)


def test_u99_records_are_exact_literal_formats_and_browser_bytes_stay_external() -> None:
    catalog = _catalog()
    leaves, sources = _leaves(catalog), _sources(catalog)
    for name, suffix, value, source_id in (
        ("profile-registration", "registration", REGISTRATION_FORMAT, "s0288"),
        ("profile-release", "release", RELEASE_FORMAT, "s0289"),
    ):
        leaf = leaves[name]
        assert leaf["root_binding"]["paths"] == [f"{PROFILE_ROOT}/local-{{id}}.{suffix}-v1.json"]
        assert leaf["format_descriptor"] == {
            "kind": "literal", "read_versions": [value], "write_versions": [value],
            "source_bindings": [source_id],
        }
        assert sources[source_id]["value"] == value
    browser = leaves["browser-profile"]
    assert browser["root_binding"]["paths"] == [f"{PROFILE_ROOT}/local-{{id}}/{{file}}"]
    assert browser["format_descriptor"] == {
        "kind": "external_format",
        "name": "Opaque WebView2 browser profile; host-local temporary cache, not a saved component document",
    }
    assert browser["writer_bindings"] == ["s0291", "s0293"]
    assert browser["dependencies"] == [
        f"leaf:{OWNER}/profile-registration", f"leaf:{OWNER}/profile-release",
    ]
    assert leaves["profile-release"]["dependencies"] == [f"leaf:{OWNER}/profile-registration"]
    assert "s0259" in browser["codec_bindings"]
    assert sources["s0259"]["selector"].startswith(
        "rust:items:definition.DEFAULT_INTERNAL_FILE_CACHE_RETENTION_MS,"
    )


def test_u99_sources_pin_actual_creation_exit_and_lazy_host_producers_not_mixed_modules() -> None:
    sources = _sources(_catalog())
    assert sources["s0286"]["selector"] == "rust:fn:install"
    assert sources["s0287"]["selector"] == "rust:module"
    assert sources["s0290"]["selector"] == (
        "rust:items:fn.component_local_surface_open,fn.new,fn.prepare_profile_operation,"
        "fn.retire_record,struct.RealmHost"
    )
    windows = sources["s0291"]["selector"].split(":", 2)[2].split(",")
    assert {"fn.create", "fn.retire", "fn.reap_profiles", "fn.retirement_action",
            "impl.CreatedProfile", "impl.RegistrationState", "impl.RetiredProfile",
            "struct.CreatedProfile", "struct.RetiredProfile"} <= set(windows)
    assert sources["s0292"]["path"] == (
        "crates/yichen-webview-native/src/windows_native/browser_environment_exit.rs"
    )
    assert sources["s0293"]["selector"] == "rust:items:fn.create,fn.create_profile,fn.observe_browser_exit"
    assert all(Path(sources[identifier]["path"]).name != "main.rs" for identifier in SOURCE_IDS)
    for identifier in SOURCE_IDS:
        source = sources[identifier]
        assert CHECKER.source_snapshot(ROOT / source["path"], source["selector"]) == _declared_snapshot(source)


@pytest.mark.parametrize("missing", ["browser-profile", "profile-registration", "profile-release"])
def test_u99_missing_leaf_is_not_an_optional_cache_inventory(missing: str) -> None:
    catalog = _catalog()
    owner = next(owner for owner in catalog["owners"] if owner["owner"] == OWNER)
    owner["leaves"] = [leaf for leaf in owner["leaves"] if leaf["leaf_id"] != missing]
    with pytest.raises(ValueError, match="persistent catalog"):
        CHECKER.validate_persistent_catalog(catalog)
        CHECKER.validate_catalog_coverage(catalog)


@pytest.mark.parametrize("missing", SOURCE_IDS)
def test_u99_each_real_producer_source_is_mandatory(missing: str) -> None:
    catalog = _catalog()
    catalog["source_bindings"] = [source for source in catalog["source_bindings"] if source["source_id"] != missing]
    with pytest.raises(ValueError, match="persistent catalog"):
        CHECKER.validate_persistent_catalog(catalog)
        CHECKER.validate_catalog_coverage(catalog)


@pytest.mark.parametrize("mutation", [
    "registration-producer", "exit-producer", "exclusive-create-producer", "root-constructor",
    "maintenance-reader", "seven-day-policy", "release-dependency", "mixed-module-pin",
    "browser-as-registration", "registration-as-integer", "future-registration", "future-release",
    "legacy-path", "identity-root", "person-scope", "saved-result", "runtime-claim", "uncomposed",
])
def test_u99_catalog_rejects_producer_format_root_and_responsibility_relabeling(mutation: str) -> None:
    catalog = _catalog()
    leaves, sources = _leaves(catalog), _sources(catalog)
    browser = leaves["browser-profile"]
    registration = leaves["profile-registration"]
    release = leaves["profile-release"]
    if mutation == "registration-producer":
        registration["writer_bindings"].remove("s0291")
    elif mutation == "exit-producer":
        release["writer_bindings"].remove("s0292")
    elif mutation == "exclusive-create-producer":
        browser["writer_bindings"].remove("s0293")
    elif mutation == "root-constructor":
        registration["root_binding"]["construction_sources"].remove("s0286")
    elif mutation == "maintenance-reader":
        release["reader_bindings"].remove("s0287")
    elif mutation == "seven-day-policy":
        browser["codec_bindings"].remove("s0259")
    elif mutation == "release-dependency":
        browser["dependencies"].remove(f"leaf:{OWNER}/profile-release")
    elif mutation == "mixed-module-pin":
        sources["s0290"]["selector"] = "rust:module"
    elif mutation == "browser-as-registration":
        browser["format_descriptor"] = copy.deepcopy(registration["format_descriptor"])
    elif mutation == "registration-as-integer":
        registration["format_descriptor"] = {
            "kind": "integer", "read_versions": [1], "write_versions": [1], "source_bindings": ["s0288"],
        }
    elif mutation in {"future-registration", "future-release"}:
        descriptor = (registration if mutation == "future-registration" else release)["format_descriptor"]
        descriptor["read_versions"] = descriptor["write_versions"] = [descriptor["read_versions"][0].replace(".v1", ".v2")]
    elif mutation == "legacy-path":
        browser["root_binding"]["paths"] = ["module-staging/component-realms/local-{id}/{file}"]
    elif mutation == "identity-root":
        browser["root_binding"]["root_id"] = "IDENTITY"
    elif mutation == "person-scope":
        browser["scope_binding"] = "person"
    elif mutation == "saved-result":
        browser["preservation"] = "authoritative"
    elif mutation == "runtime-claim":
        browser["probe_binding"]["runtime_status"] = "runtime_verified"
    elif mutation == "uncomposed":
        release["admission_status"] = "not_composed"
    else:
        raise AssertionError(mutation)
    with pytest.raises(ValueError, match="persistent catalog"):
        CHECKER.validate_persistent_catalog(catalog)
        CHECKER.validate_catalog_coverage(catalog)


@pytest.mark.parametrize("source_id, old, new", [
    ("s0286", '"component-realms"', '"component-realms-other"'),
    ("s0287", "if released_at != 0 {", "if released_at == 0 {"),
    ("s0288", f'"{REGISTRATION_FORMAT}"', '"yichen.component-profile-registration.v2"'),
    ("s0289", f'"{RELEASE_FORMAT}"', '"yichen.component-profile-release.v2"'),
    ("s0290", "source.require_new_admission()?;", "source.require_new_admission().ok();"),
    ("s0291", "Some((true, Some(actual))) if actual > 0", "Some((false, Some(actual))) if actual > 0"),
    ("s0292", "browser_pid == self.browser_pid", "browser_pid != self.browser_pid"),
    ("s0293", "std::fs::create_dir(profile)", "std::fs::create_dir_all(profile)"),
])
def test_u99_actual_source_drift_cannot_continue_as_the_original_contract(
    monkeypatch: pytest.MonkeyPatch, source_id: str, old: str, new: str,
) -> None:
    catalog = _catalog()
    sources = _sources(catalog)
    changed = _virtual_snapshot(sources[source_id], old, new)
    assert changed != _declared_snapshot(sources[source_id])
    snapshots = {identifier: _declared_snapshot(source) for identifier, source in sources.items()}
    snapshots[source_id] = changed
    monkeypatch.setattr(CHECKER, "catalog_source_snapshots", lambda _: snapshots)
    monkeypatch.setattr(CHECKER, "uncomposed_codec_admission_failures", lambda _: [])
    failures = CHECKER.persistent_catalog_failures()
    assert len(failures) == 1 and f"source codec changed: {source_id}" in failures[0]


def test_u99_keeps_original_local_admission_and_supported_upgrade_authority() -> None:
    source = (ROOT / "apps/yichen-desktop/src-tauri/src/component_local_realm.rs").read_text(encoding="utf-8")
    surface = source.split("pub(crate) async fn component_local_surface_open(", 1)[1].split(
        "pub(crate) async fn component_local_surface_layout(", 1
    )[0]
    caller_guard = "require_main_renderer(&caller)?;"
    assert "caller: Webview" in surface
    assert "let window = caller.window();" in surface
    assert ".authenticated_interconnect_scope()?" in surface
    assert ".capture_local_runtime_view(" in surface
    assert "source.require_new_admission()?;" in surface
    assert ".granted_features()" in surface
    assert surface.index(caller_guard) < surface.index(".authenticated_interconnect_scope()?")
    assert surface.index(caller_guard) < surface.index("prepare_profile_operation(")
    source = (ROOT / "apps/yichen-maintenance/src/manifest.rs").read_text(encoding="utf-8")
    transition = source.split("pub fn validate_program_only_transition(", 1)[1].split(
        "pub(crate) fn verify_replaceable_program", 1
    )[0]
    validator, classifier = transition.split("pub(crate) fn classify_program_only_transition(", 1)
    assert "self.classify_program_only_transition(current)" in validator
    common, matrix_change = classifier.split("if old.owner_schema_matrix != new.owner_schema_matrix {", 1)
    assert "candidate.validated_from_build_ids.contains(build)" in common
    assert "old.sidecar_schema_matrix != new.sidecar_schema_matrix" in common
    migration, unchanged_matrix = matrix_change.split("if candidate.startup_protocol != previous.startup_protocol", 1)
    assert "p17_bootstrap::admits(current, self, old, new)?" in migration
    assert "ProgramOnlyTransition::ReviewedP17DeferredServerMigration" in migration
    assert "return Err(\"maintenance.owner_migration_requires_supported_validator\"" in migration
    same_catalog = unchanged_matrix.split("if old.persistent_owner_catalog == new.persistent_owner_catalog {", 1)[1]
    assert "return Ok(ProgramOnlyTransition::SameContract);" in same_catalog.split("}", 1)[0]

    p17 = (ROOT / "apps/yichen-maintenance/src/manifest/p17_bootstrap.rs").read_text(encoding="utf-8")
    assert "release.build_id.as_deref() == Some(SOURCE_BUILD)" in p17
    assert "release.manifest_sha256() == Some(SOURCE_MANIFEST)" in p17
    assert "if !exact_source(previous)" in p17
    assert "activation.validated_from_build_ids != [SOURCE_BUILD]" in p17
    assert "!only_server_schema_step(old, new)" in p17
    assert "digest(after).as_deref() == Some(review.catalog_sha256)" in p17
    assert "&& exact_catalog_delta(before, after, review)" in p17
