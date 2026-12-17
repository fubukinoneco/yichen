use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use yichen_resource::content_catalogue::{Catalogue, RETRIEVAL_REVIEW, catalogue};

use super::{INVALID, UNAVAILABLE};

pub(super) const MAX_TEXT_BYTES: usize = 8 * 1024;
const MAX_SETTINGS_BYTES: usize = 4 * 1024 * 1024;
const MAX_REVISION: u64 = 9_007_199_254_740_991;
const MAX_WIKI_SITES: usize = 16;
const PREFERENCE: &str = "information-preference.json";
const WIKI: &str = "wiki-allowlist.json";
const EXTRAS: &str = "information-extra-prompts.json";
const FINAL_REVIEW: &str = "交表前复查一次：把已找到且与本项已知信息不矛盾的遗漏填回本行；有用但尚缺的线索可用本任务获准的检索补查。没有可靠线索就留空或注明未知，不为填齐而继续追查。";
const SOURCES: &str = "百科及索引：把本行采用的公开来源放入 values.infoSources 数组，普通链接写字符串。已确认的作品或产品官网用 {\"kind\":\"official\",\"url\":\"…\"}。搜到不是读到；读不到原文只留链接，不能写成已存的快照、评论或文章。wiki_link_only_domains 只从搜索结果保存词条链接，不打开正文、不填 sources。";
const WIKI_DISCOVERY: &str = "百科补充：与编目和评价资料分开。用通行名或原语名加「百科」「维基」或 site:域名，按 wiki_site_rules 选择对应词条。把词条网址在本行 values.infoSources 写为 {\"kind\":\"wiki\",\"url\":\"…\"}。仅有上位词条时可以收明确相关的词条。";
const SNAPSHOTS: &str = "百科或官网若本任务的网页工具确实给到可完整保存的轻量文本，可另在该行 sources 提供 kind=wiki 或 official、url=对应原链、text=实际读到的文本。标为摘要、节选、截图、只给链接或读页不完整时不当快照；长文放不下时保留原链接，不截断正文来填满。";
const EXTRAS_HINT: &str = "【用户对本次信息索引的特殊要求】按完整任务落实 user_index_supplements。先应用 package 的包级补充，再应用 rows 中对应 row_ref 的项级补充；不串到其他行，不更改原行号、工具权限、证据和交付规则。";

#[derive(Default, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Preference {
    pub(super) revision: u64,
    pub(super) text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WikiSite {
    name: String,
    domain: String,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WikiAllowlist {
    revision: u64,
    sites: Vec<WikiSite>,
}

pub(super) struct IndexSettings {
    pub(super) preference: Preference,
    pub(super) wiki: WikiAllowlist,
}

fn valid_text(text: &str) -> bool {
    text.len() <= MAX_TEXT_BYTES
        && !text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
}

fn link_like(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x0400 != 0
    }
    #[cfg(not(windows))]
    metadata.file_type().is_symlink()
}

pub(super) fn verify_root(root: &Path) -> Result<(), &'static str> {
    match fs::symlink_metadata(root) {
        Ok(metadata) if metadata.is_dir() && !link_like(&metadata) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        _ => Err(UNAVAILABLE),
    }
}

pub(super) fn load<T: DeserializeOwned>(
    root: &Path,
    filename: &str,
) -> Result<Option<T>, &'static str> {
    verify_root(root)?;
    let path = root.join(filename);
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.is_file() && !link_like(&metadata) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        _ => return Err(UNAVAILABLE),
    }
    let mut data = Vec::new();
    File::open(&path)
        .map_err(|_| UNAVAILABLE)?
        .take((MAX_SETTINGS_BYTES + 1) as u64)
        .read_to_end(&mut data)
        .map_err(|_| UNAVAILABLE)?;
    if data.len() > MAX_SETTINGS_BYTES {
        return Err(UNAVAILABLE);
    }
    serde_json::from_slice(&data)
        .map(Some)
        .map_err(|_| UNAVAILABLE)
}

pub(super) fn save<T: Serialize + ?Sized>(
    root: &Path,
    filename: &str,
    value: &T,
) -> Result<(), &'static str> {
    verify_root(root)?;
    let data = serde_json::to_vec(value).map_err(|_| UNAVAILABLE)?;
    if data.len() > MAX_SETTINGS_BYTES {
        return Err(UNAVAILABLE);
    }
    fs::create_dir_all(root).map_err(|_| UNAVAILABLE)?;
    verify_root(root)?;
    let mut file = tempfile::NamedTempFile::new_in(root).map_err(|_| UNAVAILABLE)?;
    file.write_all(&data).map_err(|_| UNAVAILABLE)?;
    file.as_file().sync_all().map_err(|_| UNAVAILABLE)?;
    file.persist(root.join(filename)).map_err(|_| UNAVAILABLE)?;
    Ok(())
}

fn revision(expected: u64, current: u64) -> Result<u64, &'static str> {
    if expected != current {
        return Err("resource.content_index.settings_changed");
    }
    if current >= MAX_REVISION {
        return Err(INVALID);
    }
    Ok(current + 1)
}

fn site_domain(value: &str) -> Option<String> {
    let value = value.trim().trim_end_matches('.');
    if value.len() > 253 || value.contains(['/', '\\', ':', '@', '?', '#', '%']) {
        return None;
    }
    let host = reqwest::Url::parse(&format!("https://{value}/")).ok()?;
    let domain = host.domain()?;
    let labels: Vec<_> = domain.split('.').collect();
    (labels.len() >= 2
        && domain.len() <= 253
        && labels.iter().all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-')
        }))
    .then(|| domain.to_owned())
}

fn default_sites(table: &Catalogue) -> Result<Vec<WikiSite>, &'static str> {
    let sites = table
        .wiki_sites()
        .iter()
        .map(|row| {
            Ok(WikiSite {
                name: row["label"].as_str().ok_or(UNAVAILABLE)?.to_owned(),
                domain: row["wikiDomain"].as_str().ok_or(UNAVAILABLE)?.to_owned(),
            })
        })
        .collect::<Result<Vec<_>, &'static str>>()?;
    normalize_sites(sites)
}

fn normalize_sites(rows: Vec<WikiSite>) -> Result<Vec<WikiSite>, &'static str> {
    if rows.len() > MAX_WIKI_SITES {
        return Err(INVALID);
    }
    let mut seen = BTreeSet::new();
    rows.into_iter()
        .map(|row| {
            let name = row.name.trim().to_owned();
            let domain = site_domain(&row.domain).ok_or(INVALID)?;
            if name.is_empty()
                || name.chars().count() > 64
                || name.chars().any(char::is_control)
                || !seen.insert(domain.clone())
            {
                return Err(INVALID);
            }
            Ok(WikiSite { name, domain })
        })
        .collect()
}

fn domain_matches(host: &str, domain: &str) -> bool {
    let host = host.trim_end_matches('.');
    host == domain
        || host
            .strip_suffix(domain)
            .is_some_and(|part| part.ends_with('.'))
}

fn archive_domains(spec: &Value) -> impl Iterator<Item = &str> {
    spec["wikiDomain"].as_str().into_iter().chain(
        spec["archiveDomains"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str),
    )
}

fn wiki_domain_allowed(table: &Catalogue, sites: &[WikiSite], host: &str) -> bool {
    sites.iter().any(|site| {
        domain_matches(host, &site.domain)
            || table.wiki_sites().iter().any(|spec| {
                archive_domains(spec).any(|domain| domain_matches(&site.domain, domain))
                    && archive_domains(spec).any(|domain| domain_matches(host, domain))
            })
    })
}

impl WikiAllowlist {
    pub(super) fn permits_wiki(&self, table: &Catalogue, host: &str) -> bool {
        wiki_domain_allowed(table, &self.sites, host)
    }

    pub(super) fn link_only(table: &Catalogue, host: &str) -> bool {
        table
            .wiki_sites()
            .iter()
            .filter(|spec| spec["archiveMode"] == "link_only")
            .flat_map(archive_domains)
            .any(|domain| domain_matches(host, domain))
    }

    fn rules(&self, table: &Catalogue) -> Vec<Value> {
        self.sites.iter().map(|site| {
            if let Some(spec) = table.wiki_sites().iter().find(|spec| {
                archive_domains(spec).any(|domain| domain_matches(&site.domain, domain))
            }) {
                return json!({"name":site.name,"domain":site.domain,"meaning":spec["meaning"],
                    "when":spec["when"],"search":spec["search"],"keep":spec["keep"],
                    "address":spec["address"],"archive_mode":spec["archiveMode"]});
            }
            json!({"name":site.name,"domain":site.domain,"meaning":"自定义百科","when":"有具体相关词条时。",
                "search":"用名称或别名及 site:域名找词条。","keep":"实际读到完整的轻量文本才存快照，否则留链接。",
                "address":format!("https://{}/", site.domain),"archive_mode":"snapshot"})
        }).collect()
    }
}

impl IndexSettings {
    pub(super) fn load(root: &Path, table: &Catalogue) -> Result<Self, &'static str> {
        let preference: Preference = load(root, PREFERENCE)?.unwrap_or_default();
        if preference.revision > MAX_REVISION || !valid_text(&preference.text) {
            return Err(UNAVAILABLE);
        }
        let mut wiki: WikiAllowlist = load(root, WIKI)?.unwrap_or(WikiAllowlist {
            revision: 0,
            sites: default_sites(table)?,
        });
        if wiki.revision > MAX_REVISION {
            return Err(UNAVAILABLE);
        }
        wiki.sites = normalize_sites(wiki.sites)?;
        Ok(Self { preference, wiki })
    }

    pub(super) fn save_preference(
        &mut self,
        root: &Path,
        expected: u64,
        text: String,
    ) -> Result<(), &'static str> {
        let revision = revision(expected, self.preference.revision)?;
        if !valid_text(&text) {
            return Err(INVALID);
        }
        if text != self.preference.text {
            let updated = Preference { revision, text };
            save(root, PREFERENCE, &updated)?;
            self.preference = updated;
        }
        Ok(())
    }

    pub(super) fn save_wiki(
        &mut self,
        root: &Path,
        expected: u64,
        sites: Vec<WikiSite>,
    ) -> Result<(), &'static str> {
        let revision = revision(expected, self.wiki.revision)?;
        let sites = normalize_sites(sites)?;
        if sites != self.wiki.sites {
            let updated = WikiAllowlist { revision, sites };
            save(root, WIKI, &updated)?;
            self.wiki = updated;
        }
        Ok(())
    }

    pub(super) fn material(&self, table: &Catalogue, web: bool) -> Value {
        let mut goal = table.workflow.clone();
        if !self.preference.text.trim().is_empty() {
            goal.push_str("\n\n索引偏好（不改变交付、证据与验收规则）：");
            goal.push_str(self.preference.text.trim());
        }
        let mut material = json!({});
        if web {
            goal.push_str("\n\n");
            goal.push_str(SOURCES);
            goal.push_str("\n");
            goal.push_str(SNAPSHOTS);
            if !self.wiki.sites.is_empty() {
                goal.push_str("\n\n");
                goal.push_str(WIKI_DISCOVERY);
                material["wiki_allowlist"] = json!(self.wiki);
                material["wiki_site_rules"] = json!(self.wiki.rules(table));
            }
            material["wiki_link_only_domains"] = json!(
                table
                    .wiki_sites()
                    .iter()
                    .filter(|spec| spec["archiveMode"] == "link_only")
                    .flat_map(archive_domains)
                    .collect::<Vec<_>>()
            );
            material["observation_date"] = json!(chrono::Local::now().date_naive().to_string());
        }
        material["goal"] = json!(format!("{goal}\n\n{FINAL_REVIEW}"));
        material
    }

    pub(super) fn snapshot(
        &self,
        table: &Catalogue,
        web: bool,
        structure: Value,
    ) -> Result<Value, &'static str> {
        let mut wiki = serde_json::to_value(&self.wiki).map_err(|_| UNAVAILABLE)?;
        wiki["defaults"] = json!(default_sites(table)?);
        wiki["max_sites"] = json!(MAX_WIKI_SITES);
        let group = prompt(self, table, web);
        // The native owner uses the same row-addressed contract for one or many
        // items. "single" remains a UI preview key, not a second task type.
        Ok(
            json!({"schema":1, "structure":structure, "information_preference":self.preference,
            "wiki_allowlist":wiki, "information":{"grouped":group,"single":group}}),
        )
    }
}

pub(super) fn prompt(settings: &IndexSettings, table: &Catalogue, web: bool) -> Value {
    json!({
        "goal":settings.material(table, web)["goal"],
        "acceptance_contract":{
            "summary":"交回包含当前包所有指定项的一张中文索引表。",
            "criteria":[RETRIEVAL_REVIEW.trim(),
                "终报只放一个 JSON 对象，不加代码围栏；rows 对任务所给的每个 row_ref 恰好交一行，带该 row_ref、可留空的 values 对象、可选的 sources 数组。不要添加其他项。"],
        },
        "return_shape":{"rows":[{"row_ref":"r1","values":{},"sources":[]}]},
        "delivery":format!("按每项 row_ref 对应一行，保留字段键。每行按以下方式填写：{}", table.delivery),
    })
}

fn extra_key(entry: &str, resource: u64, item: Option<&str>) -> String {
    json!([entry, resource, item]).to_string()
}

#[derive(Default)]
pub(super) struct ExtraPrompts(BTreeMap<String, String>);

impl ExtraPrompts {
    pub(super) fn load(root: &Path) -> Result<Self, &'static str> {
        let rows: BTreeMap<String, String> = load(root, EXTRAS)?.unwrap_or_default();
        if rows.values().any(|text| !valid_text(text)) {
            return Err(UNAVAILABLE);
        }
        Ok(Self(rows))
    }

    pub(super) fn get(&self, entry: &str, resource: u64, item: Option<&str>) -> &str {
        self.0
            .get(&extra_key(entry, resource, item))
            .map_or("", String::as_str)
    }

    pub(super) fn put(
        &mut self,
        root: &Path,
        entry: &str,
        resource: u64,
        item: Option<&str>,
        text: String,
        expected: Option<&str>,
    ) -> Result<String, &'static str> {
        if !valid_text(&text) {
            return Err(INVALID);
        }
        let old = self.get(entry, resource, item);
        if expected.is_some_and(|value| value != old) {
            return Err("resource.content_index.settings_changed");
        }
        let text = if text.trim().is_empty() {
            String::new()
        } else {
            text
        };
        if old == text {
            return Ok(text);
        }
        let key = extra_key(entry, resource, item);
        if text.is_empty() {
            self.0.remove(&key);
        } else {
            self.0.insert(key, text.clone());
        }
        save(root, EXTRAS, &self.0)?;
        Ok(text)
    }

    pub(super) fn apply(
        &self,
        goal: &mut String,
        material: &mut Value,
        entry: &str,
        resource: u64,
        items: &[String],
    ) {
        let mut supplements = serde_json::Map::new();
        let package = self.get(entry, resource, None);
        if !package.is_empty() {
            supplements.insert("package".into(), json!(package));
        }
        let rows = items
            .iter()
            .enumerate()
            .filter_map(|(i, item)| {
                let text = self.get(entry, resource, Some(item));
                (!text.is_empty()).then(|| (format!("r{}", i + 1), json!(text)))
            })
            .collect::<serde_json::Map<_, _>>();
        if !rows.is_empty() {
            supplements.insert("rows".into(), json!(rows));
        }
        if !supplements.is_empty() {
            goal.push_str("\n\n");
            goal.push_str(EXTRAS_HINT);
            material["user_index_supplements"] = Value::Object(supplements);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preferences_use_cas_and_extra_prompts_bind_only_the_frozen_items() {
        let root = tempfile::tempdir().unwrap();
        let table = catalogue().unwrap();
        let mut settings = IndexSettings::load(root.path(), &table).unwrap();
        settings
            .save_preference(root.path(), 0, "Prefer original titles.".into())
            .unwrap();
        assert!(
            settings
                .save_preference(root.path(), 0, "Stale".into())
                .is_err()
        );
        let mut extras = ExtraPrompts::load(root.path()).unwrap();
        extras
            .put(root.path(), "e", 5, None, "package".into(), Some(""))
            .unwrap();
        extras
            .put(root.path(), "e", 5, Some("b"), "just b".into(), None)
            .unwrap();
        extras
            .put(root.path(), "e", 5, Some("c"), "unselected".into(), None)
            .unwrap();
        let mut material = json!({});
        let mut goal = "index".to_string();
        extras.apply(
            &mut goal,
            &mut material,
            "e",
            5,
            &["b".to_owned(), "a".to_owned()],
        );
        assert_eq!(
            material["user_index_supplements"],
            json!({"package":"package","rows":{"r1":"just b"}})
        );
        assert!(goal.contains("user_index_supplements"));
        let offline = settings.material(&table, false);
        assert!(
            offline["goal"]
                .as_str()
                .unwrap()
                .contains("Prefer original titles.")
        );
        assert!(offline.get("wiki_site_rules").is_none());
        assert!(settings.wiki.permits_wiki(&table, "zh.kcwiki.cn"));
        assert!(WikiAllowlist::link_only(&table, "baike.baidu.com"));
        assert!(
            !settings
                .wiki
                .permits_wiki(&table, "baike.baidu.com.example.org")
        );
    }
}
