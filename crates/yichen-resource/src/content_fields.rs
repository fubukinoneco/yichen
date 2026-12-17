//! Resource-owned material for one standard Task. Selection rules are data, not Workbench tools.
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

pub const FIELD_TABLE: &str = include_str!("../content/字段表.json");

/// Only the already frozen boundary; asking for the material never enumerates the package.
pub fn formal_item_projection(row: &yichen_contracts::ResourceManagerResourceItem) -> Value {
    let tech = row.script_facts.lightweight_technical.as_ref();
    let relative = row
        .source_refs
        .iter()
        .find(|r| r.role == "resource_boundary")
        .map(|r| r.relative_ref.as_str());
    json!({"source_label":row.source_labels.first().map(String::as_str).or_else(||relative.and_then(|r|r.rsplit('/').next())),
        "boundary_relative_path":relative, "metadata":{"kind":tech.map(|t|t.kind),"file_extension":tech.and_then(|t|t.file_extension.as_deref()),
        "size_bytes":tech.and_then(|t|t.file_size_bytes),"immediate_entry_count":tech.and_then(|t|t.direct_child_count)}})
}

#[derive(Deserialize)]
pub struct FieldTable {
    version: u32,
    workflow: String,
    delivery: String,
    templates: Vec<Value>,
    fields: Vec<Value>,
    terms: Vec<Value>,
    sites: Vec<Value>,
    formats: Map<String, Value>,
    #[serde(rename = "commonSites")]
    common_sites: Vec<String>,
    subjects: Map<String, Value>,
    #[serde(skip)]
    revision: String,
}

fn string<'a>(row: &'a Value, key: &str) -> &'a str {
    row.get(key).and_then(Value::as_str).unwrap_or_default()
}

impl FieldTable {
    pub fn embedded() -> Result<Self, &'static str> {
        Self::parse(FIELD_TABLE)
    }

    pub fn parse(text: &str) -> Result<Self, &'static str> {
        const ERR: &str = "resource.content_field_table_invalid";
        let mut t: Self =
            serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|_| ERR)?;
        let ids: BTreeSet<_> = t.templates.iter().map(|r| string(r, "id")).collect();
        let sites: BTreeSet<_> = t.sites.iter().map(|r| string(r, "id")).collect();
        let mut field_keys = BTreeSet::new();
        if t.version != 1
            || t.workflow.trim().is_empty()
            || ids.is_empty()
            || ids.len() != t.templates.len()
            || ids.contains("")
            || sites.contains("")
            || sites.len() != t.sites.len()
        {
            return Err(ERR);
        }
        for field in &t.fields {
            let target = string(field, "template");
            if (target != "*" && !ids.contains(target))
                || string(field, "id").is_empty()
                || string(field, "label").is_empty()
                || !field_keys.insert((target, string(field, "id")))
            {
                return Err(ERR);
            }
        }
        for term in &t.terms {
            let key = string(term, "field");
            if !ids.contains(string(term, "template"))
                || (!field_keys.contains(&(string(term, "template"), key))
                    && !field_keys.contains(&("*", key)))
                || string(term, "label").is_empty()
            {
                return Err(ERR);
            }
        }
        if t.common_sites.iter().any(|s| !sites.contains(s.as_str()))
            || t.templates
                .iter()
                .chain(&t.terms)
                .chain(&t.fields)
                .any(|r| {
                    r["sites"].as_array().is_some_and(|v| {
                        v.iter()
                            .any(|s| !s.as_str().is_some_and(|k| sites.contains(k)))
                    })
                })
        {
            return Err(ERR);
        }
        t.revision = format!("{:x}", Sha256::digest(text.as_bytes()))[..16].to_owned();
        Ok(t)
    }

    pub fn definition(&self) -> Value {
        json!({"revision":self.revision,"fields":self.fields,"templates":self.templates,"terms":self.terms})
    }

    /// Even when the identity is unknown, the harness can choose a route in this Task.
    /// No per-cell callbacks; editorial examples, UI styling and unavailable Web tools cost no prompt tokens.
    pub fn material(
        &self,
        projection: Value,
        prior: &Value,
        note: &str,
        web_available: bool,
    ) -> Value {
        let meta = &projection["metadata"];
        let kind = string(meta, "kind");
        let extent = match kind {
            "file" => meta["size_bytes"].as_u64().map(|n| format!("{n} 字节")),
            "directory" => meta["immediate_entry_count"]
                .as_u64()
                .map(|n| format!("{n} 个直属项")),
            _ => None,
        };
        let local = [
            ("source_label", projection["source_label"].clone()),
            (
                "boundary_relative_path",
                projection["boundary_relative_path"].clone(),
            ),
            ("kind", meta["kind"].clone()),
            ("file_extension", meta["file_extension"].clone()),
            ("extent", json!(extent)),
        ];
        let compact_field = |f: &Value| {
            let mut row = vec![
                f["id"].clone(),
                f["label"].clone(),
                f["format"].clone(),
                f["meaning"].clone(),
            ];
            if f["options"].as_array().is_some_and(|v| !v.is_empty()) {
                row.push(f["options"].clone());
            }
            if let Some(v) = f.get("when") {
                row.push(json!({"if":v}));
            }
            if web_available && let Some(v) = f.get("sites") {
                row.push(json!({"sites":v}));
            }
            Value::Array(row)
        };
        let mut routes = Map::new();
        for template in &self.templates {
            let id = string(template, "id");
            let cols: Vec<_> = self
                .fields
                .iter()
                .filter(|f| string(f, "template") == id)
                .map(compact_field)
                .collect();
            let mut row = vec![
                template["label"].clone(),
                template["meaning"].clone(),
                json!(cols),
            ];
            if web_available {
                row.push(template["sites"].clone());
            }
            routes.insert(id.to_owned(), Value::Array(row));
        }
        let common: Vec<_> = self
            .fields
            .iter()
            .filter(|f| string(f, "template") == "*")
            .map(compact_field)
            .collect();
        let terms: Vec<_> = self
            .terms
            .iter()
            .map(|t| {
                let mut row = vec![
                    t["template"].clone(),
                    t["field"].clone(),
                    t["label"].clone(),
                    t["meaning"].clone(),
                    t["aliases"].clone(),
                ];
                if web_available {
                    row.extend([t["mode"].clone(), t["sites"].clone()]);
                }
                if let Some(v) = t.get("when") {
                    row.push(json!({"if":v}));
                }
                Value::Array(row)
            })
            .collect();
        let mut result = json!({"task":self.workflow,"local":local.map(|(id,value)|json!({ "id":id,"value":value})),
            "field_table_revision":self.revision,
            "legend":"模板：[名称，适用对象，字段，建议来源(如可用)]。字段：[键，名称，形状，含义，可选词池或条件]。词条：[模板，字段，显示词，定义，别名；有网络时附追加/替换及站点]。词条不是额外待填列。",
            "common":common,"templates":routes,"terms":terms,
            "formats":self.formats_for_task(),
            "return_shape":{"values":{},"sources":[]},
            "delivery":self.delivery});
        if self
            .fields
            .iter()
            .any(|f| string(f, "format") == "subjects")
        {
            result["subject_choices"] = json!(self.subjects);
        }
        if let Some(key) = self
            .fields
            .iter()
            .find(|f| string(f, "summary") == "template")
            .and_then(|f| f["id"].as_str())
            && let Some(hint) = prior.get(key).and_then(Value::as_str)
        {
            result["previously_approved_template"] = json!(hint);
        }
        if !note.is_empty() {
            result["item_note"] = json!(note);
        }
        if web_available {
            result["source_hints"] = json!({"common":self.common_sites,"sites":self.sites.iter().map(|s|
                (string(s,"id").to_owned(),json!([s["label"],s["when"],s["search"],s["keep"],s["address"]]))
            ).collect::<Map<_,_>>()});
        } else {
            result["available_material"] = "本次宿主没有提供网页检索；不报告未执行的外查。".into();
        }
        result
    }

    fn formats_for_task(&self) -> Value {
        // Open format names and data-defined descriptions permit new fields without changing the wire contract.
        json!(&self.formats)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edit_table_not_api_changes_harness_material_and_ui() {
        let mut raw: Value = serde_json::from_str(FIELD_TABLE).unwrap();
        let initial = FieldTable::embedded().unwrap();
        raw["workflow"] = json!("编辑后的任务目标");
        raw["delivery"] = json!("编辑后的交付建议");
        raw["fields"].as_array_mut().unwrap().push(json!({"id":"edition_hint","label":"版本线索",
            "meaning":"资源管理员自定义的检索词","format":"tags","group":"tag","template":"game","options":[]}));
        let amended = FieldTable::parse(&raw.to_string()).unwrap();
        let local = json!({"source_label":"练习用资料","metadata":{"kind":"file","size_bytes":32}});
        let material = amended.material(local.clone(), &json!({}), "", false);
        assert_ne!(
            amended.definition()["revision"],
            initial.definition()["revision"]
        );
        assert_eq!(material["task"], raw["workflow"]);
        assert_eq!(material["delivery"], raw["delivery"]);
        assert!(
            material["templates"]["game"][2]
                .as_array()
                .unwrap()
                .iter()
                .any(|f| f[0] == "edition_hint")
        );
        assert!(
            amended.definition()["fields"]
                .as_array()
                .unwrap()
                .iter()
                .any(|f| f["id"] == "edition_hint" && f["group"] == "tag")
        );
        assert!(material.get("source_hints").is_none());
        assert!(!material.to_string().contains("https://"));
        assert_eq!(material["local"].as_array().unwrap().len(), 5);
        let with_hints = initial.material(local, &json!({}), "", true);
        let galgame = with_hints["terms"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t[2] == "Galgame")
            .unwrap();
        for key in galgame[6].as_array().unwrap() {
            assert!(with_hints["source_hints"]["sites"][key.as_str().unwrap()].is_array());
        }
    }
}
