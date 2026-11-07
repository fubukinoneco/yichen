"""Create inert SQLite images from the audited pre-versioning DDL, once."""
from __future__ import annotations

import json
from pathlib import Path
import sqlite3


def main() -> None:
    directory = Path(__file__).resolve().parent / "memes"
    directory.mkdir(exist_ok=True)
    root = Path(__file__).resolve().parents[4]
    schema = (root / "tests/beichen_hub/fixtures/meme_catalog_unversioned.sql").read_text(encoding="utf-8")
    profile = {"prefix": "/\u8868\u60c5", "category": "\u5206\u7c7b", "tags": "\u6807\u7b7e", "id": "\u7f16\u53f7", "separator": "\uff1b"}
    mutations = {
        "empty": (),
        "nonempty": ("INSERT INTO items(id,name,category_id,original_hash,original_metadata) VALUES('m_test','synthetic','c_test','synthetic-hash','{}')",),
        "orphan-tags": ("INSERT INTO item_tags VALUES('m_missing','t_missing')",),
        "future": ("PRAGMA user_version=1",),
        "lookalike": ("CREATE TABLE sqliteXforeign(material TEXT)",),
    }
    for name, statements in mutations.items():
        target = directory / (name + ".sqlite3")
        if target.exists():
            raise FileExistsError(target)
        with sqlite3.connect(target) as database:
            database.executescript(schema)
            database.execute("ALTER TABLE selections ADD COLUMN snapshot_request_id TEXT")
            database.execute("ALTER TABLE selections ADD COLUMN producer_run_id TEXT")
            database.execute("CREATE UNIQUE INDEX selection_snapshot_request ON selections(snapshot_request_id)")
            database.execute("INSERT INTO meta VALUES(1,7,?)", (json.dumps(profile),))
            database.execute("INSERT INTO categories(id,name,normalized_name) VALUES('c_test','synthetic','synthetic')")
            for statement in statements:
                database.execute(statement)
        print(target.name)


if __name__ == "__main__":
    main()
