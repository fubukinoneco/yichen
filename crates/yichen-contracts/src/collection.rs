use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::validation::{validate_identifier, validate_namespace};
use crate::{
    CURRENT_PROTOCOL_VERSION, ContractValidationError, PageEnvelope, PageRequest, SafeValue,
};

pub const COLLECTION_QUERY_MAX_PAGE_SIZE: u32 = 200;
pub const COLLECTION_CONTRACT_VERSION: u16 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum CollectionViewKind {
    List,
    Table,
    Tree,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum CollectionValueKind {
    Text,
    Integer,
    Boolean,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum CollectionFilterOperator {
    Equals,
    Contains,
    OneOf,
    GreaterOrEqual,
    LessOrEqual,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum CollectionSortDirection {
    Ascending,
    Descending,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct CollectionFieldDefinition {
    pub field_id: String,
    pub label: String,
    pub value_kind: CollectionValueKind,
    pub sortable: bool,
    pub filterable: bool,
    pub primary: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct CollectionViewDefinition {
    pub view_id: String,
    pub kind: CollectionViewKind,
    pub fields: Vec<CollectionFieldDefinition>,
    pub selectable: bool,
    pub multi_select: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct CollectionFilter {
    pub field_id: String,
    pub operator: CollectionFilterOperator,
    pub values: Vec<SafeValue>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct CollectionSort {
    pub field_id: String,
    pub direction: CollectionSortDirection,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct CollectionQueryRequest {
    pub page: PageRequest,
    pub search: Option<String>,
    pub filters: Vec<CollectionFilter>,
    pub sorts: Vec<CollectionSort>,
    pub parent_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct CollectionCell {
    pub field_id: String,
    pub value: Option<SafeValue>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct CollectionRow {
    pub item_id: String,
    pub parent_id: Option<String>,
    pub has_children: bool,
    pub cells: Vec<CollectionCell>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct CollectionQueryResult {
    pub query_id: String,
    pub view_id: String,
    pub parent_id: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
    pub page: PageEnvelope<CollectionRow>,
}

impl CollectionViewDefinition {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_namespace("view_id", &self.view_id)?;
        if self.fields.is_empty() || self.fields.len() > 64 {
            return Err(ContractValidationError::new(
                "fields",
                "must contain between 1 and 64 fields",
            ));
        }
        if self
            .fields
            .windows(2)
            .any(|pair| pair[0].field_id >= pair[1].field_id)
        {
            return Err(ContractValidationError::new(
                "fields",
                "must be sorted and unique by field_id",
            ));
        }
        let mut primary_count = 0;
        for field in &self.fields {
            validate_namespace("field_id", &field.field_id)?;
            validate_text("label", &field.label, 128)?;
            primary_count += usize::from(field.primary);
        }
        if primary_count != 1 {
            return Err(ContractValidationError::new(
                "fields",
                "must contain exactly one primary field",
            ));
        }
        if self.multi_select && !self.selectable {
            return Err(ContractValidationError::new(
                "multi_select",
                "requires selectable view",
            ));
        }
        Ok(())
    }
}

impl CollectionQueryRequest {
    pub fn validate_with(
        &self,
        definition: &CollectionViewDefinition,
    ) -> Result<(), ContractValidationError> {
        definition.validate()?;
        self.page.validate()?;
        if self.page.limit > COLLECTION_QUERY_MAX_PAGE_SIZE {
            return Err(ContractValidationError::new(
                "page.limit",
                "exceeds the collection page limit",
            ));
        }
        if self
            .page
            .cursor
            .as_ref()
            .is_some_and(|cursor| cursor.is_empty() || cursor.len() > 512 || !cursor.is_ascii())
        {
            return Err(ContractValidationError::new(
                "page.cursor",
                "must be a bounded opaque ASCII cursor",
            ));
        }
        if let Some(search) = &self.search {
            validate_text("search", search, 256)?;
        }
        if self.filters.len() > 32 || self.sorts.len() > 3 {
            return Err(ContractValidationError::new(
                "query",
                "contains too many filters or sorts",
            ));
        }
        if self.filters.windows(2).any(|pair| {
            (pair[0].field_id.as_str(), pair[0].operator)
                >= (pair[1].field_id.as_str(), pair[1].operator)
        }) {
            return Err(ContractValidationError::new(
                "filters",
                "must be sorted and unique by field and operator",
            ));
        }
        for filter in &self.filters {
            filter.validate_with(definition)?;
        }
        let mut sorted_fields = BTreeSet::new();
        for sort in &self.sorts {
            if !sorted_fields.insert(sort.field_id.as_str()) {
                return Err(ContractValidationError::new(
                    "sorts",
                    "must not repeat a field",
                ));
            }
            let field = definition
                .fields
                .iter()
                .find(|field| field.field_id == sort.field_id)
                .ok_or_else(|| ContractValidationError::new("sort.field_id", "is unknown"))?;
            if !field.sortable {
                return Err(ContractValidationError::new(
                    "sort.field_id",
                    "is not sortable",
                ));
            }
        }
        if let Some(parent_id) = &self.parent_id {
            validate_identifier("parent_id", parent_id)?;
            if definition.kind != CollectionViewKind::Tree {
                return Err(ContractValidationError::new(
                    "parent_id",
                    "is only valid for tree views",
                ));
            }
        }
        Ok(())
    }
}

impl CollectionFilter {
    fn validate_with(
        &self,
        definition: &CollectionViewDefinition,
    ) -> Result<(), ContractValidationError> {
        validate_namespace("filter.field_id", &self.field_id)?;
        let field = definition
            .fields
            .iter()
            .find(|field| field.field_id == self.field_id)
            .ok_or_else(|| ContractValidationError::new("filter.field_id", "is unknown"))?;
        if !field.filterable {
            return Err(ContractValidationError::new(
                "filter.field_id",
                "is not filterable",
            ));
        }
        let expected_values = if self.operator == CollectionFilterOperator::OneOf {
            1..=32
        } else {
            1..=1
        };
        if !expected_values.contains(&self.values.len()) {
            return Err(ContractValidationError::new(
                "filter.values",
                "has the wrong number of values",
            ));
        }
        if self.operator == CollectionFilterOperator::Contains
            && (field.value_kind != CollectionValueKind::Text
                || !matches!(&self.values[0], SafeValue::String(_)))
        {
            return Err(ContractValidationError::new(
                "filter.operator",
                "contains requires a text field and string value",
            ));
        }
        for value in &self.values {
            validate_safe_value("filter.values", value, field.value_kind, false)?;
        }
        Ok(())
    }
}

impl CollectionQueryResult {
    pub fn validate_with(
        &self,
        definition: &CollectionViewDefinition,
    ) -> Result<(), ContractValidationError> {
        definition.validate()?;
        validate_identifier("query_id", &self.query_id)?;
        if self.view_id != definition.view_id || self.revision == 0 {
            return Err(ContractValidationError::new(
                "query_result",
                "must bind the view and a positive revision",
            ));
        }
        if self.page.protocol_version != CURRENT_PROTOCOL_VERSION {
            return Err(ContractValidationError::new(
                "page.protocol_version",
                "is unsupported",
            ));
        }
        if self.page.items.len() > COLLECTION_QUERY_MAX_PAGE_SIZE as usize {
            return Err(ContractValidationError::new(
                "page.items",
                "exceeds the collection page limit",
            ));
        }
        if let Some(parent_id) = &self.parent_id {
            validate_identifier("parent_id", parent_id)?;
        }
        if definition.kind != CollectionViewKind::Tree && self.parent_id.is_some() {
            return Err(ContractValidationError::new(
                "parent_id",
                "is only valid for tree views",
            ));
        }
        let mut item_ids = BTreeSet::new();
        for row in &self.page.items {
            if !item_ids.insert(row.item_id.as_str()) {
                return Err(ContractValidationError::new(
                    "page.items",
                    "must contain unique item_id values",
                ));
            }
            row.validate_with(definition, self.parent_id.as_deref())?;
        }
        Ok(())
    }
}

impl CollectionRow {
    fn validate_with(
        &self,
        definition: &CollectionViewDefinition,
        expected_parent: Option<&str>,
    ) -> Result<(), ContractValidationError> {
        validate_identifier("item_id", &self.item_id)?;
        if self.parent_id.as_deref() != expected_parent {
            return Err(ContractValidationError::new(
                "row.parent_id",
                "must match the requested tree parent",
            ));
        }
        if definition.kind != CollectionViewKind::Tree && self.has_children {
            return Err(ContractValidationError::new(
                "has_children",
                "is only valid for tree views",
            ));
        }
        if self
            .cells
            .windows(2)
            .any(|pair| pair[0].field_id >= pair[1].field_id)
        {
            return Err(ContractValidationError::new(
                "cells",
                "must be sorted and unique by field_id",
            ));
        }
        for cell in &self.cells {
            let field = definition
                .fields
                .iter()
                .find(|field| field.field_id == cell.field_id)
                .ok_or_else(|| ContractValidationError::new("cell.field_id", "is unknown"))?;
            if let Some(value) = &cell.value {
                validate_safe_value("cell.value", value, field.value_kind, true)?;
            }
        }
        Ok(())
    }
}

fn validate_safe_value(
    field: &'static str,
    value: &SafeValue,
    kind: CollectionValueKind,
    allow_blank_text: bool,
) -> Result<(), ContractValidationError> {
    let matches_kind = matches!(
        (kind, value),
        (CollectionValueKind::Text, SafeValue::String(_))
            | (CollectionValueKind::Integer, SafeValue::Integer(_))
            | (CollectionValueKind::Boolean, SafeValue::Boolean(_))
    );
    if !matches_kind {
        return Err(ContractValidationError::new(
            field,
            "does not match the field value kind",
        ));
    }
    if let SafeValue::String(text) = value {
        if text.len() > 4_096
            || text.contains('\0')
            || (!allow_blank_text && text.trim().is_empty())
        {
            return Err(ContractValidationError::new(
                field,
                "must contain bounded safe text",
            ));
        }
    }
    Ok(())
}

fn validate_text(
    field: &'static str,
    value: &str,
    maximum: usize,
) -> Result<(), ContractValidationError> {
    if value.trim().is_empty() || value.len() > maximum || value.contains('\0') {
        return Err(ContractValidationError::new(
            field,
            "must contain bounded non-blank text",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn definition(kind: CollectionViewKind) -> CollectionViewDefinition {
        CollectionViewDefinition {
            view_id: "resource.index_table".to_owned(),
            kind,
            fields: vec![
                CollectionFieldDefinition {
                    field_id: "resource.indexed".to_owned(),
                    label: "Indexed".to_owned(),
                    value_kind: CollectionValueKind::Boolean,
                    sortable: true,
                    filterable: true,
                    primary: false,
                },
                CollectionFieldDefinition {
                    field_id: "resource.title".to_owned(),
                    label: "Title".to_owned(),
                    value_kind: CollectionValueKind::Text,
                    sortable: true,
                    filterable: true,
                    primary: true,
                },
            ],
            selectable: true,
            multi_select: true,
        }
    }

    #[test]
    fn query_reuses_cursor_pagination_and_validates_fields() {
        let query = CollectionQueryRequest {
            page: PageRequest::new(None, 50).expect("page"),
            search: Some("history".to_owned()),
            filters: vec![CollectionFilter {
                field_id: "resource.indexed".to_owned(),
                operator: CollectionFilterOperator::Equals,
                values: vec![SafeValue::Boolean(false)],
            }],
            sorts: vec![CollectionSort {
                field_id: "resource.title".to_owned(),
                direction: CollectionSortDirection::Ascending,
            }],
            parent_id: None,
        };
        assert!(
            query
                .validate_with(&definition(CollectionViewKind::Table))
                .is_ok()
        );
    }

    #[test]
    fn tree_pages_bind_every_row_to_the_requested_parent() {
        let result = CollectionQueryResult {
            query_id: "query-01".to_owned(),
            view_id: "resource.index_table".to_owned(),
            parent_id: Some("folder-01".to_owned()),
            revision: 1,
            page: PageEnvelope::new(
                vec![CollectionRow {
                    item_id: "resource-01".to_owned(),
                    parent_id: Some("folder-01".to_owned()),
                    has_children: false,
                    cells: vec![
                        CollectionCell {
                            field_id: "resource.indexed".to_owned(),
                            value: Some(SafeValue::Boolean(false)),
                        },
                        CollectionCell {
                            field_id: "resource.title".to_owned(),
                            value: Some(SafeValue::String("Book".to_owned())),
                        },
                    ],
                }],
                None,
            ),
        };
        assert!(
            result
                .validate_with(&definition(CollectionViewKind::Tree))
                .is_ok()
        );
        assert!(
            result
                .validate_with(&definition(CollectionViewKind::List))
                .is_err()
        );
    }

    #[test]
    fn result_rows_cannot_smuggle_unknown_or_wrong_typed_cells() {
        let mut result = CollectionQueryResult {
            query_id: "query-01".to_owned(),
            view_id: "resource.index_table".to_owned(),
            parent_id: None,
            revision: 1,
            page: PageEnvelope::new(
                vec![CollectionRow {
                    item_id: "resource-01".to_owned(),
                    parent_id: None,
                    has_children: false,
                    cells: vec![CollectionCell {
                        field_id: "resource.title".to_owned(),
                        value: Some(SafeValue::Integer(1)),
                    }],
                }],
                None,
            ),
        };
        assert!(
            result
                .validate_with(&definition(CollectionViewKind::Table))
                .is_err()
        );
        result.page.items[0].cells[0].field_id = "resource.unknown".to_owned();
        assert!(
            result
                .validate_with(&definition(CollectionViewKind::Table))
                .is_err()
        );
    }
}
