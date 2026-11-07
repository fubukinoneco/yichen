use std::cmp::Ordering;

use postgres::Row;
use yichen_contracts::{
    CollectionCell, CollectionFieldDefinition, CollectionFilter, CollectionFilterOperator,
    CollectionQueryRequest, CollectionQueryResult, CollectionRow, CollectionSortDirection,
    CollectionValueKind, CollectionViewDefinition, CollectionViewKind, PageEnvelope,
    ResourceExplorerListRequest, SafeValue,
};

use crate::{
    PostgresXingshiResourceStore, XingshiResourceError, XingshiResourceErrorKind, bridge_error,
    optional_db_positive, validate_identifier,
};

const MAX_QUERY_CANDIDATES: i64 = 10_001;
const CANDIDATE_LIMIT: usize = 10_000;

#[must_use]
pub fn resource_explorer_tree_definition() -> CollectionViewDefinition {
    CollectionViewDefinition {
        view_id: "resource.explorer_tree".to_owned(),
        kind: CollectionViewKind::Tree,
        fields: vec![
            CollectionFieldDefinition {
                field_id: "folder.item_count".to_owned(),
                label: "Items".to_owned(),
                value_kind: CollectionValueKind::Integer,
                sortable: true,
                filterable: true,
                primary: false,
            },
            CollectionFieldDefinition {
                field_id: "folder.name".to_owned(),
                label: "Folder".to_owned(),
                value_kind: CollectionValueKind::Text,
                sortable: true,
                filterable: true,
                primary: true,
            },
        ],
        selectable: true,
        multi_select: false,
    }
}

#[must_use]
pub fn resource_explorer_list_definition() -> CollectionViewDefinition {
    CollectionViewDefinition {
        view_id: "resource.explorer_list".to_owned(),
        kind: CollectionViewKind::Table,
        fields: vec![
            field(
                "resource.display_name",
                "Name",
                CollectionValueKind::Text,
                true,
            ),
            field(
                "resource.file_count",
                "Files",
                CollectionValueKind::Integer,
                false,
            ),
            field(
                "resource.index_status",
                "Index status",
                CollectionValueKind::Text,
                false,
            ),
            field("resource.kind", "Type", CollectionValueKind::Text, false),
            field(
                "resource.modified_at",
                "Modified",
                CollectionValueKind::Integer,
                false,
            ),
            field(
                "resource.primary_media_type",
                "Primary media type",
                CollectionValueKind::Text,
                false,
            ),
            field(
                "resource.resource_id",
                "ID",
                CollectionValueKind::Integer,
                false,
            ),
            field(
                "resource.total_size",
                "Size",
                CollectionValueKind::Integer,
                false,
            ),
        ],
        selectable: true,
        multi_select: true,
    }
}

impl PostgresXingshiResourceStore {
    pub fn query_resource_folders(
        &self,
        workspace_id: &str,
        query: &CollectionQueryRequest,
    ) -> Result<CollectionQueryResult, XingshiResourceError> {
        validate_identifier(workspace_id)?;
        let definition = resource_explorer_tree_definition();
        query
            .validate_with(&definition)
            .map_err(|_| bridge_error(XingshiResourceErrorKind::InvalidInput))?;
        let parent = query
            .parent_id
            .as_deref()
            .map(parse_folder_item_id)
            .transpose()?;
        let parent_db = optional_db_positive(parent)?;
        let rows = self
            .client()?
            .query(
                "SELECT folder.folder_id, folder.parent_folder_id, folder.name,
                        folder.updated_at_unix_ms,
                        EXISTS(SELECT 1 FROM yichen_xingshi.resource_virtual_folders child
                               WHERE child.workspace_id = folder.workspace_id
                                 AND child.parent_folder_id = folder.folder_id) AS has_children,
                        (SELECT count(*) FROM yichen_xingshi.resource_virtual_memberships member
                         WHERE member.workspace_id = folder.workspace_id
                           AND member.folder_id = folder.folder_id) AS item_count
                 FROM yichen_xingshi.resource_virtual_folders folder
                 WHERE folder.workspace_id = $1
                   AND folder.parent_folder_id IS NOT DISTINCT FROM $2
                 ORDER BY folder.folder_id
                 LIMIT $3",
                &[&workspace_id, &parent_db, &MAX_QUERY_CANDIDATES],
            )
            .map_err(|_| bridge_error(XingshiResourceErrorKind::StorageUnavailable))?;
        if rows.len() > CANDIDATE_LIMIT {
            return Err(bridge_error(XingshiResourceErrorKind::QueryTooBroad));
        }
        let candidates = rows.iter().map(folder_row).collect::<Result<Vec<_>, _>>()?;
        finish_query(definition, query, query.parent_id.clone(), candidates)
            .map_err(map_query_error)
    }

    pub fn query_resources(
        &self,
        request: &ResourceExplorerListRequest,
    ) -> Result<CollectionQueryResult, XingshiResourceError> {
        let definition = resource_explorer_list_definition();
        request
            .validate_with(&definition)
            .map_err(|_| bridge_error(XingshiResourceErrorKind::InvalidInput))?;
        let folder = optional_db_positive(request.folder_id)?;
        let sql = if request.include_all_folders {
            format!(
                "{} WHERE resource.workspace_id = $1 ORDER BY resource.resource_id LIMIT $2",
                resource_query()
            )
        } else if folder.is_some() {
            format!(
                "{} WHERE resource.workspace_id = $1 AND member.folder_id = $2 ORDER BY resource.resource_id LIMIT $3",
                resource_query()
            )
        } else {
            format!(
                "{} WHERE resource.workspace_id = $1 AND member.folder_id IS NULL ORDER BY resource.resource_id LIMIT $2",
                resource_query()
            )
        };
        let rows = if request.include_all_folders || folder.is_none() {
            self.client()?
                .query(&sql, &[&request.workspace_id, &MAX_QUERY_CANDIDATES])
        } else {
            self.client()?.query(
                &sql,
                &[&request.workspace_id, &folder, &MAX_QUERY_CANDIDATES],
            )
        }
        .map_err(|_| bridge_error(XingshiResourceErrorKind::StorageUnavailable))?;
        if rows.len() > CANDIDATE_LIMIT {
            return Err(bridge_error(XingshiResourceErrorKind::QueryTooBroad));
        }
        let candidates = rows
            .iter()
            .map(resource_row)
            .collect::<Result<Vec<_>, _>>()?;
        finish_query(definition, &request.query, None, candidates).map_err(map_query_error)
    }

    pub fn resolve_resource_selection(
        &self,
        request: &ResourceExplorerListRequest,
    ) -> Result<Vec<u64>, XingshiResourceError> {
        if request.query.page.cursor.is_some() {
            return Err(bridge_error(XingshiResourceErrorKind::InvalidInput));
        }
        let mut page_request = request.clone();
        page_request.query.page.limit = 200;
        let mut expected_revision = None;
        let mut resource_ids = Vec::new();
        loop {
            let page = self.query_resources(&page_request)?;
            if expected_revision.is_some_and(|revision| revision != page.revision) {
                return Err(bridge_error(XingshiResourceErrorKind::RevisionConflict));
            }
            expected_revision = Some(page.revision);
            for row in page.page.items {
                resource_ids.push(parse_resource_item_id(&row.item_id)?);
            }
            if resource_ids.len() > CANDIDATE_LIMIT {
                return Err(bridge_error(XingshiResourceErrorKind::QueryTooBroad));
            }
            let Some(cursor) = page.page.next_cursor else {
                break;
            };
            page_request.query.page.cursor = Some(cursor);
        }
        resource_ids.sort_unstable();
        resource_ids.dedup();
        if resource_ids.is_empty() {
            return Err(bridge_error(XingshiResourceErrorKind::ResourceNotFound));
        }
        Ok(resource_ids)
    }
}

fn field(
    field_id: &str,
    label: &str,
    value_kind: CollectionValueKind,
    primary: bool,
) -> CollectionFieldDefinition {
    CollectionFieldDefinition {
        field_id: field_id.to_owned(),
        label: label.to_owned(),
        value_kind,
        sortable: true,
        filterable: true,
        primary,
    }
}

pub(crate) struct CandidateRow {
    pub(crate) row: CollectionRow,
    pub(crate) revision: u64,
}

fn folder_row(row: &Row) -> Result<CandidateRow, XingshiResourceError> {
    let folder_id = row_u64(row, "folder_id")?;
    let parent = row_optional_u64(row, "parent_folder_id")?;
    Ok(CandidateRow {
        row: CollectionRow {
            item_id: folder_item_id(folder_id),
            parent_id: parent.map(folder_item_id),
            has_children: row.get("has_children"),
            cells: vec![
                CollectionCell {
                    field_id: "folder.item_count".to_owned(),
                    value: Some(SafeValue::Integer(row.get("item_count"))),
                },
                CollectionCell {
                    field_id: "folder.name".to_owned(),
                    value: Some(SafeValue::String(row.get("name"))),
                },
            ],
        },
        revision: row_u64(row, "updated_at_unix_ms")?,
    })
}

fn resource_row(row: &Row) -> Result<CandidateRow, XingshiResourceError> {
    let resource_id = row_u64(row, "resource_id")?;
    Ok(CandidateRow {
        row: CollectionRow {
            item_id: format!("resource-{resource_id}"),
            parent_id: None,
            has_children: false,
            cells: vec![
                text_cell("resource.display_name", row.get("display_name")),
                integer_cell("resource.file_count", row.get("file_count")),
                text_cell("resource.index_status", row.get("index_status")),
                text_cell("resource.kind", row.get("resource_kind")),
                CollectionCell {
                    field_id: "resource.modified_at".to_owned(),
                    value: row
                        .get::<_, Option<i64>>("effective_modified_at_unix_ms")
                        .map(SafeValue::Integer),
                },
                optional_text_cell("resource.primary_media_type", row.get("primary_media_type")),
                integer_cell(
                    "resource.resource_id",
                    i64::try_from(resource_id)
                        .map_err(|_| bridge_error(XingshiResourceErrorKind::StorageIntegrity))?,
                ),
                integer_cell("resource.total_size", row.get("total_size")),
            ],
        },
        revision: row_u64(row, "updated_at_unix_ms")?,
    })
}

fn resource_query() -> &'static str {
    "SELECT resource.resource_id, resource.display_name, resource.resource_kind,
            resource.index_status, resource.effective_modified_at_unix_ms,
            resource.updated_at_unix_ms,
            (resource.file_facts->>'file_count')::bigint AS file_count,
            resource.file_facts->>'primary_media_type' AS primary_media_type,
            (resource.file_facts->>'total_size_bytes')::bigint AS total_size
     FROM yichen_xingshi.resource_index_entries resource
     LEFT JOIN yichen_xingshi.resource_virtual_memberships member
       ON member.workspace_id = resource.workspace_id
      AND member.resource_id = resource.resource_id"
}

pub(crate) fn finish_query(
    definition: CollectionViewDefinition,
    query: &CollectionQueryRequest,
    parent_id: Option<String>,
    mut candidates: Vec<CandidateRow>,
) -> Result<CollectionQueryResult, SharedQueryError> {
    candidates.retain(|candidate| matches_query(&candidate.row, query));
    if query.sorts.is_empty() {
        candidates.sort_by(|left, right| left.row.item_id.cmp(&right.row.item_id));
    } else {
        candidates.sort_by(|left, right| {
            for sort in &query.sorts {
                let ordering = compare_cells(&left.row, &right.row, &sort.field_id);
                if ordering != Ordering::Equal {
                    return if sort.direction == CollectionSortDirection::Ascending {
                        ordering
                    } else {
                        ordering.reverse()
                    };
                }
            }
            left.row.item_id.cmp(&right.row.item_id)
        });
    }
    let offset = query
        .page
        .cursor
        .as_deref()
        .map(str::parse::<usize>)
        .transpose()
        .map_err(|_| SharedQueryError::InvalidInput)?
        .unwrap_or(0);
    if offset > candidates.len() {
        return Err(SharedQueryError::InvalidInput);
    }
    let revision = candidates
        .iter()
        .map(|candidate| candidate.revision)
        .max()
        .unwrap_or(1);
    let limit = query.page.limit as usize;
    let end = offset.saturating_add(limit).min(candidates.len());
    let next_cursor = (end < candidates.len()).then(|| end.to_string());
    let items = candidates
        .drain(offset..end)
        .map(|candidate| candidate.row)
        .collect();
    let result = CollectionQueryResult {
        query_id: format!(
            "collection-query-{}-{revision}",
            definition.view_id.replace('.', "-")
        ),
        view_id: definition.view_id.clone(),
        parent_id,
        revision,
        page: PageEnvelope::new(items, next_cursor),
    };
    result
        .validate_with(&definition)
        .map_err(|_| SharedQueryError::StorageIntegrity)?;
    Ok(result)
}

#[derive(Clone, Copy)]
pub(crate) enum SharedQueryError {
    InvalidInput,
    StorageIntegrity,
}

fn map_query_error(error: SharedQueryError) -> XingshiResourceError {
    match error {
        SharedQueryError::InvalidInput => bridge_error(XingshiResourceErrorKind::InvalidInput),
        SharedQueryError::StorageIntegrity => {
            bridge_error(XingshiResourceErrorKind::StorageIntegrity)
        }
    }
}

fn matches_query(row: &CollectionRow, query: &CollectionQueryRequest) -> bool {
    let search_matches = query.search.as_ref().is_none_or(|search| {
        let search = search.to_lowercase();
        row.cells.iter().any(|cell| {
            matches!(&cell.value, Some(SafeValue::String(value)) if value.to_lowercase().contains(&search))
        })
    });
    search_matches
        && query
            .filters
            .iter()
            .all(|filter| matches_filter(row, filter))
}

fn matches_filter(row: &CollectionRow, filter: &CollectionFilter) -> bool {
    let value = row
        .cells
        .iter()
        .find(|cell| cell.field_id == filter.field_id)
        .and_then(|cell| cell.value.as_ref());
    match filter.operator {
        CollectionFilterOperator::Equals => value == filter.values.first(),
        CollectionFilterOperator::OneOf => filter
            .values
            .iter()
            .any(|candidate| Some(candidate) == value),
        CollectionFilterOperator::Contains => match (value, filter.values.first()) {
            (Some(SafeValue::String(value)), Some(SafeValue::String(expected))) => {
                value.to_lowercase().contains(&expected.to_lowercase())
            }
            _ => false,
        },
        CollectionFilterOperator::GreaterOrEqual => value
            .zip(filter.values.first())
            .is_some_and(|(left, right)| compare_values(left, right) != Ordering::Less),
        CollectionFilterOperator::LessOrEqual => value
            .zip(filter.values.first())
            .is_some_and(|(left, right)| compare_values(left, right) != Ordering::Greater),
    }
}

fn compare_cells(left: &CollectionRow, right: &CollectionRow, field_id: &str) -> Ordering {
    let left = left
        .cells
        .iter()
        .find(|cell| cell.field_id == field_id)
        .and_then(|cell| cell.value.as_ref());
    let right = right
        .cells
        .iter()
        .find(|cell| cell.field_id == field_id)
        .and_then(|cell| cell.value.as_ref());
    match (left, right) {
        (Some(left), Some(right)) => compare_values(left, right),
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (None, None) => Ordering::Equal,
    }
}

fn compare_values(left: &SafeValue, right: &SafeValue) -> Ordering {
    match (left, right) {
        (SafeValue::String(left), SafeValue::String(right)) => {
            left.to_lowercase().cmp(&right.to_lowercase())
        }
        (SafeValue::Integer(left), SafeValue::Integer(right)) => left.cmp(right),
        (SafeValue::Boolean(left), SafeValue::Boolean(right)) => left.cmp(right),
        _ => Ordering::Equal,
    }
}

fn text_cell(field_id: &str, value: String) -> CollectionCell {
    CollectionCell {
        field_id: field_id.to_owned(),
        value: Some(SafeValue::String(value)),
    }
}

fn optional_text_cell(field_id: &str, value: Option<String>) -> CollectionCell {
    CollectionCell {
        field_id: field_id.to_owned(),
        value: value.map(SafeValue::String),
    }
}

fn integer_cell(field_id: &str, value: i64) -> CollectionCell {
    CollectionCell {
        field_id: field_id.to_owned(),
        value: Some(SafeValue::Integer(value)),
    }
}

fn folder_item_id(folder_id: u64) -> String {
    format!("folder-{folder_id}")
}

fn parse_folder_item_id(value: &str) -> Result<u64, XingshiResourceError> {
    value
        .strip_prefix("folder-")
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| *value > 0)
        .ok_or_else(|| bridge_error(XingshiResourceErrorKind::InvalidInput))
}

fn parse_resource_item_id(value: &str) -> Result<u64, XingshiResourceError> {
    value
        .strip_prefix("resource-")
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| *value > 0)
        .ok_or_else(|| bridge_error(XingshiResourceErrorKind::StorageIntegrity))
}

fn row_u64(row: &Row, field: &str) -> Result<u64, XingshiResourceError> {
    u64::try_from(row.get::<_, i64>(field))
        .map_err(|_| bridge_error(XingshiResourceErrorKind::StorageIntegrity))
}

fn row_optional_u64(row: &Row, field: &str) -> Result<Option<u64>, XingshiResourceError> {
    row.get::<_, Option<i64>>(field)
        .map(|value| {
            u64::try_from(value)
                .map_err(|_| bridge_error(XingshiResourceErrorKind::StorageIntegrity))
        })
        .transpose()
}
