//! Read-only projections of the same synthetic item, with and without Web capability.

use serde_json::{Value, json};
use yichen_resource::content_fields::{FIELD_TABLE, FieldTable};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let table = FieldTable::embedded()?;
    let definition: Value = serde_json::from_str(FIELD_TABLE.trim_start_matches('\u{feff}'))?;
    let projection = json!({
        "source_label": "星河来信.zip",
        "boundary_relative_path": "样本/星河来信.zip",
        "metadata": {"kind": "file", "file_extension": "zip", "size_bytes": 4096}
    });
    let note = "只用于比较三种材料表达的合成记录。";
    println!("{}", serde_json::to_string(&json!({
        "definition": definition,
        "offline": table.material(projection.clone(), &Value::Null, note, false),
        "web": table.material(projection, &Value::Null, note, true),
    }))?);
    Ok(())
}
