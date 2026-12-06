use serde::Serialize;
use uuid::Uuid;
use yichen_contracts::{
    PlanningArchiveRequest, PlanningEventCreateRequest, PlanningEventUpdateRequest, PlanningItem,
    PlanningItemKind, PlanningItemDeleteRequest, PlanningMutationAction, PlanningRestoreRequest, PlanningTaskCompleteRequest,
    PlanningTaskCreateRequest, PlanningTaskStatus, PlanningTaskUpdateRequest,
    RevisionedWritePrecondition,
};

use crate::calendar::{date, validate_item, validate_schedule};
use crate::{PlanningError, PlanningErrorKind};

#[derive(Serialize)]
#[serde(tag = "action", content = "request", rename_all = "snake_case")]
pub(crate) enum Mutation {
    EventCreate(PlanningEventCreateRequest),
    EventUpdate(PlanningEventUpdateRequest),
    TaskCreate(PlanningTaskCreateRequest),
    TaskUpdate(PlanningTaskUpdateRequest),
    TaskComplete(PlanningTaskCompleteRequest),
    ItemArchive(PlanningArchiveRequest),
    ItemRestore(PlanningRestoreRequest),
    ItemDelete(PlanningItemDeleteRequest),
}

impl Mutation {
    pub fn action(&self) -> PlanningMutationAction {
        match self {
            Self::EventCreate(_) => PlanningMutationAction::EventCreate,
            Self::EventUpdate(_) => PlanningMutationAction::EventUpdate,
            Self::TaskCreate(_) => PlanningMutationAction::TaskCreate,
            Self::TaskUpdate(_) => PlanningMutationAction::TaskUpdate,
            Self::TaskComplete(_) => PlanningMutationAction::TaskComplete,
            Self::ItemArchive(_) => PlanningMutationAction::ItemArchive,
            Self::ItemRestore(_) => PlanningMutationAction::ItemRestore,
            Self::ItemDelete(_) => PlanningMutationAction::ItemDelete,
        }
    }

    pub fn id(&self) -> &str {
        match self {
            Self::EventCreate(value) => &value.mutation_id,
            Self::EventUpdate(value) => &value.mutation_id,
            Self::TaskCreate(value) => &value.mutation_id,
            Self::TaskUpdate(value) => &value.mutation_id,
            Self::TaskComplete(value) => &value.mutation_id,
            Self::ItemArchive(value) => &value.mutation_id,
            Self::ItemRestore(value) => &value.mutation_id,
            Self::ItemDelete(value) => &value.mutation_id,
        }
    }

    pub fn precondition(&self) -> Option<&RevisionedWritePrecondition> {
        match self {
            Self::EventCreate(_) | Self::TaskCreate(_) => None,
            Self::EventUpdate(value) => Some(&value.precondition),
            Self::TaskUpdate(value) => Some(&value.precondition),
            Self::TaskComplete(value) => Some(&value.precondition),
            Self::ItemArchive(value) => Some(&value.precondition),
            Self::ItemRestore(value) => Some(&value.precondition),
            Self::ItemDelete(value) => Some(&value.precondition),
        }
    }

    pub fn validate(&self) -> Result<(), PlanningError> {
        match self {
            Self::EventCreate(value) => {
                value.validate()?;
                validate_schedule(&value.schedule)?;
            }
            Self::EventUpdate(value) => {
                value.validate()?;
                validate_schedule(&value.schedule)?;
            }
            Self::TaskCreate(value) => {
                value.validate()?;
                if let Some(value) = &value.task_date {
                    date(value, "task_date")?;
                }
            }
            Self::TaskUpdate(value) => {
                value.validate()?;
                if let Some(value) = &value.task_date {
                    date(value, "task_date")?;
                }
            }
            Self::TaskComplete(value) => value.validate()?,
            Self::ItemArchive(value) => value.validate()?,
            Self::ItemRestore(value) => value.validate()?,
            Self::ItemDelete(value) => value.validate()?,
        }
        Ok(())
    }

    pub fn apply(
        &self,
        now: u64,
        current: Option<&PlanningItem>,
    ) -> Result<PlanningItem, PlanningError> {
        if now == 0 || now > i64::MAX as u64 {
            return Err(PlanningError::invalid("now_unix_ms"));
        }
        self.validate()?;
        let mut item = if let Some(precondition) = self.precondition() {
            let current = current.ok_or_else(|| PlanningError::new(PlanningErrorKind::NotFound))?;
            if current.item_id != precondition.target_id {
                return Err(PlanningError::new(PlanningErrorKind::StorageIntegrity));
            }
            if current.revision != precondition.expected_revision {
                return Err(PlanningError::conflict(current.revision));
            }
            if matches!(self, Self::ItemDelete(_)) {
                if !current.effectively_archived {
                    return Err(PlanningError::new(PlanningErrorKind::ItemNotArchived));
                }
                return Ok(current.clone());
            }
            if !matches!(self, Self::ItemRestore(_)) && current.effectively_archived {
                return Err(PlanningError::new(PlanningErrorKind::ItemArchived));
            }
            let mut next = current.clone();
            next.revision = next
                .revision
                .checked_add(1)
                .filter(|value| *value <= i64::MAX as u64)
                .ok_or_else(|| PlanningError::new(PlanningErrorKind::StorageIntegrity))?;
            next.updated_at_unix_ms = now.max(current.updated_at_unix_ms);
            next
        } else {
            PlanningItem {
                item_id: format!("pln_{}", Uuid::new_v4().simple()),
                kind: PlanningItemKind::Event,
                title: String::new(),
                body: String::new(),
                notes: String::new(),
                schedule: None,
                task_status: None,
                parent_task_id: None,
                task_date: None,
                task_has_children: false,
                effectively_archived: false,
                completed_at_unix_ms: None,
                archived_at_unix_ms: None,
                created_at_unix_ms: now,
                updated_at_unix_ms: now,
                revision: 1,
            }
        };
        match self {
            Self::EventCreate(value) => {
                item.title = value.title.trim().into();
                item.notes.clone_from(&value.notes);
                item.schedule = Some(value.schedule.clone());
            }
            Self::EventUpdate(value) => {
                require_kind(&item, PlanningItemKind::Event)?;
                item.title = value.title.trim().into();
                item.notes.clone_from(&value.notes);
                item.schedule = Some(value.schedule.clone());
            }
            Self::TaskCreate(value) => {
                item.kind = PlanningItemKind::Task;
                item.title = value.title.trim().into();
                item.body.clone_from(&value.body);
                item.notes.clone_from(&value.notes);
                item.task_status = Some(PlanningTaskStatus::Todo);
                item.parent_task_id.clone_from(&value.parent_task_id);
                item.task_date.clone_from(&value.task_date);
            }
            Self::TaskUpdate(value) => {
                require_kind(&item, PlanningItemKind::Task)?;
                item.title = value.title.trim().into();
                item.body.clone_from(&value.body);
                item.notes.clone_from(&value.notes);
                item.parent_task_id.clone_from(&value.parent_task_id);
                item.task_date.clone_from(&value.task_date);
            }
            Self::TaskComplete(value) => {
                require_kind(&item, PlanningItemKind::Task)?;
                if item.task_has_children
                    || value.completed == (item.task_status == Some(PlanningTaskStatus::Completed))
                {
                    return Err(PlanningError::new(PlanningErrorKind::StateConflict));
                }
                item.task_status = Some(if value.completed {
                    PlanningTaskStatus::Completed
                } else {
                    PlanningTaskStatus::Todo
                });
                item.completed_at_unix_ms = value.completed.then_some(item.updated_at_unix_ms);
            }
            Self::ItemArchive(_) => {
                item.archived_at_unix_ms = Some(item.updated_at_unix_ms);
                item.effectively_archived = true;
            }
            Self::ItemRestore(_) => {
                if item.archived_at_unix_ms.is_none() {
                    return Err(PlanningError::new(PlanningErrorKind::ItemNotArchived));
                }
                item.archived_at_unix_ms = None;
                item.effectively_archived = false;
            }
            Self::ItemDelete(_) => return Err(PlanningError::new(PlanningErrorKind::NotFound)),
        }
        validate_item(&item)?;
        Ok(item)
    }
}

fn require_kind(item: &PlanningItem, expected: PlanningItemKind) -> Result<(), PlanningError> {
    if item.kind != expected {
        return Err(PlanningError::new(PlanningErrorKind::ItemKindMismatch));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn task() -> PlanningItem {
        Mutation::TaskCreate(PlanningTaskCreateRequest {
            mutation_id: "create".into(),
            title: "Task".into(),
            body: String::new(),
            notes: String::new(),
            parent_task_id: None,
            task_date: Some("2026-10-05".into()),
        })
        .apply(10, None)
        .expect("task")
    }
    fn precondition(item: &PlanningItem) -> RevisionedWritePrecondition {
        RevisionedWritePrecondition {
            target_type: "planning.item".into(),
            target_id: item.item_id.clone(),
            expected_revision: item.revision,
        }
    }
    #[test]
    fn leaf_completion_toggle_preserves_date_and_metadata() {
        let task = task();
        let done = Mutation::TaskComplete(PlanningTaskCompleteRequest {
            mutation_id: "done".into(),
            precondition: precondition(&task),
            completed: true,
        })
        .apply(11, Some(&task))
        .expect("complete");
        let edited = Mutation::TaskUpdate(PlanningTaskUpdateRequest {
            mutation_id: "edit".into(),
            precondition: precondition(&done),
            title: "Edited".into(),
            body: "Task content".into(),
            notes: "Full notes".into(),
            parent_task_id: None,
            task_date: done.task_date.clone(),
        })
        .apply(12, Some(&done))
        .expect("metadata");
        assert_eq!(edited.completed_at_unix_ms, Some(11));
        let reopened = Mutation::TaskComplete(PlanningTaskCompleteRequest {
            mutation_id: "undo".into(),
            precondition: precondition(&edited),
            completed: false,
        })
        .apply(13, Some(&edited))
        .expect("reopen");
        assert_eq!(reopened.task_date, task.task_date);
        assert_eq!(reopened.task_status, Some(PlanningTaskStatus::Todo));
        assert_eq!(reopened.completed_at_unix_ms, None);
    }
    #[test]
    fn parent_completion_and_inherited_archive_writes_are_rejected() {
        let mut task = task();
        task.task_has_children = true;
        assert_eq!(
            Mutation::TaskComplete(PlanningTaskCompleteRequest {
                mutation_id: "parent".into(),
                precondition: precondition(&task),
                completed: true,
            })
            .apply(11, Some(&task))
            .expect_err("derived parent state")
            .kind(),
            PlanningErrorKind::StateConflict
        );
        task.effectively_archived = true;
        assert_eq!(
            Mutation::ItemArchive(PlanningArchiveRequest {
                mutation_id: "archive".into(),
                precondition: precondition(&task),
            })
            .apply(11, Some(&task))
            .expect_err("hidden branch")
            .kind(),
            PlanningErrorKind::ItemArchived
        );
    }
    #[test]
    fn cas_and_restore_preserve_current_facts() {
        let task = task();
        let archived = Mutation::ItemArchive(PlanningArchiveRequest {
            mutation_id: "archive".into(),
            precondition: precondition(&task),
        })
        .apply(9, Some(&task))
        .expect("archive");
        assert_eq!(archived.updated_at_unix_ms, 10);
        assert_eq!(
            Mutation::TaskComplete(PlanningTaskCompleteRequest {
                mutation_id: "stale".into(),
                precondition: precondition(&task),
                completed: true,
            })
            .apply(12, Some(&archived))
            .expect_err("stale CAS")
            .kind(),
            PlanningErrorKind::RevisionConflict
        );
        let restored = Mutation::ItemRestore(PlanningRestoreRequest {
            mutation_id: "restore".into(),
            precondition: precondition(&archived),
        })
        .apply(13, Some(&archived))
        .expect("restore");
        assert_eq!(restored.task_date, task.task_date);
        assert!(!restored.effectively_archived);
    }
}
