CREATE TABLE meta(singleton INTEGER PRIMARY KEY CHECK(singleton=1),revision INTEGER NOT NULL,profile TEXT NOT NULL);
CREATE TABLE categories(id TEXT PRIMARY KEY,name TEXT NOT NULL,normalized_name TEXT NOT NULL UNIQUE,enabled INTEGER NOT NULL DEFAULT 1);
CREATE TABLE tags(id TEXT PRIMARY KEY,name TEXT NOT NULL,normalized_name TEXT NOT NULL UNIQUE,enabled INTEGER NOT NULL DEFAULT 1);
CREATE TABLE items(id TEXT PRIMARY KEY,name TEXT NOT NULL,category_id TEXT NOT NULL REFERENCES categories(id),original_hash TEXT NOT NULL,original_metadata TEXT NOT NULL,small_hash TEXT,small_metadata TEXT,small_error TEXT,enabled INTEGER NOT NULL DEFAULT 1,deleted INTEGER NOT NULL DEFAULT 0);
CREATE TABLE item_tags(item_id TEXT NOT NULL REFERENCES items(id) ON DELETE CASCADE,tag_id TEXT NOT NULL REFERENCES tags(id),PRIMARY KEY(item_id,tag_id));
CREATE INDEX item_category ON items(category_id,enabled,deleted);
CREATE INDEX item_original ON items(original_hash);
CREATE INDEX item_tag_lookup ON item_tags(tag_id,item_id);
CREATE TABLE selections(selection_key TEXT PRIMARY KEY,selector_json TEXT NOT NULL,attachment_json TEXT NOT NULL,tool_execution_id TEXT);
