use postgres::Row;
use yichen_contracts::{
    CollectionCell, CollectionFieldDefinition, CollectionQueryRequest, CollectionQueryResult,
    CollectionRow, CollectionValueKind, CollectionViewDefinition, CollectionViewKind, SafeValue,
};

use crate::explorer::{CandidateRow, SharedQueryError, finish_query};
use crate::knowledge::{
    PostgresXingshiKnowledgeStore, XingshiKnowledgeError, XingshiKnowledgeErrorKind, error,
};

const MAX_QUERY_CANDIDATES: i64 = 10_001;
const CANDIDATE_LIMIT: usize = 10_000;

#[must_use]
pub fn pending_knowledge_definition() -> CollectionViewDefinition {
    CollectionViewDefinition {
        view_id: "xingshi.pending_knowledge".to_owned(),
        kind: CollectionViewKind::Table,
        fields: vec![
            field("pending.id", "ID", CollectionValueKind::Integer, false),
            field(
                "pending.resource_id",
                "Resource",
                CollectionValueKind::Integer,
                false,
            ),
            field(
                "pending.review_status",
                "Status",
                CollectionValueKind::Text,
                false,
            ),
            field(
                "pending.revision",
                "Revision",
                CollectionValueKind::Integer,
                false,
            ),
            field(
                "pending.source_kind",
                "Source",
                CollectionValueKind::Text,
                false,
            ),
            field("pending.title", "Title", CollectionValueKind::Text, true),
            field(
                "pending.updated_at",
                "Updated",
                CollectionValueKind::Integer,
                false,
            ),
        ],
        selectable: true,
        multi_select: true,
    }
}

#[must_use]
pub fn knowledge_base_definition() -> CollectionViewDefinition {
    CollectionViewDefinition {
        view_id: "xingshi.knowledge_base".to_owned(),
        kind: CollectionViewKind::Table,
        fields: vec![
            field("knowledge.id", "ID", CollectionValueKind::Integer, false),
            field("knowledge.tags", "Tags", CollectionValueKind::Text, false),
            field("knowledge.title", "Title", CollectionValueKind::Text, true),
            field(
                "knowledge.updated_at",
                "Updated",
                CollectionValueKind::Integer,
                false,
            ),
            field(
                "knowledge.version",
                "Version",
                CollectionValueKind::Integer,
                false,
            ),
        ],
        selectable: true,
        multi_select: true,
    }
}

impl PostgresXingshiKnowledgeStore {
    pub fn query_pending(
        &self,
        workspace_id: &str,
        query: &CollectionQueryRequest,
    ) -> Result<CollectionQueryResult, XingshiKnowledgeError> {
        validate_scope(workspace_id, query, &pending_knowledge_definition())?;
        let rows = self
            .client()?
            .query(
                "SELECT pending_id,title,source_kind,resource_id,review_status,
                        updated_at_unix_ms,revision
             FROM yichen_xingshi.pending_knowledge
             WHERE workspace_id=$1 ORDER BY pending_id LIMIT $2",
                &[&workspace_id, &MAX_QUERY_CANDIDATES],
            )
            .map_err(|_| error(XingshiKnowledgeErrorKind::StorageUnavailable))?;
        bounded(rows.len())?;
        let candidates = rows
            .iter()
            .map(pending_row)
            .collect::<Result<Vec<_>, _>>()?;
        finish_query(pending_knowledge_definition(), query, None, candidates).map_err(query_error)
    }

    pub fn query_knowledge(
        &self,
        workspace_id: &str,
        query: &CollectionQueryRequest,
    ) -> Result<CollectionQueryResult, XingshiKnowledgeError> {
        validate_scope(workspace_id, query, &knowledge_base_definition())?;
        let rows = self
            .client()?
            .query(
                "SELECT knowledge_id,title,tags::text AS tags,version,updated_at_unix_ms
             FROM yichen_xingshi.knowledge_base
             WHERE workspace_id=$1 ORDER BY knowledge_id LIMIT $2",
                &[&workspace_id, &MAX_QUERY_CANDIDATES],
            )
            .map_err(|_| error(XingshiKnowledgeErrorKind::StorageUnavailable))?;
        bounded(rows.len())?;
        let candidates = rows
            .iter()
            .map(knowledge_row)
            .collect::<Result<Vec<_>, _>>()?;
        finish_query(knowledge_base_definition(), query, None, candidates).map_err(query_error)
    }
}

fn validate_scope(
    workspace_id: &str,
    query: &CollectionQueryRequest,
    definition: &CollectionViewDefinition,
) -> Result<(), XingshiKnowledgeError> {
    if workspace_id.is_empty() || workspace_id.len() > 256 || !workspace_id.is_ascii() {
        return Err(error(XingshiKnowledgeErrorKind::InvalidInput));
    }
    query
        .validate_with(definition)
        .map_err(|_| error(XingshiKnowledgeErrorKind::InvalidInput))
}

fn bounded(length: usize) -> Result<(), XingshiKnowledgeError> {
    if length > CANDIDATE_LIMIT {
        Err(error(XingshiKnowledgeErrorKind::QueryTooBroad))
    } else {
        Ok(())
    }
}

fn pending_row(row: &Row) -> Result<CandidateRow, XingshiKnowledgeError> {
    let id = positive(row.get("pending_id"))?;
    Ok(CandidateRow {
        row: CollectionRow {
            item_id: format!("pending-{id}"),
            parent_id: None,
            has_children: false,
            cells: vec![
                integer("pending.id", id)?,
                CollectionCell {
                    field_id: "pending.resource_id".to_owned(),
                    value: row
                        .get::<_, Option<i64>>("resource_id")
                        .map(SafeValue::Integer),
                },
                text("pending.review_status", row.get("review_status")),
                integer("pending.revision", positive(row.get("revision"))?)?,
                text("pending.source_kind", row.get("source_kind")),
                CollectionCell {
                    field_id: "pending.title".to_owned(),
                    value: row.get::<_, Option<String>>("title").map(SafeValue::String),
                },
                integer(
                    "pending.updated_at",
                    positive(row.get("updated_at_unix_ms"))?,
                )?,
            ],
        },
        revision: positive(row.get("revision"))?,
    })
}

fn knowledge_row(row: &Row) -> Result<CandidateRow, XingshiKnowledgeError> {
    let id = positive(row.get("knowledge_id"))?;
    let tags: Vec<String> = serde_json::from_str(&row.get::<_, String>("tags"))
        .map_err(|_| error(XingshiKnowledgeErrorKind::StorageIntegrity))?;
    Ok(CandidateRow {
        row: CollectionRow {
            item_id: format!("knowledge-{id}"),
            parent_id: None,
            has_children: false,
            cells: vec![
                integer("knowledge.id", id)?,
                text("knowledge.tags", tags.join(", ")),
                text("knowledge.title", row.get("title")),
                integer(
                    "knowledge.updated_at",
                    positive(row.get("updated_at_unix_ms"))?,
                )?,
                integer("knowledge.version", positive(row.get("version"))?)?,
            ],
        },
        revision: positive(row.get("updated_at_unix_ms"))?,
    })
}

fn field(
    id: &str,
    label: &str,
    kind: CollectionValueKind,
    primary: bool,
) -> CollectionFieldDefinition {
    CollectionFieldDefinition {
        field_id: id.to_owned(),
        label: label.to_owned(),
        value_kind: kind,
        sortable: true,
        filterable: true,
        primary,
    }
}
fn text(id: &str, value: String) -> CollectionCell {
    CollectionCell {
        field_id: id.to_owned(),
        value: Some(SafeValue::String(value)),
    }
}
fn integer(id: &str, value: u64) -> Result<CollectionCell, XingshiKnowledgeError> {
    Ok(CollectionCell {
        field_id: id.to_owned(),
        value: Some(SafeValue::Integer(
            i64::try_from(value).map_err(|_| error(XingshiKnowledgeErrorKind::StorageIntegrity))?,
        )),
    })
}
fn positive(value: i64) -> Result<u64, XingshiKnowledgeError> {
    u64::try_from(value).map_err(|_| error(XingshiKnowledgeErrorKind::StorageIntegrity))
}
fn query_error(value: SharedQueryError) -> XingshiKnowledgeError {
    match value {
        SharedQueryError::InvalidInput => error(XingshiKnowledgeErrorKind::InvalidInput),
        SharedQueryError::StorageIntegrity => error(XingshiKnowledgeErrorKind::StorageIntegrity),
    }
}
