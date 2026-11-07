use rusqlite::Connection;
use serde_json::{Value, json};

use super::*;
use super::super::{SCHEMA, default_world, load_world, persist_world};

mod identity_initialize;
mod map_patch;
mod publication_merge;
mod receipts;

const NOW: u64 = 1_900_000_000_000;

struct Fixture {
    connection: Connection,
    source: Source,
    member: SharedRoomMember,
}

impl Fixture {
    fn new() -> Self {
        let connection = Connection::open_in_memory().expect("isolated SQLite");
        connection.pragma_update(None, "foreign_keys", "ON").unwrap();
        connection.execute_batch(SCHEMA).unwrap();
        store::upgrade(&connection).unwrap();
        Self {
            connection,
            source: Source { owner_id: "a".repeat(64), owner_name: "Synthetic owner".into(),
                workspace_id: "b".repeat(32), directory: "synthetic-not-opened".into() },
            member: member('c', 'd', "Member A"),
        }
    }

    fn initialize(&mut self) -> Value {
        store::initialize(&mut self.connection, &self.source, &self.member, || Ok(())).unwrap()
    }

    fn world(&self) -> Value { load_world(&self.connection, &self.source, "published").unwrap().0 }

    fn save(&mut self, channel: &str, world: &Value) {
        let tx = self.connection.transaction().unwrap();
        persist_world(&tx, channel, world, world["revision"].as_u64().unwrap()).unwrap();
        tx.commit().unwrap();
    }

    fn invoke(&mut self, actor: &SharedRoomMember, call: SharedRoomCall)
        -> Result<(Value, Option<IdempotencyResultOrigin>), &'static str> {
        store::invoke(&mut self.connection, &self.source, actor, call, NOW, || Ok(()))
    }

    fn own_map(&self) -> Value { map(&self.world(), &self.member.owner.room_id()).clone() }
}

fn member(workspace: char, id: char, name: &str) -> SharedRoomMember {
    SharedRoomMember { owner: identity::ServerMemberRoomOwner::parse(&workspace.to_string().repeat(32),
        &id.to_string().repeat(32)).unwrap(), display_name: name.into() }
}

fn map<'a>(world: &'a Value, id: &str) -> &'a Value {
    world["maps"].as_array().unwrap().iter().find(|map| map["id"] == id).unwrap()
}

fn simple_patch(map: Value) -> patch::MapPatch {
    patch::MapPatch { map, added_tile_definitions: vec![], added_furniture_definitions: vec![] }
}

fn encoded_patch(map: &Value) -> String { json!({"map":map}).to_string() }

fn part(encoded: &str, map: &Value, revision: u64, mutation: u128, upload: u128) -> SharedMapPart {
    SharedMapPart { mutation_id: format!("{mutation:032x}"), upload_id: format!("{upload:032x}"),
        map_id: map["id"].as_str().unwrap().into(), expected_revision: revision,
        part_index: 0, part_count: 1, total_byte_length: encoded.len(), fragment: encoded.into(), expected_binding: None }
}

fn original_furniture(world: &Value) -> Value {
    let mut instance = world["maps"][0]["furniture"][0].clone();
    instance["id"] = json!("shared-furniture");
    instance["position"] = json!({"column":0,"row":2});
    instance
}
