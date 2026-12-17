//! Resource catalogue and task worksheets for the authenticated desktop owner.

type Result<T> = std::result::Result<T, &'static str>;
use crate::content_fields::{FIELD_TABLE, FieldTable};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

mod local_evidence;
pub use local_evidence::local_evidence;

const INVALID: &str = "resource.content_field_table_invalid";
const SCHEMA_VERSION: u64 = 1;
const SCHEMA: &str = include_str!("../content/catalogue-schema.json");
const WORKFLOW: &str = include_str!("../content/workflow.json");
const WORDING: &str = include_str!("../content/catalogue-wording.json");
pub const RETRIEVAL_REVIEW: &str = include_str!("../content/retrieval-review.txt");
pub const WORKSHEET_OPERATION: &str = "resource.content.prepare_fields";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Schema {
    version: u64,
    guidance: String,
    retired_templates: Vec<String>,
    templates: Vec<Value>,
    fields: Vec<Value>,
    terms: Vec<Value>,
    #[serde(default)]
    sites: Vec<Value>,
}

#[derive(Deserialize)]
struct DeliveryWording {
    delivery: String,
    template_format: String,
    #[serde(default)]
    formats: BTreeMap<String, String>,
}

pub struct Catalogue {
    active: FieldTable,
    pub workflow: String,
    pub delivery: String,
    wiki_sites: Vec<Value>,
    active_templates: BTreeSet<String>,
    review_searches: BTreeMap<String, String>,
    site_meanings: BTreeMap<String, String>,
    field_flags: BTreeMap<String, BTreeMap<String, Map<String, Value>>>,
    legacy_templates: Vec<Value>,
    legacy_fields: Vec<Value>,
}

fn parse<T: DeserializeOwned>(data: &str) -> Result<T> {
    serde_json::from_str(data.trim_start_matches('\u{feff}')).map_err(|_| INVALID)
}

fn key<'a>(row: &'a Value, field: &str) -> Result<&'a str> {
    row[field].as_str().ok_or_else(|| INVALID)
}

fn rows<'a>(table: &'a Value, field: &str) -> Result<&'a [Value]> {
    table[field]
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| INVALID)
}

pub fn catalogue() -> Result<Catalogue> {
    let mut table: Value = parse(FIELD_TABLE)?;
    let schema: Schema = parse(SCHEMA)?;
    let workflow: String = parse(WORKFLOW)?;
    let wording: DeliveryWording = parse(WORDING)?;
    if schema.version != SCHEMA_VERSION
        || schema.guidance.trim().is_empty()
        || workflow.trim().is_empty()
    {
        return Err(INVALID);
    }

    let active_templates = schema
        .templates
        .iter()
        .map(|row| key(row, "id").map(str::to_owned))
        .collect::<Result<BTreeSet<_>>>()?;
    let review_searches = schema
        .templates
        .iter()
        .filter_map(|row| {
            Some((
                row["id"].as_str()?.to_owned(),
                row["reviewSearch"].as_str()?.to_owned(),
            ))
        })
        .collect();
    let retired: BTreeSet<_> = schema
        .retired_templates
        .iter()
        .map(String::as_str)
        .collect();
    let legacy_rows = |field, id| -> Result<Vec<Value>> {
        let mut result = Vec::new();
        for row in rows(&table, field)? {
            if retired.contains(key(row, id)?) {
                result.push(row.clone());
            }
        }
        Ok(result)
    };
    let legacy_templates = legacy_rows("templates", "id")?;
    let legacy_fields = legacy_rows("fields", "template")?;
    if legacy_templates.len() != retired.len()
        || retired.len() != schema.retired_templates.len()
        || retired.iter().any(|id| active_templates.contains(*id))
    {
        return Err(INVALID);
    }
    let mut field_flags = BTreeMap::<String, BTreeMap<String, Map<String, Value>>>::new();
    for field in &schema.fields {
        let mut flags = Map::new();
        for flag in ["required", "allowBlank"] {
            match field.get(flag) {
                None | Some(Value::Bool(false)) => {}
                Some(Value::Bool(true)) => {
                    flags.insert(flag.into(), Value::Bool(true));
                }
                _ => return Err(INVALID),
            }
        }
        if !flags.is_empty() {
            field_flags
                .entry(key(field, "template")?.to_owned())
                .or_default()
                .insert(key(field, "id")?.to_owned(), flags);
        }
    }
    let mut sites = BTreeMap::new();
    for row in rows(&table, "sites")?.iter().cloned() {
        sites.insert(key(&row, "id")?.to_owned(), row);
    }
    let wiki_sites = schema
        .sites
        .iter()
        .filter(|row| row.get("wikiDomain").is_some())
        .cloned()
        .collect();
    let mut local_sites = BTreeSet::new();
    for row in schema.sites {
        let id = key(&row, "id")?.to_owned();
        if !local_sites.insert(id.clone()) {
            return Err(INVALID);
        }
        sites.insert(id, row);
    }
    let mut site_ids = BTreeSet::new();
    for list in std::iter::once(rows(&table, "commonSites")?).chain(
        schema
            .templates
            .iter()
            .chain(&schema.fields)
            .chain(&schema.terms)
            .filter_map(|row| row["sites"].as_array().map(Vec::as_slice)),
    ) {
        for id in list {
            site_ids.insert(id.as_str().ok_or(INVALID)?.to_owned());
        }
    }
    sites.retain(|id, _| site_ids.contains(id));
    let site_meanings = sites
        .iter()
        .filter_map(|(id, row)| Some((id.clone(), row["meaning"].as_str()?.to_owned())))
        .collect();
    let workflow = format!("{}\n{}", workflow.trim(), schema.guidance.trim());
    table["workflow"] = json!(workflow);
    table["delivery"] = json!(wording.delivery);
    table["formats"]["template"] = json!(wording.template_format);
    for (format, description) in wording.formats {
        table["formats"][format] = json!(description);
    }
    table["templates"] = json!(schema.templates);
    table["fields"] = json!(schema.fields);
    table["terms"] = json!(schema.terms);
    table["sites"] = json!(sites.into_values().collect::<Vec<_>>());
    Ok(Catalogue {
        active: FieldTable::parse(&table.to_string())?,
        workflow,
        delivery: wording.delivery,
        wiki_sites,
        active_templates,
        review_searches,
        site_meanings,
        field_flags,
        legacy_templates,
        legacy_fields,
    })
}

impl Catalogue {
    pub fn wiki_sites(&self) -> &[Value] {
        &self.wiki_sites
    }

    pub fn definition(&self) -> Value {
        let mut definition = self.active.definition();
        definition["legacyTemplates"] = json!(self.legacy_templates);
        definition["legacyFields"] = json!(self.legacy_fields);
        definition
    }

    pub fn material(
        &self,
        projection: Value,
        prior: &Value,
        note: &str,
        include_shared: bool,
        web_available: bool,
    ) -> Value {
        let mut material =
            self.active
                .material(projection, prior, note, include_shared && web_available);
        if material["previously_approved_template"]
            .as_str()
            .is_some_and(|id| !self.active_templates.contains(id))
            && let Some(material) = material.as_object_mut()
        {
            material.remove("previously_approved_template");
        }
        if !include_shared {
            return material;
        }
        material["branch_tool_schema"] = json!(1);
        if web_available {
            material["web_available"] = json!(true);
            material["source_hints"]["reading"] = json!(self.review_searches);
            if let Some(sites) = material["source_hints"]["sites"].as_object_mut() {
                for (id, card) in sites {
                    if let (Some(meaning), Some(when)) =
                        (self.site_meanings.get(id), card[1].as_str())
                    {
                        card[1] = json!(format!("简介：{meaning}；适用：{when}"));
                    }
                }
            }
        }
        let mark = |template: &str, fields: &mut Value| {
            if let Some(flags) = self.field_flags.get(template)
                && let Some(rows) = fields.as_array_mut()
            {
                for row in rows {
                    if let Some(marker) = row[0].as_str().and_then(|id| flags.get(id))
                        && let Some(cells) = row.as_array_mut()
                    {
                        cells.push(Value::Object(marker.clone()));
                    }
                }
            }
        };
        mark("*", &mut material["common"]);
        if let Some(templates) = material["templates"].as_object_mut() {
            for (id, template) in templates {
                mark(id, &mut template[2]);
            }
        }
        material["legend"] = "模板：[名称，适用对象，字段，建议来源(如可用)]。字段：[键，名称，形状，含义，词池或选项]；required 是必填处理，allowBlank 允许明确填空列表，if 是条件。词条：[模板，字段，显示词，定义，别名；获准联网时附路由]，不是额外列。".into();
        material
    }
}

/// Convert a full frozen worksheet into its first-round projection. The full
/// copy stays native and can only be read via the resource's original loan.
pub fn initial_worksheet(full: &Value) -> Result<Value> {
    let mut lean = full.as_object().ok_or(INVALID)?.clone();
    for key in ["terms", "subject_choices", "source_hints"] {
        lean.remove(key);
    }
    let templates = full["templates"]
        .as_object()
        .ok_or(INVALID)?
        .iter()
        .map(|(id, branch)| {
            Ok((
                id.clone(),
                Value::Array(
                    branch
                        .as_array()
                        .ok_or(INVALID)?
                        .iter()
                        .take(2)
                        .cloned()
                        .collect(),
                ),
            ))
        })
        .collect::<Result<Map<_, _>>>()?;
    lean.insert("templates".into(), json!(templates));
    let common = full["common"].as_array().ok_or(INVALID)?;
    let formats = common
        .iter()
        .filter_map(|field| {
            let format = field[2].as_str()?;
            Some((format.to_owned(), full["formats"].get(format)?.clone()))
        })
        .collect::<Map<_, _>>();
    lean.insert("formats".into(), json!(formats));
    lean.insert("legend".into(), json!("templates 只列名称与适用对象。字段数组按键、名称、形状、含义、选项读取；末尾标记 required 表示要回答，allowBlank 允许显式空列表，if 指适用条件。"));
    let hints = &full["source_hints"];
    let mut use_tool = "确定每行主类后，将行号与主类键一起交给本任务的只读工具。同包可一次取多行，返回相应字段、检索维度和各行已采集的规格，再填写原表。".to_owned();
    if let Some(sites) = hints["sites"].as_object() {
        let mut ids = BTreeSet::new();
        collect_sites(&hints["common"], &mut ids);
        for field in common {
            if let Some(cells) = field.as_array() {
                for cell in cells.iter().skip(4) {
                    collect_sites(&cell["sites"], &mut ids);
                }
            }
        }
        let visible = sites
            .iter()
            .filter(|(id, _)| ids.contains(id.as_str()))
            .map(|(id, card)| (id.clone(), card.clone()))
            .collect::<Map<_, _>>();
        lean.insert(
            "source_hints".into(),
            json!({"common":hints["common"],"sites":visible,
            "legend":"站点：[名称、简介与适用情况、查找方式、保留方式、公开入口]。"}),
        );
        use_tool.push_str(
            " 联网时按站点的适用情况与保留方式查事实和原文，reading_search 用于找评论和文章。",
        );
    }
    lean.insert(
        "worksheet_tool".into(),
        json!({"operation":WORKSHEET_OPERATION,"use":use_tool,
        "arguments":{"rows":[{"row_ref":"r1","template":"…"}]}}),
    );
    let mut result = Value::Object(lean);
    for row in result["rows"].as_array_mut().ok_or(INVALID)? {
        if let Some(evidence) = row["local_evidence"].as_object_mut()
            && let Some(media) = evidence.remove("media")
            && let Some(media) = media.as_object()
            && !media.is_empty()
        {
            evidence.insert(
                "observed_media_kinds".into(),
                json!(media.keys().collect::<Vec<_>>()),
            );
        }
    }
    Ok(result)
}

fn collect_sites<'a>(value: &'a Value, ids: &mut BTreeSet<&'a str>) {
    if let Some(list) = value.as_array() {
        ids.extend(list.iter().filter_map(Value::as_str));
    }
}

/// Strictly the task's positional handles; never accept paths or URLs here.
pub fn task_ref(value: &str) -> bool {
    lower_hex_ref(value, "task:")
}

pub fn lower_hex_ref(value: &str, prefix: &str) -> bool {
    value.strip_prefix(prefix).is_some_and(|suffix| {
        suffix.len() == 64
            && suffix
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}
