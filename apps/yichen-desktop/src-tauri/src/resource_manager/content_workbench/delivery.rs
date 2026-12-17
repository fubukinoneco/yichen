//! Parse the original terminal summary and bind every row to its frozen item.
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use yichen_resource::content_catalogue::{Catalogue, task_ref};
use yichen_resource::content_index::{
    ContentIndexError, ContentIndexStore, ContentIndexView, PendingDelivery, PendingReplacement,
};

use super::settings::WikiAllowlist;
use super::{INVALID, UNAVAILABLE};

pub(super) type Cells = BTreeMap<String, Value>;
const INFO_SOURCES: &str = "infoSources";
const ROW_DELIVERY_PREFIX: &str = "resource-content-row:";
const LEGACY_ROW_DELIVERY_PREFIX: &str = "resource-shell-content-row:";
const MAX_RESULT_SUMMARY_CHARS: usize = 16_384;

#[derive(Deserialize)]
struct GroupTable {
    rows: Vec<RowTable>,
}

#[derive(Deserialize, Serialize)]
pub(super) struct RowTable {
    #[serde(skip_serializing)]
    row_ref: String,
    values: Cells,
    sources: Option<Vec<Cells>>,
}

pub(super) fn row_ref(index: usize) -> String {
    format!("r{}", index + 1)
}

pub(super) fn size_possible(count: usize) -> bool {
    let rows: Vec<_> = (0..count)
        .map(|i| serde_json::json!({"row_ref":row_ref(i),"values":{}}))
        .collect();
    serde_json::json!({"rows":rows}).to_string().len() <= MAX_RESULT_SUMMARY_CHARS
}

pub(super) fn parse(raw: &str, count: usize) -> Result<Vec<RowTable>, String> {
    if raw.chars().count() > MAX_RESULT_SUMMARY_CHARS {
        return Err("Terminal summary is over the original report limit. Retain links that do not fit as full text.".into());
    }
    let table: GroupTable = yichen_interconnect::decode_strict_json(
        raw.strip_prefix('\u{feff}').unwrap_or(raw).as_bytes(),
    )
    .map_err(|_| {
        "Return one JSON object with rows, no fences, and no duplicate keys anywhere in the table."
            .to_owned()
    })?;
    if table.rows.len() != count {
        return Err("Return exactly one row for each supplied row_ref.".into());
    }
    let mut by_ref = BTreeMap::new();
    for row in table.rows {
        if row.sources.iter().flatten().any(|source| {
            source
                .get("text")
                .is_some_and(|value| !value.is_string() && !value.is_null())
        }) {
            return Err("sources[].text must be a string, null or omitted.".into());
        }
        if by_ref.insert(row.row_ref.clone(), row).is_some() {
            return Err("A row_ref occurred more than once.".into());
        }
    }
    (0..count)
        .map(|i| {
            by_ref
                .remove(&row_ref(i))
                .ok_or_else(|| "Do not invent or omit a row_ref.".into())
        })
        .collect()
}

impl RowTable {
    fn encode(
        mut self,
        table: &Catalogue,
        task_wiki: &WikiAllowlist,
        current_wiki: &WikiAllowlist,
        web_available: bool,
    ) -> Result<String, &'static str> {
        let archive_allowed = |kind: &str, host: &str| {
            !WikiAllowlist::link_only(table, host)
                && (kind == "official"
                    || (kind == "wiki"
                        && task_wiki.permits_wiki(table, host)
                        && current_wiki.permits_wiki(table, host)))
        };
        if let Some(sources) = &mut self.sources {
            let mut links = Vec::new();
            sources.retain_mut(|source| {
                // The model cannot directly register archive routes or claim a redirect.
                for key in ["snapshot_source", "snapshot_url", "snapshot_cell_kind"] {
                    source.remove(key);
                }
                let text = source
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let raw_link = source_link(source);
                let url = raw_link.and_then(parsed_source_url);
                let host = url.as_ref().and_then(reqwest::Url::host_str);
                let kind = source.get("kind").and_then(Value::as_str);
                let text_links = source_text_links(text);
                if !web_available
                    || text_links.is_some()
                    || declares_partial_text(source)
                    || host.is_none()
                    || host.is_some_and(|host| WikiAllowlist::link_only(table, host))
                {
                    links.extend(
                        raw_link
                            .into_iter()
                            .chain(text_links.into_iter().flatten())
                            .map(str::to_owned),
                    );
                    return false;
                }
                if matches!(kind, Some("wiki" | "official")) {
                    let link = raw_link.expect("URL was validated");
                    let kind = kind.expect("kind matched");
                    let host = host.expect("host was validated");
                    if archive_allowed(kind, host)
                        && let (Some(origin), Some(final_url)) = (
                            normalized_source_url(link, true),
                            normalized_source_url(link, false),
                        )
                        && origin.starts_with("https://")
                        && origin.len() <= 4096
                        && final_url.len() <= 4096
                    {
                        source.insert("snapshot_source".into(), Value::String(origin));
                        source.insert("snapshot_url".into(), Value::String(final_url));
                        return true;
                    }
                    links.push(link.to_owned());
                    return false;
                }
                true
            });
            if !links.is_empty() {
                merge_info_sources(&mut self.values, links);
            }
        }
        if let Some(value) = self.values.get_mut(INFO_SOURCES) {
            normalize_info_sources(value);
            if web_available && let Some(links) = value.as_array() {
                let docs = self.sources.get_or_insert_with(Vec::new);
                let existing = docs
                    .iter()
                    .filter_map(|row| row.get("snapshot_source").and_then(Value::as_str))
                    .map(str::to_owned)
                    .collect::<BTreeSet<_>>();
                for choice in links {
                    let (Some(kind), Some(link)) =
                        (choice["kind"].as_str(), choice["url"].as_str())
                    else {
                        continue;
                    };
                    let Some(url) = parsed_source_url(link) else {
                        continue;
                    };
                    if url.scheme() != "https"
                        || link.len() > 4096
                        || !url
                            .host_str()
                            .is_some_and(|host| archive_allowed(kind, host))
                        || existing.contains(link)
                    {
                        continue;
                    }
                    let Some(final_url) = normalized_source_url(link, false) else {
                        continue;
                    };
                    // A missing document never creates a snapshot. It may
                    // associate an already saved file for this exact URL.
                    docs.push(BTreeMap::from([
                        ("kind".into(), Value::String(kind.to_owned())),
                        ("snapshot_source".into(), Value::String(link.to_owned())),
                        ("snapshot_url".into(), Value::String(final_url)),
                    ]));
                }
            }
        }
        serde_json::to_string(&self).map_err(|_| INVALID)
    }
}

fn declares_partial_text(source: &BTreeMap<String, Value>) -> bool {
    source
        .get("coverage")
        .and_then(Value::as_str)
        .is_some_and(|coverage| {
            matches!(
                coverage.trim().to_ascii_lowercase().as_str(),
                "摘录" | "摘述" | "节选" | "摘要" | "excerpt" | "summary" | "partial"
            )
        })
}

fn source_text_links(text: &str) -> Option<Vec<&str>> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| {
            let line = line
                .strip_prefix("- ")
                .or_else(|| line.strip_prefix("* "))
                .unwrap_or(line);
            let target = if let Some(markdown) = line.strip_prefix('[') {
                let (label, target) = markdown.split_once(']')?;
                if label.contains('[') {
                    return None;
                }
                let target = target.strip_prefix('(')?.strip_suffix(')')?.trim();
                if !target.starts_with('<')
                    && target.chars().try_fold(0usize, |depth, ch| match ch {
                        '(' => Some(depth + 1),
                        ')' => depth.checked_sub(1),
                        _ => Some(depth),
                    }) != Some(0)
                {
                    return None;
                }
                target
            } else {
                line
            };
            let target = target
                .strip_prefix('<')
                .and_then(|s| s.strip_suffix('>'))
                .unwrap_or(target);
            if target.contains(['<', '>']) {
                return None;
            }
            parsed_source_url(target).map(|_| target)
        })
        .collect()
}

fn source_link(source: &BTreeMap<String, Value>) -> Option<&str> {
    let link = source.get("url")?.as_str()?.trim();
    parsed_source_url(link).map(|_| link)
}

fn parsed_source_url(link: &str) -> Option<reqwest::Url> {
    let (_, location) = link.split_once("://")?;
    let authority = location.split(['/', '?', '#']).next()?;
    // Do not accept WHATWG URL repairs for missing authority, spaces, or
    // backslashes when preserving the original link, nor promote credentials.
    if authority.is_empty()
        || authority.contains('@')
        || link
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '\\')
    {
        return None;
    }
    let parsed = reqwest::Url::parse(link).ok()?;
    (matches!(parsed.scheme(), "http" | "https") && parsed.has_host()).then_some(parsed)
}

fn normalized_source_url(text: &str, keep_fragment: bool) -> Option<String> {
    let mut url = parsed_source_url(text.trim())?;
    if !keep_fragment {
        url.set_fragment(None);
    }
    // Url handles Unicode/IDNA/default ports. Normalize hexadecimal spelling
    // without changing the query, escaped reserved characters or page section.
    let mut canonical = url.to_string().into_bytes();
    for index in 0..canonical.len().saturating_sub(2) {
        if canonical[index] == b'%'
            && canonical[index + 1].is_ascii_hexdigit()
            && canonical[index + 2].is_ascii_hexdigit()
        {
            canonical[index + 1].make_ascii_uppercase();
            canonical[index + 2].make_ascii_uppercase();
        }
    }
    String::from_utf8(canonical).ok()
}

fn normalize_info_sources(value: &mut Value) {
    let mut seen = BTreeSet::new();
    match value {
        Value::String(text) => {
            let normalized = text
                .lines()
                .filter_map(|line| match normalized_source_url(line, true) {
                    Some(url) if seen.insert(url.clone()) => Some(url),
                    Some(_) => None,
                    None => Some(line.to_owned()),
                })
                .collect::<Vec<_>>()
                .join("\n");
            *text = normalized;
        }
        Value::Array(rows) => {
            let mut positions = BTreeMap::<String, usize>::new();
            let mut normalized: Vec<Value> = Vec::with_capacity(rows.len());
            for mut row in std::mem::take(rows) {
                let typed = row.get("url").and_then(Value::as_str);
                let Some(url) = row
                    .as_str()
                    .or(typed)
                    .and_then(|text| normalized_source_url(text, true))
                else {
                    normalized.push(row);
                    continue;
                };
                if typed.is_some() {
                    row["url"] = json!(url);
                } else {
                    row = json!(url);
                }
                if let Some(&index) = positions.get(&url) {
                    if normalized[index].is_string() && row.is_object() {
                        normalized[index] = row;
                    }
                } else {
                    positions.insert(url, normalized.len());
                    normalized.push(row);
                }
            }
            *rows = normalized;
        }
        _ => {}
    }
}

fn merge_info_sources(values: &mut BTreeMap<String, Value>, links: Vec<String>) {
    fn key(link: &str) -> String {
        let link = link.trim();
        normalized_source_url(link, true).unwrap_or_else(|| link.to_owned())
    }

    let cell = values.entry(INFO_SOURCES.to_owned()).or_default();
    let known: BTreeSet<_> = match cell {
        Value::String(text) => text.lines().map(key).collect(),
        Value::Array(list) => list
            .iter()
            .filter_map(|entry| {
                entry
                    .as_str()
                    .or_else(|| entry.get("url").and_then(Value::as_str))
            })
            .map(key)
            .collect(),
        _ => BTreeSet::new(),
    };
    let mut added = BTreeSet::new();
    let missing: Vec<_> = links
        .into_iter()
        .filter(|link| {
            let link = key(link);
            !known.contains(&link) && added.insert(link)
        })
        .collect();
    if missing.is_empty() {
        return;
    }
    match cell {
        Value::Null => *cell = Value::String(missing.join("\n")),
        Value::String(text) => {
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(&missing.join("\n"));
        }
        Value::Array(list) => list.extend(missing.into_iter().map(Value::String)),
        other => {
            // Preserve even an unexpected value instead of overwriting it.
            let previous = std::mem::take(other);
            *other = Value::Array(
                std::iter::once(previous)
                    .chain(missing.into_iter().map(Value::String))
                    .collect(),
            );
        }
    }
}

fn row_delivery_ref_with(prefix: &str, execution: &str, item: &str) -> String {
    format!("{prefix}{execution}:{:x}", Sha256::digest(item.as_bytes()))
}

fn row_delivery_ref(execution: &str, item: &str) -> String {
    row_delivery_ref_with(ROW_DELIVERY_PREFIX, execution, item)
}

/// Recover an interrupted journal write only when the whole frozen roster
/// already points to its original, exact delivery. Never repair a subset.
pub(super) fn received_rows(
    views: &BTreeMap<String, ContentIndexView>,
    items: &[String],
    execution: &str,
) -> Result<bool, &'static str> {
    let count = items
        .iter()
        .filter(|item| {
            views
                .get(*item)
                .and_then(|view| view.candidate.as_ref())
                .is_some_and(|row| {
                    !row.stale && row.execution_ref == row_delivery_ref(execution, item)
                })
        })
        .count();
    if count == 0 {
        return Ok(false);
    }
    if count != items.len() {
        return Err("resource.content_index.delivery_unconfirmed");
    }
    Ok(true)
}

fn public_ref<'a>(item: &str, reference: &'a str) -> Result<&'a str, &'static str> {
    let Some((prefix, private)) = [ROW_DELIVERY_PREFIX, LEGACY_ROW_DELIVERY_PREFIX]
        .iter()
        .find_map(|prefix| reference.strip_prefix(prefix).map(|value| (*prefix, value)))
    else {
        return Ok(reference);
    };
    let (execution, _) = private.rsplit_once(':').ok_or(UNAVAILABLE)?;
    if !task_ref(execution) || reference != row_delivery_ref_with(prefix, execution, item) {
        return Err(UNAVAILABLE);
    }
    Ok(execution)
}

pub(super) fn public_view(
    item: &str,
    mut view: ContentIndexView,
) -> Result<ContentIndexView, &'static str> {
    if let Some(candidate) = &mut view.candidate {
        candidate.execution_ref = public_ref(item, &candidate.execution_ref)?.to_owned();
    }
    Ok(view)
}

pub(super) fn original_candidate<'a>(
    item: &str,
    view: &'a ContentIndexView,
    execution: &str,
) -> Result<&'a str, &'static str> {
    let candidate = view
        .candidate
        .as_ref()
        .ok_or(ContentIndexError::CandidateChanged.code())?;
    if task_ref(execution) && public_ref(item, &candidate.execution_ref)? == execution {
        Ok(&candidate.execution_ref)
    } else {
        Err(ContentIndexError::CandidateChanged.code())
    }
}

pub(super) fn require_classification(
    table: &Catalogue,
    view: &ContentIndexView,
    edits: Option<&Cells>,
) -> Result<(), &'static str> {
    let definition = table.definition();
    let key = definition["fields"]
        .as_array()
        .and_then(|fields| {
            fields
                .iter()
                .find(|field| field["template"] == "*" && field["summary"] == "template")
        })
        .and_then(|row| row["id"].as_str())
        .ok_or(UNAVAILABLE)?;
    let template = edits
        .and_then(|cells| cells.get(key))
        .or_else(|| view.candidate.as_ref()?.values.get(key))
        .or_else(|| view.values.get(key))
        .and_then(Value::as_str);
    if template.is_some_and(|id| {
        !matches!(id, "" | "other" | "暂无")
            && definition["templates"]
                .as_array()
                .is_some_and(|rows| rows.iter().any(|row| row["id"] == id))
    }) {
        Ok(())
    } else {
        Err("resource.content_index.classification_required")
    }
}

pub(super) struct TargetDelivery<'a> {
    pub(super) store: &'a ContentIndexStore,
    pub(super) path: &'a Path,
    pub(super) resource: u64,
    pub(super) revision: u64,
    pub(super) execution: &'a str,
    pub(super) items: &'a [String],
    pub(super) review_refs: &'a BTreeMap<String, String>,
    pub(super) task_wiki: &'a WikiAllowlist,
    pub(super) web_available: bool,
}
impl TargetDelivery<'_> {
    pub(super) fn persist(
        self,
        rows: Vec<RowTable>,
        table: &Catalogue,
        current_wiki: &WikiAllowlist,
    ) -> Result<Vec<String>, &'static str> {
        let deliveries = self
            .items
            .iter()
            .zip(rows)
            .map(|(item, row)| {
                Ok((
                    item,
                    row_delivery_ref(self.execution, item),
                    row.encode(table, self.task_wiki, current_wiki, self.web_available)?,
                ))
            })
            .collect::<Result<Vec<_>, &'static str>>()?;
        if !self.review_refs.is_empty() {
            let views = self
                .store
                .load_package(self.path, self.resource)
                .map_err(ContentIndexError::code)?;
            let replacement = deliveries
                .iter()
                .map(|(item, reference, raw)| {
                    let view = views
                        .get(*item)
                        .ok_or(ContentIndexError::ItemUnavailable.code())?;
                    Ok(PendingReplacement {
                        item_id: item,
                        execution_ref: reference,
                        raw,
                        previous_execution_ref: original_candidate(
                            item,
                            view,
                            &self.review_refs[*item],
                        )?,
                    })
                })
                .collect::<Result<Vec<_>, &'static str>>()?;
            self.store
                .replace_pending_group(self.path, self.resource, self.revision, &replacement)
        } else {
            let rows = deliveries
                .iter()
                .map(|(item, reference, raw)| PendingDelivery {
                    item_id: item,
                    execution_ref: reference,
                    raw,
                })
                .collect::<Vec<_>>();
            self.store
                .receive_group(self.path, self.resource, self.revision, &rows)
        }
        .map_err(ContentIndexError::code)?;
        let views = self
            .store
            .load_package(self.path, self.resource)
            .map_err(|_| "resource.content_index.delivery_unconfirmed")?;
        if deliveries.iter().any(|(item, reference, _)| {
            views
                .get(*item)
                .and_then(|view| view.candidate.as_ref())
                .is_none_or(|row| row.stale || row.execution_ref != *reference)
        }) {
            return Err("resource.content_index.delivery_unconfirmed");
        }
        Ok(self.items.to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resource_manager::content_workbench::settings::IndexSettings;
    use yichen_resource::content_catalogue::catalogue;

    #[test]
    fn report_reorders_by_exact_row_identity_before_a_write() {
        let rows = parse(r#"{"rows":[{"row_ref":"r2","values":{"title":"B"}},{"row_ref":"r1","values":{"title":"A"}}]}"#, 2).unwrap();
        assert_eq!(rows[0].values["title"], "A");
        assert_eq!(rows[1].values["title"], "B");
        assert!(
            parse(
                r#"{"rows":[{"row_ref":"r2","values":{}},{"row_ref":"r2","values":{}}]}"#,
                2
            )
            .is_err()
        );
        assert!(
            parse(
                r#"{"rows":[{"row_ref":"r1","values":{},"sources":[{"text":[]}]}]}"#,
                1
            )
            .is_err()
        );
        assert!(
            parse(
                r#"{"rows":[{"row_ref":"r1","values":{"title":"A","title":"B"}}]}"#,
                1
            )
            .is_err()
        );
    }

    #[test]
    fn receipt_recovery_requires_the_whole_exact_pending_roster() {
        use yichen_resource::content_index::ContentIndexCandidate;
        let original = format!("task:{}", "a".repeat(64));
        let other = format!("task:{}", "b".repeat(64));
        let item_ids = vec!["a".to_owned(), "b".to_owned()];
        let view = |item: &str, execution: &str| ContentIndexView {
            values: Cells::new(),
            references: Vec::new(),
            source_directory: None,
            credential_revision: 1,
            published: false,
            candidate: Some(ContentIndexCandidate {
                execution_ref: row_delivery_ref(execution, item),
                values: Cells::new(),
                references: Vec::new(),
                stale: false,
            }),
        };
        let mut table = BTreeMap::from([
            ("a".to_owned(), view("a", &original)),
            ("b".to_owned(), view("b", &other)),
        ]);
        assert_eq!(
            received_rows(&table, &item_ids, &original),
            Err("resource.content_index.delivery_unconfirmed")
        );
        table.insert("b".to_owned(), view("b", &original));
        assert_eq!(received_rows(&table, &item_ids, &original), Ok(true));
        assert_eq!(received_rows(&table, &item_ids, &other), Ok(false));
    }

    #[test]
    fn saving_material_does_not_turn_links_or_excerpts_into_reading() {
        let table = catalogue().unwrap();
        let directory = tempfile::tempdir().unwrap();
        let prefs = IndexSettings::load(directory.path(), &table).unwrap();
        let raw = r#"{"rows":[{"row_ref":"r1","values":{},"sources":[
            {"kind":"短评","text":"十分用心。","url":"https://example.org/a#review"},
            {"kind":"短评","text":"一小段","coverage":"excerpt","url":"https://example.org/b"},
            {"kind":"official","text":"不能存此站正文。","url":"https://baike.baidu.com/item/123"},
            {"kind":"official","text":"官方正文。","url":"https://example.org/c#part",
             "snapshot_source":"https://example.org/unrelated"}]}]}"#;
        let row = parse(raw, 1).unwrap().remove(0);
        let result = row.encode(&table, &prefs.wiki, &prefs.wiki, true).unwrap();
        let value: Value = serde_json::from_str(&result).unwrap();
        assert_eq!(value["sources"].as_array().unwrap().len(), 2);
        assert_eq!(value["sources"][0]["text"], "十分用心。");
        assert_eq!(
            value["sources"][1]["snapshot_source"],
            "https://example.org/c#part"
        );
        assert_eq!(value["sources"][1]["snapshot_url"], "https://example.org/c");
        let links = value["values"][INFO_SOURCES].as_str().unwrap();
        assert!(links.contains("https://example.org/b"));
        assert!(links.contains("baike.baidu.com"));
    }
}
