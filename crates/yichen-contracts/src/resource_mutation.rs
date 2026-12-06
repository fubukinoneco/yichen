use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::resource_stage1_pending::{invalid, validate_sha256};
use crate::{
    ContractValidationError, ResourceBoundaryKind, ResourceManagerSourceRef, ResourceTaskStage,
};

pub const RESOURCE_MUTATION_PLAN_REVISION: u64 = 1;
pub const RESOURCE_MUTATION_MAX_TARGETS: usize = 256;
pub const RESOURCE_MUTATION_MAX_SUBJECTS: usize = 4_096;
pub const RESOURCE_MUTATION_MAX_STEPS: usize = 8_192;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerMutationTargetIntent {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_resource_revision: u64,
}

impl ResourceManagerMutationTargetIntent {
    fn validate(&self) -> Result<(), ContractValidationError> {
        if self.resource_id == 0 || self.expected_resource_revision == 0 {
            return Err(invalid(
                "resource_manager_mutation.target",
                "resource identity and revision must be positive",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerMutationSplitOutputIntent {
    /// Name of the new sibling package. The desktop allocates its identity and
    /// credential name; clients never choose either authority-bearing value.
    pub container_name: String,
    pub item_ids: Vec<String>,
}

impl ResourceManagerMutationSplitOutputIntent {
    fn validate(&self) -> Result<(), ContractValidationError> {
        validate_path_component(
            "resource_manager_mutation.split_output.container_name",
            &self.container_name,
            false,
        )?;
        if self.item_ids.is_empty()
            || self.item_ids.len() > RESOURCE_MUTATION_MAX_SUBJECTS
            || !strictly_sorted_unique(&self.item_ids)
        {
            return Err(invalid(
                "resource_manager_mutation.split_output.item_ids",
                "must contain bounded sorted unique item identities",
            ));
        }
        for item_id in &self.item_ids {
            validate_id("resource_manager_mutation.split_output.item_id", item_id)?;
        }
        Ok(())
    }
}

/// Human intent accepted at the desktop trust boundary. Identity allocation,
/// source fences, owner identity, and timestamps are filled by the desktop.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResourceManagerMutationIntentOperation {
    Split {
        outputs: Vec<ResourceManagerMutationSplitOutputIntent>,
    },
    Merge {
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        destination_resource_id: u64,
        source_placements: Vec<ResourceMutationMergePlacement>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerMutationPlanRequest {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_catalog_revision: u64,
    pub targets: Vec<ResourceManagerMutationTargetIntent>,
    pub operation: ResourceManagerMutationIntentOperation,
}

impl ResourceManagerMutationPlanRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.expected_catalog_revision == 0
            || self.targets.is_empty()
            || self.targets.len() > RESOURCE_MUTATION_MAX_TARGETS
            || !strictly_sorted_unique_by_key(&self.targets, |target| target.resource_id)
        {
            return Err(invalid(
                "resource_manager_mutation.request",
                "must contain a positive catalog fence and bounded sorted targets",
            ));
        }
        for target in &self.targets {
            target.validate()?;
        }
        match &self.operation {
            ResourceManagerMutationIntentOperation::Split { outputs } => {
                if self.targets.len() != 1
                    || outputs.is_empty()
                    || outputs.len() > RESOURCE_MUTATION_MAX_TARGETS
                {
                    return Err(invalid(
                        "resource_manager_mutation.operation.split",
                        "must bind one source and at least one bounded output",
                    ));
                }
                let mut container_names = BTreeSet::new();
                let mut item_ids = BTreeSet::new();
                for output in outputs {
                    output.validate()?;
                    if !container_names.insert(output.container_name.to_lowercase())
                        || output
                            .item_ids
                            .iter()
                            .any(|item_id| !item_ids.insert(item_id))
                    {
                        return Err(invalid(
                            "resource_manager_mutation.operation.split",
                            "output containers and item ownership must be unique",
                        ));
                    }
                }
            }
            ResourceManagerMutationIntentOperation::Merge {
                destination_resource_id,
                source_placements,
            } => {
                if self.targets.len() < 2
                    || *destination_resource_id == 0
                    || !self
                        .targets
                        .iter()
                        .any(|target| target.resource_id == *destination_resource_id)
                    || source_placements.len() != self.targets.len() - 1
                    || !strictly_sorted_unique_by_key(source_placements, |placement| {
                        placement.source_resource_id
                    })
                {
                    return Err(invalid(
                        "resource_manager_mutation.operation.merge",
                        "must bind at least two resources and one selected destination",
                    ));
                }
                let expected_sources = self
                    .targets
                    .iter()
                    .filter_map(|target| {
                        (target.resource_id != *destination_resource_id)
                            .then_some(target.resource_id)
                    })
                    .collect::<Vec<_>>();
                if source_placements
                    .iter()
                    .map(|placement| placement.source_resource_id)
                    .collect::<Vec<_>>()
                    != expected_sources
                {
                    return Err(invalid(
                        "resource_manager_mutation.operation.merge.source_placements",
                        "must exactly cover the sorted non-destination targets",
                    ));
                }
                let mut child_names = BTreeSet::new();
                for placement in source_placements {
                    placement.validate()?;
                    if !child_names.insert(placement.destination_child_name.to_lowercase()) {
                        return Err(invalid(
                            "resource_manager_mutation.operation.merge.source_placements",
                            "destination child names must be unique",
                        ));
                    }
                }
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceMutationSplitOutput {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub new_resource_id: u64,
    /// One new sibling resource container. This is a single file-name
    /// component, never an arbitrary or absolute path.
    pub container_name: String,
    /// Credential name created inside the new container.
    pub credential_file_name: String,
    /// Complete resource items moved to this output. Item ownership is never
    /// inferred from display labels or from a partial descendant inventory.
    pub item_ids: Vec<String>,
}

impl ResourceMutationSplitOutput {
    fn validate(&self) -> Result<(), ContractValidationError> {
        if self.new_resource_id == 0
            || self.item_ids.is_empty()
            || self.item_ids.len() > RESOURCE_MUTATION_MAX_SUBJECTS
            || !strictly_sorted_unique(&self.item_ids)
        {
            return Err(invalid(
                "resource_mutation.split_output",
                "must contain a new identity and bounded sorted item identities",
            ));
        }
        validate_path_component(
            "resource_mutation.split_output.container_name",
            &self.container_name,
            false,
        )?;
        validate_path_component(
            "resource_mutation.split_output.credential_file_name",
            &self.credential_file_name,
            true,
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceMutationMergePlacement {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub source_resource_id: u64,
    /// Name of the child container created inside the destination resource.
    /// Keeping the old container as one child prevents silent file collisions.
    pub destination_child_name: String,
}

impl ResourceMutationMergePlacement {
    fn validate(&self) -> Result<(), ContractValidationError> {
        if self.source_resource_id == 0 {
            return Err(invalid(
                "resource_mutation.merge_placement.source_resource_id",
                "must be positive",
            ));
        }
        validate_path_component(
            "resource_mutation.merge_placement.destination_child_name",
            &self.destination_child_name,
            false,
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceMutationOperationKind {
    RemoveMissing,
    Delete,
    Split,
    Merge,
    Reindex,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResourceMutationOperation {
    RemoveMissing,
    Delete,
    Split {
        /// The source identity remains one output. Each additional output gets
        /// a distinct resource container, credential path, and resource ID.
        outputs: Vec<ResourceMutationSplitOutput>,
    },
    Merge {
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        destination_resource_id: u64,
        /// Exactly one placement for every non-destination target.
        source_placements: Vec<ResourceMutationMergePlacement>,
    },
    Reindex,
}

impl ResourceMutationOperation {
    #[must_use]
    pub const fn kind(&self) -> ResourceMutationOperationKind {
        match self {
            Self::RemoveMissing => ResourceMutationOperationKind::RemoveMissing,
            Self::Delete => ResourceMutationOperationKind::Delete,
            Self::Split { .. } => ResourceMutationOperationKind::Split,
            Self::Merge { .. } => ResourceMutationOperationKind::Merge,
            Self::Reindex => ResourceMutationOperationKind::Reindex,
        }
    }

    fn validate_for_targets(
        &self,
        targets: &[ResourceMutationTarget],
    ) -> Result<(), ContractValidationError> {
        match self {
            Self::Split { outputs } => {
                if targets.len() != 1
                    || outputs.is_empty()
                    || outputs.len() > RESOURCE_MUTATION_MAX_TARGETS
                    || !strictly_sorted_unique_by_key(outputs, |output| output.new_resource_id)
                    || outputs.iter().any(|output| {
                        output.new_resource_id == 0
                            || targets
                                .iter()
                                .any(|target| target.resource_id == output.new_resource_id)
                    })
                {
                    return Err(invalid(
                        "resource_mutation.operation.split",
                        "must bind one source and bounded sorted new resource identities",
                    ));
                }
                let mut container_names = BTreeSet::new();
                let mut item_ids = BTreeSet::new();
                for output in outputs {
                    output.validate()?;
                    if !container_names.insert(output.container_name.to_lowercase())
                        || output
                            .item_ids
                            .iter()
                            .any(|item_id| !item_ids.insert(item_id))
                    {
                        return Err(invalid(
                            "resource_mutation.operation.split",
                            "output containers and item ownership must be unique",
                        ));
                    }
                }
            }
            Self::Merge {
                destination_resource_id,
                source_placements,
            } => {
                if targets.len() < 2
                    || *destination_resource_id == 0
                    || !targets
                        .iter()
                        .any(|target| target.resource_id == *destination_resource_id)
                    || source_placements.len() != targets.len() - 1
                    || !strictly_sorted_unique_by_key(source_placements, |placement| {
                        placement.source_resource_id
                    })
                {
                    return Err(invalid(
                        "resource_mutation.operation.merge",
                        "must bind at least two resources and one selected destination",
                    ));
                }
                let expected_sources = targets
                    .iter()
                    .filter_map(|target| {
                        (target.resource_id != *destination_resource_id)
                            .then_some(target.resource_id)
                    })
                    .collect::<Vec<_>>();
                if source_placements
                    .iter()
                    .map(|placement| placement.source_resource_id)
                    .collect::<Vec<_>>()
                    != expected_sources
                {
                    return Err(invalid(
                        "resource_mutation.operation.merge",
                        "placements must cover every non-destination target exactly",
                    ));
                }
                let mut child_names = BTreeSet::new();
                for placement in source_placements {
                    placement.validate()?;
                    if !child_names.insert(placement.destination_child_name.to_lowercase()) {
                        return Err(invalid(
                            "resource_mutation.operation.merge",
                            "destination child names must be unique",
                        ));
                    }
                }
            }
            Self::RemoveMissing | Self::Delete | Self::Reindex => {}
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceMutationTarget {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_resource_revision: u64,
    pub expected_source_fence_sha256: String,
}

impl ResourceMutationTarget {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.resource_id == 0 || self.expected_resource_revision == 0 {
            return Err(invalid(
                "resource_mutation.target",
                "resource identity and revision must be positive",
            ));
        }
        validate_sha256(
            "resource_mutation.target.expected_source_fence_sha256",
            &self.expected_source_fence_sha256,
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceMutationRequest {
    pub mutation_id: String,
    pub owner_id: String,
    pub operation: ResourceMutationOperation,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_catalog_revision: u64,
    pub targets: Vec<ResourceMutationTarget>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub requested_at_unix_ms: u64,
}

impl ResourceMutationRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_id("resource_mutation.request.mutation_id", &self.mutation_id)?;
        validate_id("resource_mutation.request.owner_id", &self.owner_id)?;
        if self.expected_catalog_revision == 0
            || self.requested_at_unix_ms == 0
            || self.targets.is_empty()
            || self.targets.len() > RESOURCE_MUTATION_MAX_TARGETS
            || !strictly_sorted_unique_by_key(&self.targets, |target| target.resource_id)
        {
            return Err(invalid(
                "resource_mutation.request",
                "must contain a positive catalog fence and bounded sorted targets",
            ));
        }
        for target in &self.targets {
            target.validate()?;
        }
        self.operation.validate_for_targets(&self.targets)
    }
}

/// Current stage-owned records that a catalog mutation can invalidate. Session
/// variants represent cancellable work; review variants represent review or
/// published work. Histories are retained after the owner action completes.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResourceMutationAffectedSubject {
    Stage1Run {
        run_id: String,
        batch_id: String,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        generation: u64,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        expected_revision: u64,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        expected_control_revision: u64,
        source_fence_sha256: String,
    },
    Stage1Review {
        review_id: String,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        expected_revision: u64,
        source_fence_sha256: String,
    },
    Stage2Session {
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        session_id: u64,
        item_id: String,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        expected_revision: u64,
        source_fence_sha256: String,
    },
    Stage2Review {
        review_id: String,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        session_id: u64,
        item_id: String,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        expected_revision: u64,
        source_fence_sha256: String,
    },
    Stage2Publication {
        publication_id: String,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        session_id: u64,
        item_id: String,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        publication_revision: u64,
        source_fence_sha256: String,
    },
    Stage3Session {
        session_id: String,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        expected_revision: u64,
        source_fence_sha256: String,
    },
    Stage3Review {
        review_id: String,
        session_id: String,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        expected_revision: u64,
        source_fence_sha256: String,
    },
    Stage3ActiveCorpus {
        corpus_id: String,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        corpus_version: u64,
        session_id: String,
        source_fence_sha256: String,
    },
}

impl ResourceMutationAffectedSubject {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        match self {
            Self::Stage1Run {
                run_id,
                batch_id,
                generation,
                expected_revision,
                expected_control_revision,
                source_fence_sha256,
            } => {
                validate_id("resource_mutation.stage1_run.run_id", run_id)?;
                validate_id("resource_mutation.stage1_run.batch_id", batch_id)?;
                validate_positive_revision(*generation, *expected_revision)?;
                validate_positive_revision(1, *expected_control_revision)?;
                validate_sha256(
                    "resource_mutation.stage1_run.source_fence_sha256",
                    source_fence_sha256,
                )
            }
            Self::Stage1Review {
                review_id,
                expected_revision,
                source_fence_sha256,
            } => {
                validate_id("resource_mutation.stage1_review.review_id", review_id)?;
                validate_positive_revision(1, *expected_revision)?;
                validate_sha256(
                    "resource_mutation.stage1_review.source_fence_sha256",
                    source_fence_sha256,
                )
            }
            Self::Stage2Session {
                session_id,
                item_id,
                expected_revision,
                source_fence_sha256,
            } => validate_stage2_subject(
                *session_id,
                item_id,
                *expected_revision,
                source_fence_sha256,
            ),
            Self::Stage2Review {
                review_id,
                session_id,
                item_id,
                expected_revision,
                source_fence_sha256,
            } => {
                validate_id("resource_mutation.stage2_review.review_id", review_id)?;
                validate_stage2_subject(
                    *session_id,
                    item_id,
                    *expected_revision,
                    source_fence_sha256,
                )
            }
            Self::Stage2Publication {
                publication_id,
                session_id,
                item_id,
                publication_revision,
                source_fence_sha256,
            } => {
                validate_id(
                    "resource_mutation.stage2_publication.publication_id",
                    publication_id,
                )?;
                validate_stage2_subject(
                    *session_id,
                    item_id,
                    *publication_revision,
                    source_fence_sha256,
                )
            }
            Self::Stage3Session {
                session_id,
                expected_revision,
                source_fence_sha256,
            } => validate_stage3_subject(session_id, *expected_revision, source_fence_sha256),
            Self::Stage3Review {
                review_id,
                session_id,
                expected_revision,
                source_fence_sha256,
            } => {
                validate_id("resource_mutation.stage3_review.review_id", review_id)?;
                validate_stage3_subject(session_id, *expected_revision, source_fence_sha256)
            }
            Self::Stage3ActiveCorpus {
                corpus_id,
                corpus_version,
                session_id,
                source_fence_sha256,
            } => {
                validate_id("resource_mutation.stage3_corpus.corpus_id", corpus_id)?;
                validate_stage3_subject(session_id, *corpus_version, source_fence_sha256)
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceMutationLocalBlocker {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    pub operation: ResourceMutationOperationKind,
    pub stage: Option<ResourceTaskStage>,
    pub subject_id: Option<String>,
    pub code: String,
}

impl ResourceMutationLocalBlocker {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_id("resource_mutation.blocker.code", &self.code)?;
        if self.resource_id == 0 || self.stage.is_some() != self.subject_id.is_some() {
            return Err(invalid(
                "resource_mutation.blocker",
                "must identify one resource and either a complete stage subject or the catalog",
            ));
        }
        if let Some(subject_id) = &self.subject_id {
            validate_id("resource_mutation.blocker.subject_id", subject_id)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceMutationResourceInventory {
    pub owner_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub observed_resource_revision: u64,
    pub observed_source_fence_sha256: String,
    /// Exact catalog identity and item-to-source layout frozen into the
    /// preview. Absolute paths remain owner-scoped and are needed for a
    /// restartable filesystem transaction; no path is accepted separately at
    /// execute time.
    pub identity: ResourceMutationIdentityInventory,
    pub subjects: Vec<ResourceMutationAffectedSubject>,
    pub local_blockers: Vec<ResourceMutationLocalBlocker>,
}

impl ResourceMutationResourceInventory {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_id("resource_mutation.inventory.owner_id", &self.owner_id)?;
        if self.resource_id == 0
            || self.observed_resource_revision == 0
            || self.subjects.len() > RESOURCE_MUTATION_MAX_SUBJECTS
            || !strictly_sorted_unique(&self.subjects)
            || !strictly_sorted_unique(&self.local_blockers)
        {
            return Err(invalid(
                "resource_mutation.inventory",
                "identity, revision, subjects, or blockers are invalid",
            ));
        }
        validate_sha256(
            "resource_mutation.inventory.observed_source_fence_sha256",
            &self.observed_source_fence_sha256,
        )?;
        self.identity.validate()?;
        if self.identity.resource_id != self.resource_id {
            return Err(invalid(
                "resource_mutation.inventory.identity",
                "must describe the selected resource",
            ));
        }
        for subject in &self.subjects {
            subject.validate()?;
        }
        for blocker in &self.local_blockers {
            blocker.validate()?;
            if blocker.resource_id != self.resource_id {
                return Err(invalid(
                    "resource_mutation.inventory.local_blockers",
                    "contains a blocker for another resource",
                ));
            }
        }
        validate_stage2_publication_review_coverage(&self.subjects)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceMutationIdentityInventory {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    pub entry_id: String,
    pub package_name: String,
    pub absolute_folder_path: String,
    pub credential_absolute_path: String,
    pub credential_file_name: String,
    pub boundary_kind: ResourceBoundaryKind,
    pub items: Vec<ResourceMutationItemInventory>,
}

impl ResourceMutationIdentityInventory {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.resource_id == 0
            || self.items.len() > RESOURCE_MUTATION_MAX_SUBJECTS
            || self
                .items
                .windows(2)
                .any(|pair| pair[0].item_id >= pair[1].item_id)
        {
            return Err(invalid(
                "resource_mutation.identity_inventory",
                "identity or sorted item inventory is invalid",
            ));
        }
        validate_id(
            "resource_mutation.identity_inventory.entry_id",
            &self.entry_id,
        )?;
        validate_id(
            "resource_mutation.identity_inventory.package_name",
            &self.package_name,
        )?;
        validate_id(
            "resource_mutation.identity_inventory.absolute_folder_path",
            &self.absolute_folder_path,
        )?;
        validate_id(
            "resource_mutation.identity_inventory.credential_absolute_path",
            &self.credential_absolute_path,
        )?;
        validate_path_component(
            "resource_mutation.identity_inventory.credential_file_name",
            &self.credential_file_name,
            true,
        )?;
        for item in &self.items {
            item.validate()?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceMutationItemInventory {
    pub item_id: String,
    pub boundary_kind: Option<ResourceBoundaryKind>,
    pub source_refs: Vec<ResourceManagerSourceRef>,
}

impl ResourceMutationItemInventory {
    fn validate(&self) -> Result<(), ContractValidationError> {
        validate_id("resource_mutation.item_inventory.item_id", &self.item_id)?;
        if self.source_refs.len() > RESOURCE_MUTATION_MAX_SUBJECTS
            || self.source_refs.windows(2).any(|pair| {
                (pair[0].relative_ref.as_str(), pair[0].role.as_str())
                    >= (pair[1].relative_ref.as_str(), pair[1].role.as_str())
            })
        {
            return Err(invalid(
                "resource_mutation.item_inventory.source_refs",
                "must be bounded, sorted, and unique",
            ));
        }
        for source in &self.source_refs {
            validate_id(
                "resource_mutation.item_inventory.source_ref",
                &source.relative_ref,
            )?;
            validate_id("resource_mutation.item_inventory.source_role", &source.role)?;
        }
        Ok(())
    }
}

pub type ResourceMutationResourceImpact = ResourceMutationResourceInventory;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResourceMutationStage1OwnerAction {
    CancelRun {
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        resource_id: u64,
        run_id: String,
        batch_id: String,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        generation: u64,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        expected_revision: u64,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        expected_control_revision: u64,
        source_fence_sha256: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResourceMutationStage2OwnerAction {
    CancelSession {
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        resource_id: u64,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        session_id: u64,
        item_id: String,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        expected_revision: u64,
        source_fence_sha256: String,
    },
    MarkReviewStale {
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        resource_id: u64,
        review_id: String,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        session_id: u64,
        item_id: String,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        expected_revision: u64,
        source_fence_sha256: String,
        reason_code: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResourceMutationStage3OwnerAction {
    CancelSession {
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        resource_id: u64,
        session_id: String,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        expected_revision: u64,
        source_fence_sha256: String,
    },
    MarkReviewStale {
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        resource_id: u64,
        review_id: String,
        session_id: String,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        expected_revision: u64,
        source_fence_sha256: String,
        reason_code: String,
    },
    RetireActiveCorpus {
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        resource_id: u64,
        corpus_id: String,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        corpus_version: u64,
        session_id: String,
        source_fence_sha256: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceMutationCatalogOwnerAction {
    pub operation: ResourceMutationOperation,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_catalog_revision: u64,
    pub targets: Vec<ResourceMutationTarget>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "owner", content = "action", rename_all = "snake_case")]
pub enum ResourceMutationOwnerAction {
    Stage1(ResourceMutationStage1OwnerAction),
    Stage2(ResourceMutationStage2OwnerAction),
    Stage3(ResourceMutationStage3OwnerAction),
    Catalog(ResourceMutationCatalogOwnerAction),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceMutationPlanStep {
    pub sequence: u32,
    pub action: ResourceMutationOwnerAction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceMutationPlan {
    pub plan_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub plan_revision: u64,
    pub owner_id: String,
    pub operation: ResourceMutationOperation,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_catalog_revision: u64,
    pub targets: Vec<ResourceMutationTarget>,
    pub affected_resources: Vec<ResourceMutationResourceImpact>,
    pub blockers: Vec<ResourceMutationLocalBlocker>,
    pub steps: Vec<ResourceMutationPlanStep>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub planned_at_unix_ms: u64,
    pub plan_sha256: String,
}

impl ResourceMutationPlan {
    #[must_use]
    pub fn executable(&self) -> bool {
        self.blockers.is_empty()
    }
}

/// Path-free impact summary returned across the desktop boundary. The full
/// inventory remains server-side in the cached authoritative plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerMutationImpactSummary {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    pub package_name: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_revision: u64,
    pub item_count: u32,
    pub stage1_subject_count: u32,
    pub stage2_subject_count: u32,
    pub stage3_subject_count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerMutationPlanPreview {
    pub plan_sha256: String,
    pub operation: ResourceMutationOperation,
    pub impacts: Vec<ResourceManagerMutationImpactSummary>,
    pub blockers: Vec<ResourceMutationLocalBlocker>,
    pub executable: bool,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expires_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerMutationExecuteRequest {
    pub plan_sha256: String,
}

impl ResourceManagerMutationExecuteRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_sha256(
            "resource_manager_mutation.execute.plan_sha256",
            &self.plan_sha256,
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerMutationExecutionResult {
    pub plan_sha256: String,
    pub completed: bool,
    pub applied_step_count: u32,
    pub stopped_at_sequence: Option<u32>,
    pub error_code: Option<String>,
}

#[derive(Serialize)]
struct ResourceMutationPlanDigest<'a> {
    plan_id: &'a str,
    plan_revision: u64,
    owner_id: &'a str,
    operation: &'a ResourceMutationOperation,
    expected_catalog_revision: u64,
    targets: &'a [ResourceMutationTarget],
    affected_resources: &'a [ResourceMutationResourceImpact],
    blockers: &'a [ResourceMutationLocalBlocker],
    steps: &'a [ResourceMutationPlanStep],
    planned_at_unix_ms: u64,
}

pub fn resource_mutation_plan_sha256(
    plan: &ResourceMutationPlan,
) -> Result<String, ContractValidationError> {
    let bytes = serde_json::to_vec(&ResourceMutationPlanDigest {
        plan_id: &plan.plan_id,
        plan_revision: plan.plan_revision,
        owner_id: &plan.owner_id,
        operation: &plan.operation,
        expected_catalog_revision: plan.expected_catalog_revision,
        targets: &plan.targets,
        affected_resources: &plan.affected_resources,
        blockers: &plan.blockers,
        steps: &plan.steps,
        planned_at_unix_ms: plan.planned_at_unix_ms,
    })
    .map_err(|_| invalid("resource_mutation.plan", "cannot encode the plan digest"))?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceMutationExecuteRequest {
    pub plan: ResourceMutationPlan,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_plan_revision: u64,
    pub expected_plan_sha256: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub executed_at_unix_ms: u64,
}

impl ResourceMutationExecuteRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_sha256(
            "resource_mutation.execute.expected_plan_sha256",
            &self.expected_plan_sha256,
        )?;
        if self.expected_plan_revision != self.plan.plan_revision
            || self.expected_plan_sha256 != self.plan.plan_sha256
            || self.executed_at_unix_ms < self.plan.planned_at_unix_ms
            || resource_mutation_plan_sha256(&self.plan)? != self.plan.plan_sha256
        {
            return Err(invalid(
                "resource_mutation.execute",
                "plan revision, digest, or execution timestamp is stale",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceMutationOwnerDisposition {
    Applied,
    AlreadyApplied,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceMutationOwnerReceipt {
    pub disposition: ResourceMutationOwnerDisposition,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub resulting_revision: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub applied_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceMutationStepReceipt {
    pub sequence: u32,
    pub receipt: ResourceMutationOwnerReceipt,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceMutationExecutionResult {
    pub plan_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub plan_revision: u64,
    pub plan_sha256: String,
    pub receipts: Vec<ResourceMutationStepReceipt>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceMutationExecutionOutcome {
    pub plan_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub plan_revision: u64,
    pub plan_sha256: String,
    pub completed: bool,
    pub receipts: Vec<ResourceMutationStepReceipt>,
    pub stopped_at_sequence: Option<u32>,
    pub stopped_at_action: Option<ResourceMutationOwnerAction>,
    pub error_code: Option<String>,
}

fn validate_stage2_subject(
    session_id: u64,
    item_id: &str,
    revision: u64,
    source_fence_sha256: &str,
) -> Result<(), ContractValidationError> {
    validate_id("resource_mutation.stage2.item_id", item_id)?;
    validate_positive_revision(session_id, revision)?;
    validate_sha256(
        "resource_mutation.stage2.source_fence_sha256",
        source_fence_sha256,
    )
}

fn validate_stage3_subject(
    session_id: &str,
    revision: u64,
    source_fence_sha256: &str,
) -> Result<(), ContractValidationError> {
    validate_id("resource_mutation.stage3.session_id", session_id)?;
    validate_positive_revision(1, revision)?;
    validate_sha256(
        "resource_mutation.stage3.source_fence_sha256",
        source_fence_sha256,
    )
}

fn validate_positive_revision(identity: u64, revision: u64) -> Result<(), ContractValidationError> {
    if identity == 0 || revision == 0 {
        return Err(invalid(
            "resource_mutation.subject",
            "identity and revision must be positive",
        ));
    }
    Ok(())
}

fn validate_stage2_publication_review_coverage(
    subjects: &[ResourceMutationAffectedSubject],
) -> Result<(), ContractValidationError> {
    let reviews = subjects
        .iter()
        .filter_map(|subject| match subject {
            ResourceMutationAffectedSubject::Stage2Review {
                session_id,
                item_id,
                ..
            } => Some((*session_id, item_id.as_str())),
            _ => None,
        })
        .collect::<BTreeSet<_>>();
    if subjects.iter().any(|subject| match subject {
        ResourceMutationAffectedSubject::Stage2Publication {
            session_id,
            item_id,
            ..
        } => !reviews.contains(&(*session_id, item_id.as_str())),
        _ => false,
    }) {
        return Err(invalid(
            "resource_mutation.inventory.subjects",
            "a Stage 2 publication must be covered by its stage-owned review transition",
        ));
    }
    Ok(())
}

fn validate_id(field: &'static str, value: &str) -> Result<(), ContractValidationError> {
    if value.trim().is_empty() || value.len() > 512 || value.chars().any(char::is_control) {
        return Err(invalid(field, "must be bounded non-control text"));
    }
    Ok(())
}

fn validate_path_component(
    field: &'static str,
    value: &str,
    require_ycr: bool,
) -> Result<(), ContractValidationError> {
    let trimmed = value.trim();
    if trimmed.is_empty()
        || trimmed != value
        || value == "."
        || value == ".."
        || value.encode_utf16().count() > 255
        || value.ends_with(['.', ' '])
        || value
            .chars()
            .any(|character| character.is_control() || "<>:\"/\\|?*".contains(character))
        || (require_ycr && !value.to_ascii_lowercase().ends_with(".ycr"))
    {
        return Err(invalid(
            field,
            "must be one bounded safe file-name component",
        ));
    }
    let stem = value
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(['.', ' '])
        .to_ascii_lowercase();
    if matches!(
        stem.as_str(),
        "con"
            | "prn"
            | "aux"
            | "nul"
            | "com1"
            | "com2"
            | "com3"
            | "com4"
            | "com5"
            | "com6"
            | "com7"
            | "com8"
            | "com9"
            | "lpt1"
            | "lpt2"
            | "lpt3"
            | "lpt4"
            | "lpt5"
            | "lpt6"
            | "lpt7"
            | "lpt8"
            | "lpt9"
    ) {
        return Err(invalid(field, "must not use a reserved device name"));
    }
    Ok(())
}

fn strictly_sorted_unique<T: Ord>(values: &[T]) -> bool {
    values.windows(2).all(|window| window[0] < window[1])
}

fn strictly_sorted_unique_by_key<T, K: Ord + Copy>(values: &[T], key: impl Fn(&T) -> K) -> bool {
    values
        .windows(2)
        .all(|window| key(&window[0]) < key(&window[1]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manager_split_intent_requires_visible_cas_and_complete_sorted_item_groups() {
        let valid = ResourceManagerMutationPlanRequest {
            expected_catalog_revision: 4,
            targets: vec![ResourceManagerMutationTargetIntent {
                resource_id: 7,
                expected_resource_revision: 2,
            }],
            operation: ResourceManagerMutationIntentOperation::Split {
                outputs: vec![ResourceManagerMutationSplitOutputIntent {
                    container_name: "volume-two".to_owned(),
                    item_ids: vec!["chapter-2".to_owned(), "chapter-3".to_owned()],
                }],
            },
        };
        assert!(valid.validate().is_ok());

        let mut invalid = valid;
        let ResourceManagerMutationIntentOperation::Split { outputs } = &mut invalid.operation
        else {
            unreachable!();
        };
        outputs[0].item_ids.reverse();
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn manager_merge_intent_requires_exact_sorted_non_destination_placements() {
        let mut request = ResourceManagerMutationPlanRequest {
            expected_catalog_revision: 5,
            targets: vec![
                ResourceManagerMutationTargetIntent {
                    resource_id: 7,
                    expected_resource_revision: 2,
                },
                ResourceManagerMutationTargetIntent {
                    resource_id: 9,
                    expected_resource_revision: 3,
                },
            ],
            operation: ResourceManagerMutationIntentOperation::Merge {
                destination_resource_id: 7,
                source_placements: vec![ResourceMutationMergePlacement {
                    source_resource_id: 9,
                    destination_child_name: "source-nine".to_owned(),
                }],
            },
        };
        assert!(request.validate().is_ok());

        let ResourceManagerMutationIntentOperation::Merge {
            source_placements, ..
        } = &mut request.operation
        else {
            unreachable!();
        };
        source_placements[0].source_resource_id = 7;
        assert!(request.validate().is_err());
    }

    fn target(resource_id: u64) -> ResourceMutationTarget {
        ResourceMutationTarget {
            resource_id,
            expected_resource_revision: 3,
            expected_source_fence_sha256: format!("{resource_id:064x}"),
        }
    }

    fn identity(resource_id: u64) -> ResourceMutationIdentityInventory {
        ResourceMutationIdentityInventory {
            resource_id,
            entry_id: format!("entry-{resource_id}"),
            package_name: format!("package-{resource_id}"),
            absolute_folder_path: format!("C:/fixtures/package-{resource_id}"),
            credential_absolute_path: format!(
                "C:/fixtures/package-{resource_id}/package-{resource_id}.ycr"
            ),
            credential_file_name: format!("package-{resource_id}.ycr"),
            boundary_kind: ResourceBoundaryKind::Directory,
            items: vec![ResourceMutationItemInventory {
                item_id: format!("item-{resource_id}"),
                boundary_kind: Some(ResourceBoundaryKind::SingleFile),
                source_refs: vec![ResourceManagerSourceRef {
                    relative_ref: format!("item-{resource_id}.txt"),
                    role: "resource_boundary".to_owned(),
                }],
            }],
        }
    }

    #[test]
    fn split_and_merge_are_identity_fenced() {
        let split = ResourceMutationRequest {
            mutation_id: "mutation-split".to_owned(),
            owner_id: "owner-1".to_owned(),
            operation: ResourceMutationOperation::Split {
                outputs: vec![
                    ResourceMutationSplitOutput {
                        new_resource_id: 2,
                        container_name: "part-2".to_owned(),
                        credential_file_name: "part-2.ycr".to_owned(),
                        item_ids: vec!["item-2".to_owned()],
                    },
                    ResourceMutationSplitOutput {
                        new_resource_id: 3,
                        container_name: "part-3".to_owned(),
                        credential_file_name: "part-3.ycr".to_owned(),
                        item_ids: vec!["item-3".to_owned()],
                    },
                ],
            },
            expected_catalog_revision: 4,
            targets: vec![target(1)],
            requested_at_unix_ms: 5,
        };
        split.validate().expect("valid split");

        let mut invalid = split;
        invalid.targets.push(target(2));
        assert!(invalid.validate().is_err());

        let merge = ResourceMutationRequest {
            mutation_id: "mutation-merge".to_owned(),
            owner_id: "owner-1".to_owned(),
            operation: ResourceMutationOperation::Merge {
                destination_resource_id: 2,
                source_placements: vec![ResourceMutationMergePlacement {
                    source_resource_id: 1,
                    destination_child_name: "package-1".to_owned(),
                }],
            },
            expected_catalog_revision: 4,
            targets: vec![target(1), target(2)],
            requested_at_unix_ms: 5,
        };
        merge.validate().expect("valid merge");
    }

    #[test]
    fn publication_requires_the_stage2_review_owner_transition() {
        let publication = ResourceMutationAffectedSubject::Stage2Publication {
            publication_id: "publication-1".to_owned(),
            session_id: 4,
            item_id: "item-1".to_owned(),
            publication_revision: 1,
            source_fence_sha256: "a".repeat(64),
        };
        let mut inventory = ResourceMutationResourceInventory {
            owner_id: "owner-1".to_owned(),
            resource_id: 1,
            observed_resource_revision: 3,
            observed_source_fence_sha256: "1".repeat(64),
            identity: identity(1),
            subjects: vec![publication.clone()],
            local_blockers: Vec::new(),
        };
        assert!(inventory.validate().is_err());
        inventory.subjects = vec![
            ResourceMutationAffectedSubject::Stage2Review {
                review_id: "review-1".to_owned(),
                session_id: 4,
                item_id: "item-1".to_owned(),
                expected_revision: 2,
                source_fence_sha256: "a".repeat(64),
            },
            publication,
        ];
        inventory.subjects.sort();
        inventory.validate().expect("covered publication");
    }

    #[test]
    fn execute_request_fences_the_exact_plan_digest() {
        let target = target(1);
        let impact = ResourceMutationResourceInventory {
            owner_id: "owner-1".to_owned(),
            resource_id: 1,
            observed_resource_revision: target.expected_resource_revision,
            observed_source_fence_sha256: target.expected_source_fence_sha256.clone(),
            identity: identity(1),
            subjects: Vec::new(),
            local_blockers: Vec::new(),
        };
        let mut plan = ResourceMutationPlan {
            plan_id: "mutation-delete".to_owned(),
            plan_revision: RESOURCE_MUTATION_PLAN_REVISION,
            owner_id: "owner-1".to_owned(),
            operation: ResourceMutationOperation::Delete,
            expected_catalog_revision: 4,
            targets: vec![target.clone()],
            affected_resources: vec![impact],
            blockers: Vec::new(),
            steps: vec![ResourceMutationPlanStep {
                sequence: 1,
                action: ResourceMutationOwnerAction::Catalog(ResourceMutationCatalogOwnerAction {
                    operation: ResourceMutationOperation::Delete,
                    expected_catalog_revision: 4,
                    targets: vec![target],
                }),
            }],
            planned_at_unix_ms: 6,
            plan_sha256: String::new(),
        };
        plan.plan_sha256 = resource_mutation_plan_sha256(&plan).expect("plan digest");
        let request = ResourceMutationExecuteRequest {
            expected_plan_revision: plan.plan_revision,
            expected_plan_sha256: plan.plan_sha256.clone(),
            executed_at_unix_ms: 7,
            plan: plan.clone(),
        };
        request.validate().expect("exact digest");

        let mut tampered = request;
        tampered.plan.owner_id = "owner-2".to_owned();
        assert!(tampered.validate().is_err());
    }
}
