from __future__ import annotations

import json
from pathlib import Path

import pytest

from core.yichen_llm_workbench.v2.identity_contracts import (
    CHILD_NAME_CATEGORIES,
    AgentNameCategory,
    DisplayLanguage,
)
from core.yichen_llm_workbench.v2.name_catalog import (
    NameCatalog,
    NameCatalogError,
    NamePool,
    NameCatalogReservationError,
    NameCatalogStatus,
    available_name_snapshots,
)


def _source() -> dict[str, object]:
    return {
        "authority_ref": "authority.test",
        "source_url": "https://example.invalid/managed-authority",
        "source_version": "test authority revision 1",
        "scope": "Test-only proper-name authority",
        "reuse_note": "Synthetic rows only.",
    }


def _entry(
    reference: str,
    key: str,
    zh_cn: str,
    en: str,
    *,
    category: str = "star",
    pool: str = "child",
    aliases: list[str] | None = None,
    enabled: bool = True,
) -> dict[str, object]:
    return {
        "name_ref": reference,
        "english_name_key": key,
        "zh_cn": zh_cn,
        "en": en,
        "category": category,
        "pool": pool,
        "source_authority_refs": ["authority.test"],
        "source_version": "test authority revision 1",
        "enabled": enabled,
        "aliases": aliases or [],
    }


def _write_catalog(tmp_path: Path, entries: list[dict[str, object]]) -> Path:
    path = tmp_path / "catalog.json"
    path.write_text(
        json.dumps(
            {
                "schema_version": "1.0",
                "catalog_version": "test-1",
                "catalog_revision": "test-r1",
                "published_at": "2026-08-24",
                "coverage_scope": "Synthetic collision fixture only.",
                "default_locale": "zh-CN",
                "sources": [_source()],
                "entries": entries,
            },
            ensure_ascii=False,
        ),
        encoding="utf-8",
    )
    return path


def test_managed_catalog_is_full_main_set_and_conservative_child_capacity() -> None:
    catalog = NameCatalog.load_managed()
    health = catalog.health()

    assert health.catalog_revision == "2026-08-24.1"
    assert health.default_locale is DisplayLanguage.ZH_CN
    assert health.enabled_main_names == 88
    assert health.enabled_child_names == 30
    assert health.available_child_names > 5 * 3
    assert health.status is NameCatalogStatus.HEALTHY
    assert set(health.source_authority_refs) == {
        "iau.constellations",
        "iau.wgsn",
        "iau.wgpsn.usgs",
        "cnterm.astronomy-2024",
    }
    assert "complete managed IAU 88-constellation" in health.coverage_scope
    assert "not represented as a complete celestial-name census" in health.coverage_scope


def test_managed_pool_categories_and_bilingual_snapshots_are_strict() -> None:
    asset = json.loads(
        NameCatalog.managed_asset_path().read_text(encoding="utf-8")
    )
    main = [entry for entry in asset["entries"] if entry["pool"] == "main"]
    child = [entry for entry in asset["entries"] if entry["pool"] == "child"]

    assert len(main) == 88
    assert {entry["category"] for entry in main} == {"constellation"}
    assert {
        AgentNameCategory(entry["category"]) for entry in child
    } <= CHILD_NAME_CATEGORIES
    assert all(entry["zh_cn"] and entry["en"] for entry in asset["entries"])
    assert all(entry["source_authority_refs"] for entry in asset["entries"])

    catalog = NameCatalog.load_managed()
    main_snapshot = catalog.snapshot_for_allocator("constellation.orion")
    child_snapshot = catalog.snapshot_for_allocator("natural-satellite.europa")
    main_candidates = catalog.snapshots_for_allocator(pool=NamePool.MAIN)
    child_candidates = catalog.snapshots_for_allocator(pool=NamePool.CHILD)
    assert main_snapshot.display_name() == "猎户座"
    assert main_snapshot.display_name(DisplayLanguage.EN) == "Orion"
    assert child_snapshot.display_name() == "木卫二"
    assert main_snapshot.catalog_revision == catalog.catalog_revision
    assert len(main_candidates) == 88
    assert len(child_candidates) == 30
    assert all(item.category is AgentNameCategory.CONSTELLATION for item in main_candidates)
    assert all(item.category in CHILD_NAME_CATEGORIES for item in child_candidates)
    assert tuple(item.name_ref for item in main_candidates) == tuple(
        sorted(item.name_ref for item in main_candidates)
    )


def test_health_projects_only_capacity_revision_coverage_and_sources() -> None:
    catalog = NameCatalog.load_managed()
    health = catalog.health(
        reserved_name_refs=("constellation.orion", "planet.mars")
    )
    payload = health.model_dump(mode="json")

    assert health.reserved_main_names == 1
    assert health.reserved_child_names == 1
    assert health.available_main_names == 87
    assert health.available_child_names == 29
    assert "entries" not in payload
    assert "names" not in payload
    assert "orion" not in json.dumps(payload)
    for mutation_name in ("add", "remove", "enable", "disable", "select_name"):
        assert not hasattr(catalog, mutation_name)


def test_unknown_duplicate_or_disabled_reservations_fail_closed(tmp_path: Path) -> None:
    catalog = NameCatalog.load(
        _write_catalog(
            tmp_path,
            [
                _entry(
                    "constellation.test",
                    "test-constellation",
                    "测试座",
                    "Test Constellation",
                    category="constellation",
                    pool="main",
                ),
                _entry(
                    "star.disabled",
                    "disabled-star",
                    "禁用星",
                    "Disabled Star",
                    enabled=False,
                ),
            ],
        )
    )

    for refs in (
        ("missing.ref",),
        ("constellation.test", "constellation.test"),
        ("star.disabled",),
    ):
        with pytest.raises(NameCatalogReservationError):
            catalog.health(reserved_name_refs=refs)


@pytest.mark.parametrize(
    "entries",
    [
        [
            _entry("star.one", "star-one", "甲星", "Sirius"),
            _entry("star.two", "star-two", "乙星", "sirius"),
        ],
        [
            _entry("star.one", "star-one", "同名星", "First"),
            _entry("star.two", "star-two", "同名星", "Second"),
        ],
        [
            _entry("star.one", "star-one", "甲星", "First", aliases=["Dog Star"]),
            _entry("star.two", "star-two", "乙星", "Dog Star"),
        ],
        [
            _entry("star.one", "star-one", "甲星", "Étoile"),
            _entry("star.two", "star-two", "乙星", "Second", aliases=["E\u0301toile"]),
        ],
        [
            _entry("star.one", "same-key", "甲星", "First"),
            _entry("star.two", "same-key", "乙星", "Second"),
        ],
        [
            _entry("star.same", "star-one", "甲星", "First"),
            _entry("Star.same", "star-two", "乙星", "Second"),
        ],
    ],
    ids=(
        "english-casefold",
        "chinese",
        "alias",
        "unicode-nfc",
        "english-key",
        "name-ref-casefold",
    ),
)
def test_unicode_case_chinese_english_and_alias_ambiguity_fails_closed(
    tmp_path: Path,
    entries: list[dict[str, object]],
) -> None:
    with pytest.raises(NameCatalogError):
        NameCatalog.load(_write_catalog(tmp_path, entries))


@pytest.mark.parametrize(
    "entry",
    [
        _entry(
            "planet.main-invalid",
            "main-invalid",
            "火星",
            "Mars",
            category="planet",
            pool="main",
        ),
        _entry(
            "constellation.child-invalid",
            "child-invalid",
            "猎户座",
            "Orion",
            category="constellation",
            pool="child",
        ),
        _entry("star.no-chinese", "no-chinese", "No Chinese", "No Chinese"),
        _entry("star.no-english", "no-english", "只有中文", "只有中文"),
    ],
    ids=("main-category", "child-category", "explicit-chinese", "explicit-english"),
)
def test_pool_and_explicit_bilingual_authority_rules_fail_closed(
    tmp_path: Path,
    entry: dict[str, object],
) -> None:
    with pytest.raises(NameCatalogError):
        NameCatalog.load(_write_catalog(tmp_path, [entry]))


@pytest.mark.parametrize("pool", [NamePool.MAIN, NamePool.CHILD])
def test_occupied_base_pool_uses_numbered_layers_without_health_exhaustion(pool: NamePool) -> None:
    catalog = NameCatalog.load_managed()
    bases = catalog.snapshots_for_allocator(pool=pool)
    first = available_name_snapshots(bases, bases)
    second = available_name_snapshots(bases, (*bases, *first))
    assert len(bases) == len(first) == len(second)
    assert first[0].category == bases[0].category == second[0].category
    assert first[0].display_name() == bases[0].zh_cn + "\uff081\uff09"
    assert second[0].display_name(DisplayLanguage.EN) == bases[0].en + " (2)"
    assert catalog.snapshot_for_allocator(first[0].name_ref) == first[0]
    assert len({name.english_name_key for name in (*bases, *first, *second)}) == 3 * len(bases)
    assert available_name_snapshots(bases, (*bases[1:], *first)) == (bases[0],)
    assert available_name_snapshots(bases, (*bases, *first[1:])) == (first[0],)

    health = catalog.health(reserved_name_refs=tuple(name.name_ref for name in (*bases, *first)))
    assert getattr(health, f"available_{pool.value}_names") == 0
    assert getattr(health, f"reserved_{pool.value}_names") == 2 * len(bases)
    assert health.status is NameCatalogStatus.HEALTHY


def test_numbered_slot_does_not_duplicate_an_existing_display_name() -> None:
    catalog = NameCatalog.load_managed()
    base = catalog.snapshot_for_allocator("constellation.orion")
    prior = base.model_copy(update={"name_ref": "legacy.entry", "english_name_key": "legacy-entry", "en": "ORION (1)"})
    variant, = available_name_snapshots((base,), (base, prior))
    assert variant.en == base.en + " (2)"
    with pytest.raises(NameCatalogReservationError):
        catalog.snapshot_for_allocator("name-slot.v1." + "0" * 64 + ".1")
