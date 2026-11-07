from __future__ import annotations

from contextlib import closing
import hashlib
import io
import json
from pathlib import Path
import sqlite3
import zipfile

import pytest

from core.beichen_hub import AttachmentLocator, AttachmentLocatorKind, AttachmentMediaType, AttachmentReference
from core.beichen_hub.memes.commands import DEFAULT_PROFILE, normalize
from core.beichen_hub.memes.service import MEME_LIBRARY_SCHEMA_VERSION, MemeLibraryError, MemeLibraryService

from .test_meme_library import _image, _import, _mutate, _select


@pytest.fixture
def library(tmp_path):
    return MemeLibraryService(tmp_path, channel_enabled=lambda event: True)


def _legacy_catalog(tmp_path, *, deleted=None):
    root = tmp_path / "meme_library"
    root.mkdir()
    for directory in ("originals", "small", "outgoing"):
        (root / directory).mkdir()
    data = _image()
    digest = hashlib.sha256(data).hexdigest()
    for directory in ("originals", "small"):
        (root / directory / digest).write_bytes(data)
    outgoing = root / "outgoing" / (digest + ".png")
    outgoing.write_bytes(data)
    profile = {**DEFAULT_PROFILE, "prefix": "/贴纸"}
    attachment = AttachmentReference(
        media_type=AttachmentMediaType.IMAGE, filename="old.png", mime_type="image/png", size_bytes=len(data),
        locators=[AttachmentLocator(kind=AttachmentLocatorKind.LOCAL_PATH, value=str(outgoing))],
        metadata={"sha256": digest, "meme": {"id": "m_old", "category": "试建分类", "tags": ["自有标签"], "variant": "small"}},
    )
    with closing(sqlite3.connect(root / "catalog.sqlite3")) as db, db:
        db.executescript((Path(__file__).parent / "fixtures/meme_catalog_unversioned.sql").read_text(encoding="utf-8"))
        db.execute("INSERT INTO meta VALUES(1,7,?)", (json.dumps(profile, ensure_ascii=False),))
        db.executemany("INSERT INTO categories VALUES(?,?,?,?)", [
            ("c_old", "试建分类", normalize("试建分类"), 1),
            ("c_other", "其他空分类", normalize("其他空分类"), 0),
            ("c_seed", "开心", normalize("开心"), 1),
            ("c_disabled_seed", "思考", normalize("思考"), 0),
        ])
        db.executemany("INSERT INTO tags VALUES(?,?,?,?)", [
            ("t_default", "温和", normalize("温和"), 1),
            ("t_custom", "自有标签", normalize("自有标签"), 0),
        ])
        db.execute("INSERT INTO selections VALUES(?,?,?,?)", ("old-selection", '{"immutable":true}', attachment.model_dump_json(), "old-execution"))
        if deleted is not None:
            metadata = json.dumps({"mime_type": "image/png", "size_bytes": len(data), "width": 24, "height": 24})
            db.execute("INSERT INTO items(id,name,category_id,original_hash,original_metadata,deleted) VALUES(?,?,?,?,?,?)", ("m_old", "old", "c_old", digest, metadata, int(deleted)))
            db.execute("INSERT INTO item_tags VALUES('m_old','t_custom')")
    return root, profile, attachment


def _files(root):
    return {path.relative_to(root).as_posix(): path.read_bytes()
            for directory in ("originals", "small", "outgoing") for path in (root / directory).iterdir() if path.is_file()}


def test_new_library_has_one_default_category_and_unchanged_default_tags(library):
    catalog = library.catalog()
    assert [category["name"] for category in catalog["categories"]] == ["默认"]
    assert {tag["name"] for tag in catalog["tags"]} == {"温和", "强烈", "赞同", "否定", "等待", "鼓励", "道歉", "庆祝", "无字", "带字"}
    assert catalog["revision"] == 0
    with library._db() as db:
        assert db.execute("PRAGMA user_version").fetchone()[0] == MEME_LIBRARY_SCHEMA_VERSION == 1


def test_empty_unversioned_upgrade_is_atomic_one_time_and_preserves_custom_terms_tags_profile_snapshots(tmp_path):
    root, profile, attachment = _legacy_catalog(tmp_path)
    before_files = _files(root)
    with closing(sqlite3.connect(root / "catalog.sqlite3")) as db:
        selection = db.execute("SELECT * FROM selections").fetchone()
        tags = db.execute("SELECT * FROM tags ORDER BY id").fetchall()
    library = MemeLibraryService(tmp_path)
    catalog = library.catalog()
    assert catalog["revision"] == 8
    categories = {category["id"]: category for category in catalog["categories"]}
    assert categories["c_old"] == {"id": "c_old", "name": "试建分类", "enabled": True}
    assert categories["c_other"] == {"id": "c_other", "name": "其他空分类", "enabled": False}
    assert categories["c_disabled_seed"] == {"id": "c_disabled_seed", "name": "思考", "enabled": False}
    assert "c_seed" not in categories
    assert len(categories) == 4 and sum(category["name"] == "默认" for category in categories.values()) == 1
    assert catalog["command_profile"] == profile
    assert library.snapshot()["items"] == []
    assert _files(root) == before_files
    assert library.read_outgoing(attachment) == _image()
    with library._db() as db:
        assert db.execute("PRAGMA user_version").fetchone()[0] == 1
        assert tuple(db.execute("SELECT selection_key,selector_json,attachment_json,tool_execution_id FROM selections").fetchone()) == selection
        assert [tuple(row) for row in db.execute("SELECT * FROM tags ORDER BY id")] == tags
        assert db.execute("PRAGMA foreign_key_check").fetchall() == []
        columns = {row[1]: row for row in db.execute("PRAGMA table_info(items)")}
        assert columns["category_id"][3] == 0 and "trash_attributes" in columns
    assert MemeLibraryService(tmp_path).catalog() == catalog


def test_empty_upgrade_retains_existing_default_identity_and_disabled_setting(tmp_path):
    root, _, _ = _legacy_catalog(tmp_path)
    with closing(sqlite3.connect(root / "catalog.sqlite3")) as db, db:
        db.execute("INSERT INTO categories VALUES(?,?,?,?)", ("c_user_default", "默认", normalize("默认"), 0))
    catalog = MemeLibraryService(tmp_path).catalog()
    defaults = [category for category in catalog["categories"] if category["name"] == "默认"]
    assert defaults == [{"id": "c_user_default", "name": "默认", "enabled": False}]
    assert MemeLibraryService(tmp_path).catalog() == catalog


def test_version_one_empty_library_never_resets_custom_categories_or_reseeds_deleted_defaults(library):
    default = library.catalog()["categories"][0]
    custom = _mutate(library, "category.create", name="我保留的分类")["id"]
    _mutate(library, "category.delete", id=default["id"])
    reopened = MemeLibraryService(library.root.parent)
    assert [category["id"] for category in reopened.catalog()["categories"]] == [custom]
    item = _import(reopened, category_id=custom)
    _mutate(reopened, "item.trash", id=item["id"])
    _mutate(reopened, "item.delete", id=item["id"], confirm=True)
    after_delete = reopened.catalog()
    assert MemeLibraryService(library.root.parent).catalog() == after_delete
    assert [category["id"] for category in after_delete["categories"]] == [custom]


@pytest.mark.parametrize("deleted", [False, True])
def test_unversioned_upgrade_rejects_any_image_without_changing_database_or_files(tmp_path, deleted):
    root, _, _ = _legacy_catalog(tmp_path, deleted=deleted)
    before_database, before_files = (root / "catalog.sqlite3").read_bytes(), _files(root)
    with pytest.raises(MemeLibraryError) as error:
        MemeLibraryService(tmp_path).catalog()
    assert error.value.code == "legacy_library_not_empty"
    assert (root / "catalog.sqlite3").read_bytes() == before_database
    assert _files(root) == before_files


def test_unknown_future_schema_fails_before_ddl_without_changing_data(tmp_path):
    root, _, _ = _legacy_catalog(tmp_path)
    with closing(sqlite3.connect(root / "catalog.sqlite3")) as db:
        db.execute("PRAGMA user_version=2")
    before_database, before_files = (root / "catalog.sqlite3").read_bytes(), _files(root)
    with pytest.raises(MemeLibraryError) as error:
        MemeLibraryService(tmp_path).catalog()
    assert error.value.code == "unsupported_schema"
    assert (root / "catalog.sqlite3").read_bytes() == before_database
    assert _files(root) == before_files


def test_empty_upgrade_rolls_back_schema_and_taxonomy_if_interrupted(tmp_path, monkeypatch):
    root, _, _ = _legacy_catalog(tmp_path)
    before_database, before_files = (root / "catalog.sqlite3").read_bytes(), _files(root)
    upgrade = MemeLibraryService._upgrade_empty_catalog

    def interrupted(db):
        upgrade(db)
        raise RuntimeError("synthetic interruption")

    monkeypatch.setattr(MemeLibraryService, "_upgrade_empty_catalog", staticmethod(interrupted))
    library = MemeLibraryService(tmp_path)
    with pytest.raises(RuntimeError, match="synthetic interruption"):
        library.catalog()
    assert library._initialized is False
    assert (root / "catalog.sqlite3").read_bytes() == before_database
    assert _files(root) == before_files
    monkeypatch.setattr(MemeLibraryService, "_upgrade_empty_catalog", staticmethod(upgrade))
    assert {category["name"] for category in library.catalog()["categories"]} == {"默认", "试建分类", "其他空分类", "思考"}


def test_trash_owns_original_taxonomy_can_delete_terms_and_restore_them_without_touching_images(library):
    category = _mutate(library, "category.create", name="原分类", enabled=False)["id"]
    tag = _mutate(library, "tag.create", name="原标签", enabled=False)["id"]
    item = _import(library, category_id=category, tag_ids=[tag])
    original, small = library.image_bytes(item["id"], "original"), library.image_bytes(item["id"])
    _mutate(library, "item.trash", id=item["id"])
    with library._db() as db:
        row = db.execute("SELECT * FROM items WHERE id=?", (item["id"],)).fetchone()
        assert row["category_id"] is None
        assert json.loads(row["trash_attributes"])["category"]["name"] == "原分类"
        assert db.execute("SELECT 1 FROM item_tags WHERE item_id=?", (item["id"],)).fetchone() is None
    for operation, identity in (("category.delete", category), ("tag.delete", tag)):
        _mutate(library, operation, id=identity)
    assert library.query()["total"] == 0
    trashed = library.query(include_deleted=True)["items"][0]
    assert trashed == {**item, "deleted": True}
    assert library.query(include_deleted=True, category_id=category, tag_ids=[tag])["total"] == 1
    assert library.query(include_deleted=True, query="原分类")["total"] == 1
    assert library.query(include_deleted=True, query="原标签")["total"] == 1
    assert library.query(include_deleted=True, available_only=True)["total"] == 0
    with pytest.raises(MemeLibraryError) as error:
        library.prepare_attachment(item["id"])
    assert error.value.code == "not_available"
    with zipfile.ZipFile(io.BytesIO(library.export_archive())) as archive:
        manifest = json.loads(archive.read("catalog.json"))
        assert manifest["items"][0]["category"] == "原分类"
        assert manifest["items"][0]["tags"] == ["原标签"]
        assert archive.read(manifest["items"][0]["original_file"]) == original[0]
    _mutate(library, "item.restore", id=item["id"])
    assert library.query()["items"][0] == item
    catalog = library.catalog()
    assert next(term for term in catalog["categories"] if term["id"] == category)["enabled"] is False
    assert next(term for term in catalog["tags"] if term["id"] == tag)["enabled"] is False
    assert library.image_bytes(item["id"], "original") == original
    assert library.image_bytes(item["id"]) == small
    with library._db() as db:
        assert db.execute("SELECT trash_attributes FROM items WHERE id=?", (item["id"],)).fetchone()[0] is None
        assert db.execute("PRAGMA foreign_key_check").fetchall() == []


def test_restore_preserves_snapshot_names_without_overwriting_renamed_terms_and_reuses_normalized_names(library):
    category = _mutate(library, "category.create", name="Album")["id"]
    tag = _mutate(library, "tag.create", name="Happy")["id"]
    item = _import(library, category_id=category, tag_ids=[tag])
    _mutate(library, "item.trash", id=item["id"])
    _mutate(library, "category.update", id=category, name="Renamed category")
    _mutate(library, "tag.update", id=tag, name="Renamed tag")
    _mutate(library, "item.trash", id=item["id"])
    _mutate(library, "item.restore", id=item["id"])
    restored = library.query()["items"][0]
    assert restored["category"] == "Album" and restored["tags"] == ["Happy"]
    assert restored["category_id"] != category and restored["tag_ids"] != [tag]
    catalog = library.catalog()
    assert next(term["name"] for term in catalog["categories"] if term["id"] == category) == "Renamed category"
    assert next(term["name"] for term in catalog["tags"] if term["id"] == tag) == "Renamed tag"

    _mutate(library, "item.trash", id=item["id"])
    _mutate(library, "category.delete", id=restored["category_id"])
    _mutate(library, "tag.delete", id=restored["tag_ids"][0])
    reused_category = _mutate(library, "category.create", name="album", enabled=False)["id"]
    reused_tag = _mutate(library, "tag.create", name="happy", enabled=False)["id"]
    _mutate(library, "item.restore", id=item["id"])
    reused = library.query()["items"][0]
    assert reused["category_id"] == reused_category and reused["tag_ids"] == [reused_tag]
    catalog = library.catalog()
    assert next(term for term in catalog["categories"] if term["id"] == reused_category)["enabled"] is False
    assert next(term for term in catalog["tags"] if term["id"] == reused_tag)["enabled"] is False


def test_active_references_still_block_taxonomy_deletion_but_batch_trash_does_not(library):
    category = _mutate(library, "category.create", name="共有分类")["id"]
    tag = _mutate(library, "tag.create", name="共有标签")["id"]
    first = _import(library, category_id=category, tag_ids=[tag])
    second = _import(library, "blue", category_id=category, tag_ids=[tag])
    _mutate(library, "item.trash", id=first["id"])
    for kind, identity in (("category", category), ("tag", tag)):
        with pytest.raises(MemeLibraryError) as error:
            _mutate(library, kind + ".delete", id=identity)
        assert error.value.code == kind + "_in_use"
    _mutate(library, "item.trash", ids=[first["id"], second["id"]])
    _mutate(library, "category.delete", id=category)
    _mutate(library, "tag.delete", id=tag)
    _mutate(library, "item.restore", ids=[first["id"], second["id"]])
    assert library.query(category_id=category, tag_ids=[tag])["total"] == 2
    catalog = library.catalog()
    assert sum(term["name"] == "共有分类" for term in catalog["categories"]) == 1
    assert sum(term["name"] == "共有标签" for term in catalog["tags"]) == 1


def test_merging_live_tags_does_not_rewrite_trashed_properties_or_frozen_outgoing(library):
    first, second = library.catalog()["tags"][:2]
    item = _import(library, tag_ids=[first["id"]])
    attachment = _select(library, item)
    _mutate(library, "item.trash", id=item["id"])
    _mutate(library, "tag.merge", id=first["id"], target_id=second["id"])
    assert library.query(include_deleted=True)["items"][0]["tags"] == [first["name"]]
    _mutate(library, "item.restore", id=item["id"])
    assert library.query()["items"][0]["tag_ids"] == [first["id"]]
    assert library.read_outgoing(attachment) == _image()
    assert attachment.metadata["meme"]["tags"] == [first["name"]]


def test_command_profile_cannot_invalidate_recoverable_taxonomy(library):
    category = _mutate(library, "category.create", name="recoverable")["id"]
    item = _import(library, category_id=category)
    _mutate(library, "item.trash", id=item["id"])
    _mutate(library, "category.delete", id=category)
    before = library.catalog()
    with pytest.raises(ValueError, match="分隔符"):
        _mutate(library, "command.update", profile={**DEFAULT_PROFILE, "separator": "v"})
    assert library.catalog() == before
    _mutate(library, "item.restore", id=item["id"])
    assert library.query()["items"][0]["category"] == "recoverable"


def test_explicit_updates_to_trashed_attributes_never_create_live_references(library):
    item = _import(library)
    _mutate(library, "item.trash", id=item["id"])
    _mutate(library, "category.delete", id=item["category_id"])
    category = _mutate(library, "category.create", name="选择的新分类")["id"]
    tag = _mutate(library, "tag.create", name="选择的新标签")["id"]
    _mutate(library, "item.update", id=item["id"], category_id=category, tag_ids=[tag], name="renamed image")
    _mutate(library, "category.delete", id=category)
    _mutate(library, "tag.delete", id=tag)
    _mutate(library, "item.restore", id=item["id"])
    restored = library.query()["items"][0]
    assert restored["name"] == "renamed image"
    assert restored["category_id"] == category and restored["tag_ids"] == [tag]
