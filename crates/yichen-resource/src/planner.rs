use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

use getrandom::fill;
use yichen_contracts::{
    ConfirmationBinding, ConfirmationRisk, ConfirmedResourceBoundary, FileReferenceCapability,
    FileReferenceKind, ResourceBoundaryConfirmRequest, ResourceBoundaryEntryKind,
    ResourceBoundaryKind, ResourceBoundaryPreview, ResourceBoundaryPreviewItem,
    ResourceBoundaryPreviewRequest,
};
use yichen_files::{ControlledFileRegistry, FileAccessScope};

const PREVIEW_TTL_MS: u64 = 600_000;
const MAX_ACTIVE_PREVIEWS: usize = 128;

pub struct ResourceBoundaryPlanner {
    registry: Arc<ControlledFileRegistry>,
    previews: Mutex<BTreeMap<String, StoredPreview>>,
}

struct StoredPreview {
    scope: FileAccessScope,
    preview: ResourceBoundaryPreview,
}

impl ResourceBoundaryPlanner {
    #[must_use]
    pub fn new(registry: Arc<ControlledFileRegistry>) -> Self {
        Self {
            registry,
            previews: Mutex::new(BTreeMap::new()),
        }
    }

    pub fn preview(
        &self,
        request: ResourceBoundaryPreviewRequest,
        scope: &FileAccessScope,
        now_unix_ms: u64,
    ) -> Result<ResourceBoundaryPreview, ResourceBoundaryPlannerError> {
        request
            .validate()
            .map_err(|_| planner_error(ResourceBoundaryPlannerErrorKind::InvalidRequest))?;
        if now_unix_ms == 0 {
            return Err(planner_error(
                ResourceBoundaryPlannerErrorKind::InvalidRequest,
            ));
        }
        let mut items = request
            .source_reference_ids
            .iter()
            .map(|reference_id| self.preview_item(reference_id, scope, now_unix_ms))
            .collect::<Result<Vec<_>, _>>()?;
        items.sort_by(|left, right| left.source_reference_id.cmp(&right.source_reference_id));
        let boundary_kind = if items.len() > 1 {
            ResourceBoundaryKind::MultipleEntries
        } else {
            match items[0].kind {
                ResourceBoundaryEntryKind::File => ResourceBoundaryKind::SingleFile,
                ResourceBoundaryEntryKind::Directory => ResourceBoundaryKind::Directory,
                ResourceBoundaryEntryKind::Virtual => ResourceBoundaryKind::Virtual,
            }
        };
        let requires_containerization = items.len() > 1;
        let preview_id = format!("resource-boundary-{}", random_hex(16)?);
        let preview = ResourceBoundaryPreview {
            binding: ConfirmationBinding {
                plan_id: preview_id.clone(),
                plan_version: 1,
                target_type: "resource.boundary".to_owned(),
                target_id: preview_id.clone(),
                expected_revision: Some(1),
            },
            risk: if requires_containerization {
                ConfirmationRisk::Consequential
            } else {
                ConfirmationRisk::Routine
            },
            display_name: request.display_name,
            boundary_kind,
            items,
            requires_containerization,
            expires_at_unix_ms: now_unix_ms
                .checked_add(PREVIEW_TTL_MS)
                .ok_or_else(|| planner_error(ResourceBoundaryPlannerErrorKind::InvalidRequest))?,
        };
        preview
            .validate()
            .map_err(|_| planner_error(ResourceBoundaryPlannerErrorKind::InvalidRequest))?;
        let mut previews = self.state()?;
        previews.retain(|_, stored| stored.preview.expires_at_unix_ms > now_unix_ms);
        if previews.len() >= MAX_ACTIVE_PREVIEWS {
            return Err(planner_error(
                ResourceBoundaryPlannerErrorKind::CapacityReached,
            ));
        }
        previews.insert(
            preview_id,
            StoredPreview {
                scope: scope.clone(),
                preview: preview.clone(),
            },
        );
        Ok(preview)
    }

    pub fn confirm(
        &self,
        request: ResourceBoundaryConfirmRequest,
        scope: &FileAccessScope,
        now_unix_ms: u64,
    ) -> Result<ConfirmedResourceBoundary, ResourceBoundaryPlannerError> {
        request
            .validate()
            .map_err(|_| planner_error(ResourceBoundaryPlannerErrorKind::InvalidRequest))?;
        let stored = self
            .state()?
            .remove(&request.binding.plan_id)
            .ok_or_else(|| planner_error(ResourceBoundaryPlannerErrorKind::PreviewNotFound))?;
        if &stored.scope != scope {
            return Err(planner_error(
                ResourceBoundaryPlannerErrorKind::BindingMismatch,
            ));
        }
        let preview = stored.preview;
        if preview.expires_at_unix_ms <= now_unix_ms {
            return Err(planner_error(
                ResourceBoundaryPlannerErrorKind::PreviewExpired,
            ));
        }
        if preview.binding != request.binding {
            return Err(planner_error(
                ResourceBoundaryPlannerErrorKind::BindingMismatch,
            ));
        }
        let confirmed = ConfirmedResourceBoundary {
            preview_id: preview.binding.plan_id,
            display_name: preview.display_name,
            boundary_kind: preview.boundary_kind,
            source_reference_ids: preview
                .items
                .into_iter()
                .map(|item| item.source_reference_id)
                .collect(),
            requires_containerization: preview.requires_containerization,
        };
        confirmed
            .validate()
            .map_err(|_| planner_error(ResourceBoundaryPlannerErrorKind::InvalidRequest))?;
        Ok(confirmed)
    }

    pub fn clear(&self) -> Result<(), ResourceBoundaryPlannerError> {
        self.state()?.clear();
        Ok(())
    }

    fn preview_item(
        &self,
        reference_id: &str,
        scope: &FileAccessScope,
        now_unix_ms: u64,
    ) -> Result<ResourceBoundaryPreviewItem, ResourceBoundaryPlannerError> {
        let resolved = self
            .registry
            .resolve(
                reference_id,
                scope,
                FileReferenceCapability::Read,
                now_unix_ms,
            )
            .map_err(|_| planner_error(ResourceBoundaryPlannerErrorKind::ReferenceRejected))?;
        let metadata = resolved
            .as_path()
            .metadata()
            .map_err(|_| planner_error(ResourceBoundaryPlannerErrorKind::ReferenceRejected))?;
        let modified_at_unix_ms = u64::try_from(
            metadata
                .modified()
                .map_err(|_| planner_error(ResourceBoundaryPlannerErrorKind::ClockInvalid))?
                .duration_since(UNIX_EPOCH)
                .map_err(|_| planner_error(ResourceBoundaryPlannerErrorKind::ClockInvalid))?
                .as_millis(),
        )
        .map_err(|_| planner_error(ResourceBoundaryPlannerErrorKind::ClockInvalid))?;
        let display_name = resolved
            .as_path()
            .file_name()
            .and_then(|value| value.to_str())
            .ok_or_else(|| planner_error(ResourceBoundaryPlannerErrorKind::ReferenceRejected))?
            .to_owned();
        let (kind, size_bytes) = match resolved.kind() {
            FileReferenceKind::File => (ResourceBoundaryEntryKind::File, Some(metadata.len())),
            FileReferenceKind::Directory => (ResourceBoundaryEntryKind::Directory, None),
        };
        let item = ResourceBoundaryPreviewItem {
            source_reference_id: reference_id.to_owned(),
            display_name,
            kind,
            size_bytes,
            modified_at_unix_ms,
        };
        item.validate()
            .map_err(|_| planner_error(ResourceBoundaryPlannerErrorKind::ReferenceRejected))?;
        Ok(item)
    }

    fn state(
        &self,
    ) -> Result<
        std::sync::MutexGuard<'_, BTreeMap<String, StoredPreview>>,
        ResourceBoundaryPlannerError,
    > {
        self.previews
            .lock()
            .map_err(|_| planner_error(ResourceBoundaryPlannerErrorKind::StateUnavailable))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceBoundaryPlannerErrorKind {
    InvalidRequest,
    ReferenceRejected,
    CapacityReached,
    PreviewNotFound,
    PreviewExpired,
    BindingMismatch,
    ClockInvalid,
    RandomUnavailable,
    StateUnavailable,
}

pub struct ResourceBoundaryPlannerError {
    kind: ResourceBoundaryPlannerErrorKind,
}

impl ResourceBoundaryPlannerError {
    #[must_use]
    pub const fn kind(&self) -> ResourceBoundaryPlannerErrorKind {
        self.kind
    }
}

impl fmt::Debug for ResourceBoundaryPlannerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ResourceBoundaryPlannerError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for ResourceBoundaryPlannerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "YiChen resource boundary error: {:?}", self.kind)
    }
}

impl std::error::Error for ResourceBoundaryPlannerError {}

fn random_hex(byte_length: usize) -> Result<String, ResourceBoundaryPlannerError> {
    let mut bytes = vec![0_u8; byte_length];
    fill(&mut bytes)
        .map_err(|_| planner_error(ResourceBoundaryPlannerErrorKind::RandomUnavailable))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

const fn planner_error(kind: ResourceBoundaryPlannerErrorKind) -> ResourceBoundaryPlannerError {
    ResourceBoundaryPlannerError { kind }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static SEQUENCE: AtomicU64 = AtomicU64::new(1);

    fn fixture() -> (
        PathBuf,
        FileAccessScope,
        ControlledFileRegistry,
        Vec<String>,
    ) {
        let root = std::env::temp_dir().join(format!(
            "yichen-boundary-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(root.join("folder")).expect("root");
        fs::write(root.join("notes.txt"), b"notes").expect("file");
        let root = root.canonicalize().expect("canonical root");
        let scope = FileAccessScope::new("person-01".to_owned(), None).expect("scope");
        let registry = ControlledFileRegistry::default();
        let references = registry
            .register_user_selections(
                scope.clone(),
                &[root.join("notes.txt"), root.join("folder")],
                1,
                1_000_000,
            )
            .expect("selected references");
        let mut ids = references
            .into_iter()
            .map(|reference| reference.reference_id)
            .collect::<Vec<_>>();
        ids.sort();
        (root, scope, registry, ids)
    }

    #[test]
    fn multiple_selection_creates_one_consequential_boundary_without_scanning_children() {
        let (root, scope, registry, ids) = fixture();
        let planner = ResourceBoundaryPlanner::new(Arc::new(registry));
        let preview = planner
            .preview(
                ResourceBoundaryPreviewRequest {
                    source_reference_ids: ids.clone(),
                    display_name: "学习材料".to_owned(),
                },
                &scope,
                2,
            )
            .expect("preview");
        assert_eq!(preview.boundary_kind, ResourceBoundaryKind::MultipleEntries);
        assert_eq!(preview.risk, ConfirmationRisk::Consequential);
        assert!(preview.requires_containerization);
        assert_eq!(preview.items.len(), 2);
        let confirmed = planner
            .confirm(
                ResourceBoundaryConfirmRequest {
                    binding: preview.binding,
                },
                &scope,
                3,
            )
            .expect("confirm");
        assert_eq!(confirmed.source_reference_ids, ids);
        assert!(confirmed.requires_containerization);
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn binding_mismatch_consumes_the_preview_and_expired_references_are_rejected() {
        let (root, scope, registry, ids) = fixture();
        let planner = ResourceBoundaryPlanner::new(Arc::new(registry));
        let preview = planner
            .preview(
                ResourceBoundaryPreviewRequest {
                    source_reference_ids: vec![ids[0].clone()],
                    display_name: "单项资源".to_owned(),
                },
                &scope,
                2,
            )
            .expect("preview");
        let mut wrong = preview.binding.clone();
        wrong.plan_version = 2;
        assert_eq!(
            planner
                .confirm(ResourceBoundaryConfirmRequest { binding: wrong }, &scope, 3)
                .expect_err("binding mismatch")
                .kind(),
            ResourceBoundaryPlannerErrorKind::BindingMismatch
        );
        assert_eq!(
            planner
                .confirm(
                    ResourceBoundaryConfirmRequest {
                        binding: preview.binding,
                    },
                    &scope,
                    4,
                )
                .expect_err("consumed preview")
                .kind(),
            ResourceBoundaryPlannerErrorKind::PreviewNotFound
        );
        assert_eq!(
            planner
                .preview(
                    ResourceBoundaryPreviewRequest {
                        source_reference_ids: ids,
                        display_name: "过期资源".to_owned(),
                    },
                    &scope,
                    1_000_001,
                )
                .expect_err("expired reference")
                .kind(),
            ResourceBoundaryPlannerErrorKind::ReferenceRejected
        );
        fs::remove_dir_all(root).expect("cleanup");
    }
}
