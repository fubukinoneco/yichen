use std::collections::{BTreeMap, HashSet, btree_map::Entry};

use postgres::{GenericClient, Row, Transaction, error::SqlState};
use serde::{Deserialize, Serialize};

use crate::{
    PostgresXingshiFormalStore, XingshiFormalError, XingshiFormalErrorKind,
    canonical::sha256_parts,
    model::validate_identifier,
    store::{content_time_rfc3339, next_content_revision_token},
};

const MAX_PAGE_BYTES: usize = 1024 * 1024;
const READ_CHUNK_BYTES: usize = 12 * 1024;
const MAX_EXTENSION_BYTES: usize = 512 * 1024;
const MAX_FIELD_ITEMS: usize = 64;
const MAX_RELATED: u32 = 8;
const CHANGE_LOG: &str = "change_log";
const TEMPORARY: &str = "yichen_xingshi.temporary_knowledge_records";
const FORMAL: &str = "yichen_xingshi.formal_knowledge_records";
// Archive the reviewed revision, not the identity. A later revision is live again.
macro_rules! live_temporary_knowledge_sql {
    () => {
        "internalized_revision IS DISTINCT FROM revision"
    };
}
pub(crate) use live_temporary_knowledge_sql;

const TEMP_TITLE: &str = "COALESCE(title,
    NULLIF(LEFT(BTRIM(SPLIT_PART(REPLACE(content, CHR(13), ''), CHR(10), 1)), 160), ''),
    LEFT(BTRIM(content), 160))";

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum KnowledgeScope {
    Temporary,
    Pending,
    Formal,
}

impl KnowledgeScope {
    fn table(self) -> &'static str {
        match self {
            Self::Temporary | Self::Pending => TEMPORARY,
            Self::Formal => FORMAL,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Temporary | Self::Pending => TEMP_TITLE,
            Self::Formal => "title",
        }
    }

    fn pending(self) -> &'static str {
        match self {
            Self::Temporary | Self::Pending => live_temporary_knowledge_sql!(),
            Self::Formal => "FALSE",
        }
    }

    fn visible(self) -> &'static str {
        match self {
            Self::Temporary | Self::Pending => live_temporary_knowledge_sql!(),
            Self::Formal => "TRUE",
        }
    }

    fn projection(self, include_content: bool, include_extensions: bool) -> String {
        let content = if include_content {
            "content"
        } else {
            "NULL::text"
        };
        let extensions = if include_extensions {
            "custom_fields_json::text, field_schema_snapshot_json::text"
        } else {
            "NULL::text AS custom_fields_json, NULL::text AS field_schema_snapshot_json"
        };
        let (title, pending) = (self.title(), self.pending());
        format!(
            "workspace_id, knowledge_id AS id, {title} AS title, {content} AS content,
             COALESCE(tags_json, '[]'::jsonb)::text AS tags_json, revision, {pending} AS pending,
             updated_at_unix_ms, {extensions}"
        )
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KnowledgeListRequest {
    pub scope: KnowledgeScope,
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default = "default_page_limit")]
    pub limit: u32,
    #[serde(default)]
    pub offset: u32,
}

fn default_page_limit() -> u32 {
    20
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KnowledgeReadRequest {
    pub scope: KnowledgeScope,
    pub id: String,
    #[serde(default)]
    pub revision: Option<i64>,
    #[serde(default)]
    pub byte_offset: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KnowledgeRevision {
    pub id: String,
    pub revision: i64,
}

pub type KnowledgeCustomFields = BTreeMap<String, Vec<String>>;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum KnowledgeFieldKind {
    Text,
    Tags,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct KnowledgeFieldSchema {
    pub key: String,
    pub label: String,
    pub description: String,
    pub kind: KnowledgeFieldKind,
    #[serde(default)]
    pub count: Option<u32>,
}

impl KnowledgeFieldSchema {
    fn is_managed_change_log(&self) -> bool {
        self.key == CHANGE_LOG && self.kind == KnowledgeFieldKind::Text && self.count.is_none()
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KnowledgeEntry {
    pub title: String,
    pub content: String,
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    #[serde(default)]
    pub custom_fields: Option<KnowledgeCustomFields>,
    #[serde(default)]
    pub field_schema_snapshot: Option<Vec<KnowledgeFieldSchema>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KnowledgeWriteRequest {
    pub scope: KnowledgeScope,
    pub title: String,
    pub content: String,
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    #[serde(default)]
    pub custom_fields: Option<KnowledgeCustomFields>,
    #[serde(default)]
    pub field_schema_snapshot: Option<Vec<KnowledgeFieldSchema>>,
    #[serde(default)]
    pub related_limit: Option<u32>,
    pub target: Option<KnowledgeRevision>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KnowledgeInternalizeRequest {
    pub sources: Vec<KnowledgeRevision>,
    pub target: Option<KnowledgeRevision>,
    pub entry: Option<KnowledgeEntry>,
    #[serde(default)]
    pub related_limit: Option<u32>,
}

#[derive(Debug, Serialize)]
pub struct KnowledgeRecord {
    pub id: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    pub tags: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom_fields: Option<KnowledgeCustomFields>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field_schema_snapshot: Option<Vec<KnowledgeFieldSchema>>,
    pub revision: i64,
    pub pending: bool,
    #[serde(skip)]
    updated_at_unix_ms: i64,
}

impl KnowledgeRecord {
    fn take_extensions(&mut self) -> KnowledgeExtensions {
        KnowledgeExtensions {
            values: self.custom_fields.take().unwrap_or_default(),
            schema: self.field_schema_snapshot.take().unwrap_or_default(),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct KnowledgePage {
    pub records: Vec<KnowledgeRecord>,
    pub next_offset: Option<u32>,
    pub total: u64,
}

#[derive(Debug, Serialize)]
pub struct KnowledgeReadResult {
    #[serde(flatten)]
    pub record: KnowledgeRecord,
    pub byte_offset: usize,
    pub next_offset: Option<usize>,
    pub total_bytes: usize,
}

#[derive(Debug, Serialize)]
pub struct RelatedKnowledgeRecord {
    #[serde(flatten)]
    record: KnowledgeRecord,
    title_match: bool,
    shared_tags: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct KnowledgeWriteResult {
    pub disposition: &'static str,
    pub record: KnowledgeRecord,
    pub related: Vec<RelatedKnowledgeRecord>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub internalized: Vec<KnowledgeRevision>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct KnowledgeExtensions {
    values: KnowledgeCustomFields,
    schema: Vec<KnowledgeFieldSchema>,
}

impl KnowledgeExtensions {
    fn inherit(&mut self, source: Self) {
        for (key, incoming) in source.values {
            match self.values.entry(key) {
                Entry::Vacant(field) => {
                    field.insert(incoming);
                }
                Entry::Occupied(mut field) => merge_values(field.get_mut(), incoming),
            }
        }
        // Do not lose the audit shape when an older ordinary same-key field is merged with managed history.
        if let Some(existing) = self.schema.iter_mut().find(|field| field.key == CHANGE_LOG) {
            if let Some(managed) = source
                .schema
                .iter()
                .find(|field| field.is_managed_change_log())
            {
                if !existing.is_managed_change_log() {
                    *existing = managed.clone();
                }
            }
        }
        let mut keys: HashSet<_> = self.schema.iter().map(|field| field.key.clone()).collect();
        self.schema.extend(
            source
                .schema
                .into_iter()
                .filter(|field| keys.insert(field.key.clone())),
        );
    }

    fn apply(&mut self, entry: &mut KnowledgeEntry) -> Option<(Vec<String>, KnowledgeFieldSchema)> {
        let mut values = entry.custom_fields.take().unwrap_or_default();
        let mut schema = entry.field_schema_snapshot.take().unwrap_or_default();
        let index = schema.iter().position(|field| field.key == CHANGE_LOG);
        let managed = index.is_some_and(|i| schema[i].is_managed_change_log());
        let mut change = None;
        if managed
            || self
                .schema
                .iter()
                .any(KnowledgeFieldSchema::is_managed_change_log)
        {
            let field = index.map(|i| schema.remove(i));
            if let Some(reasons) = values
                .remove(CHANGE_LOG)
                .filter(|values| !values.is_empty())
            {
                if let Some(field) = field.filter(KnowledgeFieldSchema::is_managed_change_log) {
                    change = Some((reasons, field));
                } else {
                    merge_values(
                        self.values.entry(CHANGE_LOG.to_owned()).or_default(),
                        reasons,
                    );
                }
            }
        }
        self.values.extend(values);
        for field in schema {
            self.set_schema(field);
        }
        change
    }

    fn set_schema(&mut self, field: KnowledgeFieldSchema) {
        if let Some(existing) = self.schema.iter_mut().find(|item| item.key == field.key) {
            *existing = field;
        } else {
            self.schema.push(field);
        }
    }

    fn same_except_change_log(&self, other: &Self) -> bool {
        self.values
            .iter()
            .filter(|(key, _)| *key != CHANGE_LOG)
            .eq(other.values.iter().filter(|(key, _)| *key != CHANGE_LOG))
            && self
                .schema
                .iter()
                .filter(|field| field.key != CHANGE_LOG)
                .eq(other.schema.iter().filter(|field| field.key != CHANGE_LOG))
    }

    fn encoded(&self) -> Result<(String, String), XingshiFormalError> {
        let values = serde_json::to_string(&self.values).map_err(|_| integrity())?;
        let schema = serde_json::to_string(&self.schema).map_err(|_| integrity())?;
        if values.len() + schema.len() > MAX_EXTENSION_BYTES {
            return Err(invalid());
        }
        Ok((values, schema))
    }
}

fn merge_values(values: &mut Vec<String>, incoming: Vec<String>) {
    let mut unique: HashSet<_> = values.iter().cloned().collect();
    values.extend(
        incoming
            .into_iter()
            .filter(|value| unique.insert(value.clone())),
    );
}

impl PostgresXingshiFormalStore {
    pub fn list_knowledge(
        &self,
        workspace: &str,
        request: &KnowledgeListRequest,
        include_content: bool,
    ) -> Result<KnowledgePage, XingshiFormalError> {
        validate_identifier(workspace).map_err(|_| invalid())?;
        let limit = request.limit.clamp(1, 50);
        let query = request
            .query
            .as_deref()
            .map(str::trim)
            .filter(|term| !term.is_empty());
        if query.is_some_and(|term| term.contains('\0')) {
            return Err(invalid());
        }
        let scope = request.scope;
        let table = scope.table();
        let (title, visible) = (scope.title(), scope.visible());
        let projection = scope.projection(include_content, include_content);
        let sql = format!(
            "WITH matched AS (
                SELECT knowledge_id, updated_at_unix_ms FROM {table}
                WHERE workspace_id=$1 AND ({visible})
                  AND ($2::text IS NULL
                       OR strpos(lower({title}), lower($2)) > 0
                       OR strpos(lower(content), lower($2)) > 0
                       OR strpos(lower(knowledge_id), lower($2)) > 0
                       OR EXISTS (SELECT 1 FROM jsonb_array_elements_text(tags_json) AS tag(value)
                                  WHERE strpos(lower(value), lower($2)) > 0)
                       OR EXISTS (SELECT 1 FROM jsonb_each(custom_fields_json) AS field(key, items)
                          CROSS JOIN LATERAL jsonb_array_elements_text(field.items) AS item(value)
                          WHERE strpos(lower(item.value), lower($2)) > 0))
             ), page AS (
                SELECT knowledge_id FROM matched
                ORDER BY updated_at_unix_ms DESC, knowledge_id ASC LIMIT $3 OFFSET $4
             )
             SELECT knowledge.*, totals.total FROM (SELECT count(*) AS total FROM matched) totals
             LEFT JOIN page ON TRUE
             LEFT JOIN (SELECT {projection} FROM {table} WHERE workspace_id=$1) knowledge
               ON knowledge.id=page.knowledge_id
             ORDER BY knowledge.updated_at_unix_ms DESC, knowledge.id ASC"
        );
        let rows = self
            .client_for_read()?
            .query(
                &sql,
                &[
                    &workspace,
                    &query,
                    &i64::from(limit + 1),
                    &i64::from(request.offset),
                ],
            )
            .map_err(database)?;
        let total = rows.first().ok_or_else(integrity)?.get::<_, i64>("total");
        let mut records = Vec::new();
        let mut bytes = 0;
        let mut next_offset = None;
        for row in rows {
            if row.get::<_, Option<&str>>("id").is_none() {
                break;
            }
            let record = row_to_record(&row)?;
            bytes += serde_json::to_vec(&record).map_err(|_| integrity())?.len();
            if records.len() == limit as usize || (!records.is_empty() && bytes > MAX_PAGE_BYTES) {
                next_offset = request.offset.checked_add(records.len() as u32);
                break;
            }
            records.push(record);
        }
        Ok(KnowledgePage {
            records,
            next_offset,
            total: u64::try_from(total).map_err(|_| integrity())?,
        })
    }

    pub fn read_knowledge(
        &self,
        workspace: &str,
        request: &KnowledgeReadRequest,
    ) -> Result<KnowledgeReadResult, XingshiFormalError> {
        validate_identifier(workspace).map_err(|_| invalid())?;
        validate_identifier(&request.id).map_err(|_| invalid())?;
        let mut record = read_record(
            &mut *self.client_for_read()?,
            workspace,
            request.scope,
            &request.id,
            false,
        )?;
        if request
            .revision
            .is_some_and(|revision| revision != record.revision)
        {
            return Err(conflict());
        }
        let content = record.content.take().ok_or_else(integrity)?;
        let total_bytes = content.len();
        let start = request.byte_offset;
        if !content.is_char_boundary(start) {
            return Err(invalid());
        }
        let mut end = start.saturating_add(READ_CHUNK_BYTES).min(total_bytes);
        while !content.is_char_boundary(end) {
            end -= 1;
        }
        record.content = Some(content[start..end].to_owned());
        Ok(KnowledgeReadResult {
            record,
            byte_offset: start,
            next_offset: (end < total_bytes).then_some(end),
            total_bytes,
        })
    }

    pub fn write_knowledge(
        &self,
        workspace: &str,
        mutation_id: &str,
        now_unix_ms: u64,
        request: KnowledgeWriteRequest,
    ) -> Result<KnowledgeWriteResult, XingshiFormalError> {
        validate_identifier(workspace).map_err(|_| invalid())?;
        let now = checked_now(now_unix_ms)?;
        let entry = normalized_entry(KnowledgeEntry {
            title: request.title,
            content: request.content,
            tags: request.tags,
            custom_fields: request.custom_fields,
            field_schema_snapshot: request.field_schema_snapshot,
        })?;
        let scope = match request.scope {
            KnowledgeScope::Pending => KnowledgeScope::Temporary,
            scope => scope,
        };
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(database)?;
        let current = request
            .target
            .as_ref()
            .map(|target| locked_target(&mut transaction, workspace, scope, target))
            .transpose()?;
        let (mut record, disposition) = store_entry(
            &mut transaction,
            workspace,
            mutation_id,
            now,
            scope,
            Some(entry),
            current,
            KnowledgeExtensions::default(),
        )?;
        let related = related_entries(
            &mut transaction,
            workspace,
            scope,
            &record,
            request.related_limit,
        )?;
        record.take_extensions();
        transaction.commit().map_err(database)?;
        Ok(KnowledgeWriteResult {
            disposition,
            record,
            related,
            internalized: Vec::new(),
        })
    }

    pub fn internalize_knowledge(
        &self,
        workspace: &str,
        mutation_id: &str,
        now_unix_ms: u64,
        request: KnowledgeInternalizeRequest,
    ) -> Result<KnowledgeWriteResult, XingshiFormalError> {
        validate_identifier(workspace).map_err(|_| invalid())?;
        let now = checked_now(now_unix_ms)?;
        if request.sources.is_empty() || request.sources.len() > 50 {
            return Err(invalid());
        }
        let mut sources = BTreeMap::new();
        for source in request.sources {
            validate_identifier(&source.id).map_err(|_| invalid())?;
            if sources
                .insert(source.id, source.revision)
                .is_some_and(|old| old != source.revision)
            {
                return Err(conflict());
            }
        }
        let entry = request.entry.map(normalized_entry).transpose()?;
        if entry.is_none() && request.target.is_none() {
            return Err(invalid());
        }
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(database)?;
        // Lock exactly the reviewed revisions before touching the formal row.
        let mut internalized = Vec::with_capacity(sources.len());
        let mut inherited = KnowledgeExtensions::default();
        for (id, revision) in sources {
            let mut record = read_record(
                &mut transaction,
                workspace,
                KnowledgeScope::Temporary,
                &id,
                true,
            )?;
            if record.revision != revision || !record.pending {
                return Err(conflict());
            }
            inherited.inherit(record.take_extensions());
            internalized.push(KnowledgeRevision { id, revision });
        }
        let scope = KnowledgeScope::Formal;
        let current = request
            .target
            .as_ref()
            .map(|target| locked_target(&mut transaction, workspace, scope, target))
            .transpose()?;
        let (mut record, disposition) = store_entry(
            &mut transaction,
            workspace,
            mutation_id,
            now,
            scope,
            entry,
            current,
            inherited,
        )?;
        for source in &internalized {
            let changed = transaction.execute(
                "UPDATE yichen_xingshi.temporary_knowledge_records SET internalized_revision=revision
                 WHERE workspace_id=$1 AND knowledge_id=$2 AND revision=$3",
                &[&workspace, &source.id, &source.revision],
            ).map_err(database)?;
            if changed != 1 {
                return Err(conflict());
            }
        }
        let related = related_entries(
            &mut transaction,
            workspace,
            scope,
            &record,
            request.related_limit,
        )?;
        record.take_extensions();
        transaction.commit().map_err(database)?;
        Ok(KnowledgeWriteResult {
            disposition,
            record,
            related,
            internalized,
        })
    }
}

fn checked_now(now: u64) -> Result<i64, XingshiFormalError> {
    i64::try_from(now)
        .ok()
        .filter(|value| *value > 0)
        .ok_or_else(invalid)
}

fn normalized_entry(mut entry: KnowledgeEntry) -> Result<KnowledgeEntry, XingshiFormalError> {
    entry.title = entry.title.trim().to_owned();
    if !valid_text(&entry.title, 2048) || !valid_text(&entry.content, 65_536) {
        return Err(invalid());
    }
    if let Some(tags) = entry.tags.as_mut() {
        let mut seen = HashSet::new();
        *tags = tags
            .iter()
            .map(|tag| tag.trim())
            .filter(|tag| !tag.is_empty() && seen.insert(tag.to_lowercase()))
            .map(str::to_owned)
            .collect();
        if tags.len() > 64 || tags.iter().any(|tag| !valid_text(tag, 256)) {
            return Err(invalid());
        }
    }
    let values = entry.custom_fields.as_ref();
    if values.is_some_and(|fields| {
        fields.iter().any(|(key, items)| {
            !valid_field_key(key)
                || items.len() > MAX_FIELD_ITEMS
                || items
                    .iter()
                    .any(|item| item.len() > 512 || !valid_text(item, 512))
        })
    }) {
        return Err(invalid());
    }
    let mut keys = HashSet::new();
    for field in entry.field_schema_snapshot.iter().flatten() {
        if !values.is_some_and(|values| values.contains_key(&field.key))
            || !keys.insert(&field.key)
            || field.label.len() > 160
            || !valid_text(&field.label, 160)
            || field.description.len() > 1024
            || field.description.contains('\0')
            || field
                .count
                .is_some_and(|count| !(1..=MAX_FIELD_ITEMS as u32).contains(&count))
        {
            return Err(invalid());
        }
    }
    Ok(entry)
}

fn valid_field_key(key: &str) -> bool {
    key.len() <= 64
        && key.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && key
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

fn valid_text(value: &str, max_chars: usize) -> bool {
    !value.trim().is_empty() && !value.contains('\0') && value.chars().count() <= max_chars
}

fn read_record(
    client: &mut impl GenericClient,
    workspace: &str,
    scope: KnowledgeScope,
    id: &str,
    lock: bool,
) -> Result<KnowledgeRecord, XingshiFormalError> {
    let projection = scope.projection(true, true);
    let table = scope.table();
    // Writers must see the locked revision to detect duplicate internalization.
    let visible = if lock { "TRUE" } else { scope.visible() };
    let lock = if lock { "FOR UPDATE" } else { "" };
    let row = client.query_opt(
        &format!("SELECT {projection} FROM {table} WHERE workspace_id=$1 AND knowledge_id=$2 AND ({visible}) {lock}"),
        &[&workspace, &id],
    ).map_err(database)?.ok_or_else(not_found)?;
    row_to_record(&row)
}

fn row_to_record(row: &Row) -> Result<KnowledgeRecord, XingshiFormalError> {
    Ok(KnowledgeRecord {
        id: row.get("id"),
        title: row.get("title"),
        content: row.get("content"),
        tags: serde_json::from_str(row.get::<_, &str>("tags_json")).map_err(|_| integrity())?,
        custom_fields: row
            .get::<_, Option<&str>>("custom_fields_json")
            .map(serde_json::from_str)
            .transpose()
            .map_err(|_| integrity())?,
        field_schema_snapshot: row
            .get::<_, Option<&str>>("field_schema_snapshot_json")
            .map(serde_json::from_str)
            .transpose()
            .map_err(|_| integrity())?,
        revision: row.get("revision"),
        pending: row.get("pending"),
        updated_at_unix_ms: row.get("updated_at_unix_ms"),
    })
}

fn locked_target(
    transaction: &mut Transaction<'_>,
    workspace: &str,
    scope: KnowledgeScope,
    target: &KnowledgeRevision,
) -> Result<KnowledgeRecord, XingshiFormalError> {
    validate_identifier(&target.id).map_err(|_| invalid())?;
    let current = read_record(transaction, workspace, scope, &target.id, true)?;
    if current.revision != target.revision {
        return Err(conflict());
    }
    Ok(current)
}

#[allow(clippy::too_many_arguments)]
fn store_entry(
    transaction: &mut Transaction<'_>,
    workspace: &str,
    mutation_id: &str,
    now: i64,
    scope: KnowledgeScope,
    entry: Option<KnowledgeEntry>,
    mut current: Option<KnowledgeRecord>,
    inherited: KnowledgeExtensions,
) -> Result<(KnowledgeRecord, &'static str), XingshiFormalError> {
    let old_extensions = current
        .as_mut()
        .map(KnowledgeRecord::take_extensions)
        .unwrap_or_default();
    let mut extensions = old_extensions.clone();
    // Reviewed source fields survive aggregation unless explicitly replaced by the new entry.
    extensions.inherit(inherited);
    let (title, content, tags, change) = if let Some(mut entry) = entry {
        let change = extensions.apply(&mut entry);
        (
            entry.title,
            entry.content,
            entry.tags.unwrap_or_else(|| {
                current
                    .as_ref()
                    .map(|record| record.tags.clone())
                    .unwrap_or_default()
            }),
            change,
        )
    } else {
        let record = current.as_ref().ok_or_else(invalid)?;
        (
            record.title.clone(),
            record.content.clone().ok_or_else(integrity)?,
            record.tags.clone(),
            None,
        )
    };
    let same_base = current.as_ref().is_some_and(|record| {
        record.title == title
            && record.content.as_deref() == Some(content.as_str())
            && record.tags == tags
    });
    // Carrying source history into a formal row is not a new edit by itself.
    if let Some((reasons, schema)) =
        change.filter(|_| !same_base || !extensions.same_except_change_log(&old_extensions))
    {
        let timestamp = content_time_rfc3339(u64::try_from(now).map_err(|_| invalid())?)?;
        extensions
            .values
            .entry(CHANGE_LOG.to_owned())
            .or_default()
            .extend(
                reasons
                    .into_iter()
                    .map(|reason| format!("{timestamp} | {}", reason.trim())),
            );
        extensions.set_schema(schema);
    }
    let tags_json = serde_json::to_string(&tags).map_err(|_| integrity())?;
    let (values_json, snapshot_json) = extensions.encoded()?;
    let (id, disposition) = if let Some(mut record) = current {
        if same_base && extensions == old_extensions {
            record.content = None;
            record.custom_fields = Some(extensions.values);
            record.field_schema_snapshot = Some(extensions.schema);
            return Ok((record, "unchanged"));
        }
        let next = next_content_revision_token(now, record.updated_at_unix_ms, record.revision)?;
        let tags_sql = if scope == KnowledgeScope::Formal {
            "$5::text::jsonb"
        } else {
            "NULLIF($5::text::jsonb, '[]'::jsonb)"
        };
        transaction
            .execute(
                &format!(
                    "UPDATE {} SET title=$3, content=$4, tags_json={tags_sql},
                      revision=$6, updated_at_unix_ms=$6, custom_fields_json=$7::text::jsonb,
                      field_schema_snapshot_json=$8::text::jsonb WHERE workspace_id=$1 AND knowledge_id=$2",
                    scope.table()
                ),
                &[
                    &workspace,
                    &record.id,
                    &title,
                    &content,
                    &tags_json,
                    &next,
                    &values_json,
                    &snapshot_json,
                ],
            )
            .map_err(database)?;
        (record.id, "updated")
    } else {
        let digest = sha256_parts(&[scope.table(), workspace, mutation_id]);
        let id = format!(
            "knowledge:{}:{}",
            if scope == KnowledgeScope::Formal {
                "formal"
            } else {
                "temp"
            },
            &digest[..40]
        );
        if scope == KnowledgeScope::Formal {
            transaction.execute(
                "INSERT INTO yichen_xingshi.formal_knowledge_records
                 (workspace_id,knowledge_id,title,content,tags_json,revision,created_at_unix_ms,updated_at_unix_ms,
                  custom_fields_json,field_schema_snapshot_json)
                 VALUES($1,$2,$3,$4,$5::text::jsonb,$6,$6,$6,$7::text::jsonb,$8::text::jsonb)",
                &[&workspace, &id, &title, &content, &tags_json, &now, &values_json, &snapshot_json],
            ).map_err(database)?;
        } else {
            let lease = format!("knowledge:{}", &digest[..40]);
            transaction.execute(
                "INSERT INTO yichen_xingshi.temporary_knowledge_records
                 (workspace_id,knowledge_id,title,content,tags_json,source_refs_json,recorded_at_unix_ms,
                  write_lease_id,revision,created_at_unix_ms,updated_at_unix_ms,custom_fields_json,field_schema_snapshot_json)
                 VALUES($1,$2,$3,$4,NULLIF($5::text::jsonb,'[]'::jsonb),'[]'::jsonb,$6,$7,$6,$6,$6,$8::text::jsonb,$9::text::jsonb)",
                &[&workspace, &id, &title, &content, &tags_json, &now, &lease, &values_json, &snapshot_json],
            ).map_err(database)?;
        }
        (id, "created")
    };
    let mut record = read_record(transaction, workspace, scope, &id, false)?;
    record.content = None;
    Ok((record, disposition))
}

fn related_entries(
    transaction: &mut Transaction<'_>,
    workspace: &str,
    scope: KnowledgeScope,
    written: &KnowledgeRecord,
    limit: Option<u32>,
) -> Result<Vec<RelatedKnowledgeRecord>, XingshiFormalError> {
    let limit = i64::from(limit.unwrap_or(MAX_RELATED).min(MAX_RELATED));
    if limit == 0 {
        return Ok(Vec::new());
    }
    let mut tags = written.tags.clone();
    if let Some(values) = written.custom_fields.as_ref() {
        for field in written
            .field_schema_snapshot
            .iter()
            .flatten()
            .filter(|field| field.kind == KnowledgeFieldKind::Tags)
        {
            tags.extend(values.get(&field.key).into_iter().flatten().cloned());
        }
    }
    let projection = scope.projection(false, false);
    let (title, table) = (scope.title(), scope.table());
    let visible = scope.visible();
    let rows = transaction
        .query(
            &format!(
                "SELECT * FROM (
                SELECT {projection}, LOWER(BTRIM({title})) = LOWER($3) AS title_match,
                  ARRAY(SELECT DISTINCT BTRIM(tag)
                    FROM (
                      SELECT jsonb_array_elements_text(candidate.tags_json) AS tag
                      UNION ALL
                      SELECT value FROM jsonb_array_elements(candidate.field_schema_snapshot_json) AS schema(field)
                      CROSS JOIN LATERAL jsonb_array_elements_text(candidate.custom_fields_json -> (field ->> 'key')) AS item(value)
                      WHERE field ->> 'kind' = 'tags'
                    ) labels
                    WHERE LOWER(BTRIM(tag)) = ANY(ARRAY(
                        SELECT LOWER(BTRIM(value)) FROM UNNEST($4::text[]) AS input(value)
                    )) ORDER BY BTRIM(tag) LIMIT 64) AS shared_tags
                FROM {table} candidate WHERE workspace_id=$1 AND knowledge_id<>$2 AND ({visible})
            ) related
            WHERE title_match OR CARDINALITY(shared_tags)>0
            ORDER BY title_match DESC, CARDINALITY(shared_tags) DESC, updated_at_unix_ms DESC, id
            LIMIT $5"
            ),
            &[&workspace, &written.id, &written.title, &tags, &limit],
        )
        .map_err(database)?;
    rows.iter()
        .map(|row| {
            Ok(RelatedKnowledgeRecord {
                record: row_to_record(row)?,
                title_match: row.get("title_match"),
                shared_tags: row.get("shared_tags"),
            })
        })
        .collect()
}

fn invalid() -> XingshiFormalError {
    XingshiFormalError::with_diagnostic_code(
        XingshiFormalErrorKind::InvalidRequest,
        "xingshi.knowledge.invalid_request",
    )
}

fn conflict() -> XingshiFormalError {
    XingshiFormalError::with_diagnostic_code(
        XingshiFormalErrorKind::Conflict,
        "xingshi.knowledge.conflict",
    )
}

fn not_found() -> XingshiFormalError {
    XingshiFormalError::with_diagnostic_code(
        XingshiFormalErrorKind::NotFound,
        "xingshi.knowledge.not_found",
    )
}

fn integrity() -> XingshiFormalError {
    XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity)
}

fn database(error: postgres::Error) -> XingshiFormalError {
    if error.code().is_some_and(|code| {
        code == &SqlState::UNIQUE_VIOLATION
            || code == &SqlState::T_R_SERIALIZATION_FAILURE
            || code == &SqlState::T_R_DEADLOCK_DETECTED
    }) {
        conflict()
    } else {
        XingshiFormalError::with_diagnostic_code(
            XingshiFormalErrorKind::StorageUnavailable,
            "xingshi.knowledge.unavailable",
        )
    }
}
