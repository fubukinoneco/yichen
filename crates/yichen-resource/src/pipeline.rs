use std::collections::BTreeMap;
use std::fmt::{self, Write as _};
use std::sync::LazyLock;

use sha2::{Digest, Sha256};
use yichen_contracts::{
    ContractValidationError, RESOURCE_INDEX_PIPELINE_BATCH_SNAPSHOT_SCHEMA_VERSION,
    RESOURCE_INDEX_PIPELINE_ENTRY_NODE_ID, RESOURCE_INDEX_PIPELINE_ENTRY_OPERATION,
    RESOURCE_INDEX_PIPELINE_PROFILE_QUICK, RESOURCE_INDEX_PIPELINE_PROFILE_RESEARCH,
    RESOURCE_INDEX_PIPELINE_PROFILE_STUDY, RESOURCE_INDEX_PIPELINE_SCHEMA_VERSION,
    RESOURCE_INDEX_PIPELINE_TERMINAL_NODE_ID, RESOURCE_INDEX_PIPELINE_TERMINAL_OPERATION,
    ResourceIndexClassificationDefinition, ResourceIndexModelBindingIntent,
    ResourceIndexPipelineApplicability, ResourceIndexPipelineBatchSnapshot,
    ResourceIndexPipelineCatalog, ResourceIndexPipelineCategory, ResourceIndexPipelineCompiledPlan,
    ResourceIndexPipelineDataKind, ResourceIndexPipelineDefinition, ResourceIndexPipelineEdge,
    ResourceIndexPipelineEvidenceRequirement, ResourceIndexPipelineFieldCardinality,
    ResourceIndexPipelineFieldContract, ResourceIndexPipelineFieldProducer,
    ResourceIndexPipelineFieldScope, ResourceIndexPipelineFieldValueType,
    ResourceIndexPipelineJsonObjectContract, ResourceIndexPipelineJsonObjectPropertyContract,
    ResourceIndexPipelineNode, ResourceIndexPipelineNodeKind, ResourceIndexPipelinePort,
    ResourceIndexPipelineProfile, ResourceIndexPipelineRole, ResourceIndexPipelineUnknownPolicy,
};

#[cfg(test)]
use yichen_contracts::RESOURCE_INDEX_PIPELINE_MAX_FIELDS_PER_NODE;

pub const RESOURCE_INDEX_PIPELINE_CATALOG_GENERATION: u64 = 4;

/// The first-stage identity sheet is deliberately classification-independent.
/// Every resource item receives this same compact set before the model chooses
/// a classification. Classification-specific enrichment belongs to later
/// stages and must not grow this catalog implicitly.
#[must_use]
pub fn builtin_stage1_identity_field_definitions() -> Vec<ResourceIndexPipelineFieldContract> {
    let item_scope = ResourceIndexPipelineFieldScope::ResourceItem;
    let uncertain = ResourceIndexPipelineUnknownPolicy::Allowed;
    let evidence = ResourceIndexPipelineEvidenceRequirement::Optional;
    vec![
        llm_field(
            "identity.original_title",
            "原名",
            "当前资源身份或当前版本在原始语言中正式使用的名称。",
            "格式为一个字符串。翻译名、简称、旧称与本地文件名不得混入；资源本身没有文字标题时判为暂无，不要虚构文字标题。",
            ResourceIndexPipelineFieldValueType::Text,
            false,
            item_scope,
            uncertain,
            evidence,
            &["已经退出当前使用的历史完整名称应填写到旧称。"],
            &[],
        ),
        optional_stage1_object_field(
            "identity.translated_titles",
            "官方、民间正式翻译名（多语言）",
            "当前资源在不同语言或地区使用的官方正式译名或稳定通行的民间正式译名。",
            "格式为对象数组，每项为 {name, language, translation_kind}。translation_kind 只能是官方正式译名或民间正式译名；不收录临时直译、机器翻译、简称或旧称。",
            vec![
                object_property(
                    "name",
                    "名称",
                    "该语言或地区实际使用的完整翻译名称。",
                    "保留正式写法。",
                    ResourceIndexPipelineFieldValueType::Text,
                    false,
                    true,
                ),
                object_property(
                    "language",
                    "语言",
                    "该名称对应的语言或地区。",
                    "使用清楚、稳定的语言或地区名称。",
                    ResourceIndexPipelineFieldValueType::Text,
                    false,
                    true,
                ),
                object_property(
                    "translation_kind",
                    "翻译性质",
                    "官方正式译名或民间正式译名。",
                    "只填写“官方正式译名”或“民间正式译名”。",
                    ResourceIndexPipelineFieldValueType::Text,
                    false,
                    true,
                ),
            ],
        ),
        optional_stage1_object_field(
            "identity.short_or_former_titles",
            "简称、旧称",
            "当前资源稳定使用的简称，或已经退出当前使用的历史完整名称。",
            "格式为对象数组，每项为 {name, name_kind, language?}。name_kind 只能是简称或旧称；不要把完整翻译名放进简称。",
            vec![
                object_property(
                    "name",
                    "名称",
                    "简称或旧称原文。",
                    "保留实际写法。",
                    ResourceIndexPipelineFieldValueType::Text,
                    false,
                    true,
                ),
                object_property(
                    "name_kind",
                    "名称类型",
                    "该名称是简称还是旧称。",
                    "只填写“简称”或“旧称”。",
                    ResourceIndexPipelineFieldValueType::Text,
                    false,
                    true,
                ),
                object_property(
                    "language",
                    "语言",
                    "该名称对应的语言或地区；无法确定时可以省略。",
                    "使用清楚、稳定的语言或地区名称。",
                    ResourceIndexPipelineFieldValueType::Text,
                    false,
                    false,
                ),
            ],
        ),
        llm_object_field(
            "identity.responsible_entities",
            "创作者、责任主体及角色",
            "直接参与创作、开发、出版、发行或表演的个人或机构及其角色。",
            "格式为对象数组，每项为 {name, role}。姓名或机构名必须和角色绑定；没有可靠署名时判为暂无，不要猜测。",
            true,
            item_scope,
            uncertain,
            evidence,
            &["只记录与当前实体和版本直接相关的责任主体。"],
            &[],
            false,
            vec![
                object_property(
                    "name",
                    "名称",
                    "个人或机构的正式名称。",
                    "保留来源中的规范写法。",
                    ResourceIndexPipelineFieldValueType::Text,
                    false,
                    true,
                ),
                object_property(
                    "role",
                    "角色",
                    "该主体对当前资源承担的直接责任。",
                    "填写来源明确给出的直接责任角色。",
                    ResourceIndexPipelineFieldValueType::Text,
                    false,
                    true,
                ),
            ],
        ),
        optional_stage1_text_field(
            "identity.edition_or_version",
            "版本、版次或发行版本",
            "用于区分当前资源身份的公开版本、版次或发行版本。",
            "格式为一个字符串，按公开写法填写。无法确认当前包对应版本时判为暂无，不依据文件修改日期猜测。",
        ),
        optional_stage1_text_field(
            "identity.release_time",
            "发行、出版或公开时间",
            "当前版本首次发行、出版或公开的时间。",
            "格式为一个字符串，只使用实际已知精度：YYYY、YYYY-MM 或 YYYY-MM-DD；不补造缺失的月日。",
        ),
        optional_stage1_object_field(
            "identity.parent_works",
            "所属作品、系列或企划",
            "直接帮助确认当前身份的所属作品、系列、企划、丛书、专辑或卷次。",
            "格式为对象数组，每项为 {object_name, relation}。只记录直接帮助确认身份的所属关系，不把本地父目录当作事实。",
            vec![
                object_property(
                    "object_name",
                    "对象名称",
                    "上级作品、系列或企划的正式名称。",
                    "保留正式写法。",
                    ResourceIndexPipelineFieldValueType::Text,
                    false,
                    true,
                ),
                object_property(
                    "relation",
                    "关系",
                    "当前资源与该对象的直接身份关系。",
                    "填写来源明确给出的直接身份关系。",
                    ResourceIndexPipelineFieldValueType::Text,
                    false,
                    true,
                ),
            ],
        ),
        optional_stage1_object_field(
            "identity.stable_identifiers",
            "稳定公开标识",
            "外部公开体系为当前版本分配的稳定标识。",
            "格式为对象数组，每项为 {identifier_type, identifier_value}。保留公开原文，不创建内部编号，也不混入其他版本的标识。",
            vec![
                object_property(
                    "identifier_type",
                    "标识类型",
                    "公开标识的类型。",
                    "填写公开体系使用的标识类型原文。",
                    ResourceIndexPipelineFieldValueType::Text,
                    false,
                    true,
                ),
                object_property(
                    "identifier_value",
                    "标识值",
                    "当前版本的公开标识原文。",
                    "原样保存，不自行改写。",
                    ResourceIndexPipelineFieldValueType::Text,
                    false,
                    true,
                ),
            ],
        ),
    ]
}

fn optional_stage1_text_field(
    field_id: &str,
    display_name: &str,
    explanation: &str,
    filling_requirement: &str,
) -> ResourceIndexPipelineFieldContract {
    let mut field = llm_field(
        field_id,
        display_name,
        explanation,
        filling_requirement,
        ResourceIndexPipelineFieldValueType::Text,
        false,
        ResourceIndexPipelineFieldScope::ResourceItem,
        ResourceIndexPipelineUnknownPolicy::Allowed,
        ResourceIndexPipelineEvidenceRequirement::Optional,
        &[],
        &[],
    );
    field.minimum_values = 0;
    field
}

fn optional_stage1_object_field(
    field_id: &str,
    display_name: &str,
    explanation: &str,
    filling_requirement: &str,
    properties: Vec<ResourceIndexPipelineJsonObjectPropertyContract>,
) -> ResourceIndexPipelineFieldContract {
    let mut field = llm_object_field(
        field_id,
        display_name,
        explanation,
        filling_requirement,
        true,
        ResourceIndexPipelineFieldScope::ResourceItem,
        ResourceIndexPipelineUnknownPolicy::Allowed,
        ResourceIndexPipelineEvidenceRequirement::Optional,
        &[],
        &[],
        false,
        properties,
    );
    field.minimum_values = 0;
    field
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceIndexPipelineCompileErrorKind {
    Contract,
    UnknownOperation,
    OperationKindMismatch,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceIndexPipelineCompileError {
    kind: ResourceIndexPipelineCompileErrorKind,
    pipeline_id: Option<String>,
    node_id: Option<String>,
    operation: Option<String>,
}

impl ResourceIndexPipelineCompileError {
    #[must_use]
    pub const fn kind(&self) -> ResourceIndexPipelineCompileErrorKind {
        self.kind
    }

    #[must_use]
    pub fn pipeline_id(&self) -> Option<&str> {
        self.pipeline_id.as_deref()
    }

    #[must_use]
    pub fn node_id(&self) -> Option<&str> {
        self.node_id.as_deref()
    }

    #[must_use]
    pub fn operation(&self) -> Option<&str> {
        self.operation.as_deref()
    }
}

impl fmt::Display for ResourceIndexPipelineCompileError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "resource index pipeline compile error: {:?}",
            self.kind
        )
    }
}

impl std::error::Error for ResourceIndexPipelineCompileError {}

impl From<ContractValidationError> for ResourceIndexPipelineCompileError {
    fn from(_: ContractValidationError) -> Self {
        Self {
            kind: ResourceIndexPipelineCompileErrorKind::Contract,
            pipeline_id: None,
            node_id: None,
            operation: None,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct ResourceIndexPipelineOperationRegistry {
    operations: BTreeMap<String, ResourceIndexPipelineNodeKind>,
}

impl ResourceIndexPipelineOperationRegistry {
    pub fn register(
        &mut self,
        operation: impl Into<String>,
        kind: ResourceIndexPipelineNodeKind,
    ) -> Result<(), &'static str> {
        let operation = operation.into();
        if operation.is_empty() {
            return Err("resource.index_pipeline_operation_duplicate");
        }
        if let Some(existing) = self.operations.get(&operation) {
            return if *existing == kind {
                Ok(())
            } else {
                Err("resource.index_pipeline_operation_kind_conflict")
            };
        }
        self.operations.insert(operation, kind);
        Ok(())
    }

    #[must_use]
    pub fn operation_kind(&self, operation: &str) -> Option<ResourceIndexPipelineNodeKind> {
        self.operations.get(operation).copied()
    }
}

const BUILTIN_PACKAGE_ID: &str = "resource.index.builtin";
const BUILTIN_PACKAGE_VERSION: u16 = 2;
const QUICK_PROFILE_ID: &str = RESOURCE_INDEX_PIPELINE_PROFILE_QUICK;
const STUDY_PROFILE_ID: &str = RESOURCE_INDEX_PIPELINE_PROFILE_STUDY;
const RESEARCH_PROFILE_ID: &str = RESOURCE_INDEX_PIPELINE_PROFILE_RESEARCH;
const MATERIALIZE_TEXT_ARTIFACTS_NODE_ID: &str = "materialize_text_artifacts";
const MATERIALIZE_TEXT_ARTIFACTS_OPERATION: &str = "resource.index.materialize_text_artifacts";

static BUILTIN_PIPELINE_CATALOG: LazyLock<ResourceIndexPipelineCatalog> = LazyLock::new(|| {
    compile_resource_index_pipeline_catalog(
        RESOURCE_INDEX_PIPELINE_CATALOG_GENERATION,
        builtin_pipeline_definitions(),
    )
    .expect("built-in pipeline catalog must compile")
});

#[must_use]
pub fn resource_index_pipeline_catalog() -> ResourceIndexPipelineCatalog {
    BUILTIN_PIPELINE_CATALOG.clone()
}

fn builtin_pipeline_definitions() -> Vec<ResourceIndexPipelineDefinition> {
    vec![
        published_root_pipeline(),
        document_pipeline(),
        game_pipeline(),
        image_pipeline(),
        music_pipeline(),
        software_pipeline(),
        video_pipeline(),
    ]
}

#[cfg(test)]
pub(crate) fn budget_test_item_pipeline(
    llm_node_count: usize,
    published_field_count: usize,
) -> ResourceIndexPipelineDefinition {
    use ResourceIndexPipelineDataKind::{ResolvedResourceItems, ResourceItemSemanticIndex};

    assert!(llm_node_count > 0);
    let published_field_count = published_field_count.max(llm_node_count);
    assert!(published_field_count <= llm_node_count * RESOURCE_INDEX_PIPELINE_MAX_FIELDS_PER_NODE);
    let entry_node_id = "budget_entry";
    let terminal_node_id = "budget_terminal";
    let mut nodes = vec![node(
        entry_node_id,
        ResourceIndexPipelineNodeKind::Script,
        "Read budget fixture",
        "Provide one typed input for the compile-budget fixture.",
        "resource.index.probe_document_local_facts",
        vec![port("resolved_items", ResolvedResourceItems, false)],
        vec![port("semantic_index", ResourceItemSemanticIndex, true)],
        &[],
        &[],
        vec![],
    )];
    let mut edges = Vec::with_capacity(llm_node_count * 2);
    let mut remaining_fields = published_field_count;
    for index in 0..llm_node_count {
        let node_id = format!("budget_llm_{index:02}");
        let remaining_nodes = llm_node_count - index;
        let node_field_count = (remaining_fields - (remaining_nodes - 1))
            .min(RESOURCE_INDEX_PIPELINE_MAX_FIELDS_PER_NODE);
        let first_field = published_field_count - remaining_fields;
        let fields = (first_field..first_field + node_field_count)
            .map(|field_index| {
                llm_field(
                    &format!("budget.field_{field_index:03}"),
                    "Budget field",
                    "A deterministic field used only to prove the compiled publication bound.",
                    "Return one bounded value without external evidence.",
                    ResourceIndexPipelineFieldValueType::Text,
                    false,
                    ResourceIndexPipelineFieldScope::ResourceItem,
                    ResourceIndexPipelineUnknownPolicy::Allowed,
                    ResourceIndexPipelineEvidenceRequirement::None,
                    &[],
                    &[],
                )
            })
            .collect();
        nodes.push(node(
            &node_id,
            ResourceIndexPipelineNodeKind::Llm,
            "Budget LLM step",
            "Exercise the paid-work and publication-field compiler limits.",
            "resource.index.summarize_document_basics",
            vec![port("semantic_index", ResourceItemSemanticIndex, false)],
            vec![port("semantic_output", ResourceItemSemanticIndex, false)],
            &[],
            &[],
            fields,
        ));
        edges.push(edge(
            entry_node_id,
            "semantic_index",
            &node_id,
            "semantic_index",
        ));
        edges.push(edge(
            &node_id,
            "semantic_output",
            terminal_node_id,
            "semantic_outputs",
        ));
        remaining_fields -= node_field_count;
    }
    nodes.push(node(
        terminal_node_id,
        ResourceIndexPipelineNodeKind::Policy,
        "Validate budget fixture",
        "Close the compile-budget fixture without commit authority.",
        "resource.index.validate_document_item",
        vec![port("semantic_outputs", ResourceItemSemanticIndex, true)],
        vec![port("validated_item", ResourceItemSemanticIndex, false)],
        &[],
        &[],
        vec![],
    ));
    definition(
        "user.resource.pipeline.budget_test",
        ResourceIndexPipelineRole::ResourceItem,
        ResourceIndexPipelineCategory::DocumentText,
        applicability(
            "resource.budget_test",
            "Budget test",
            "A test-only item pipeline for compile and registry budget rejection.",
        ),
        "Budget test pipeline",
        "Exercise hard execution and field publication limits before activation.",
        entry_node_id,
        terminal_node_id,
        nodes,
        edges,
    )
}

#[must_use]
pub fn builtin_resource_index_operation_registry() -> ResourceIndexPipelineOperationRegistry {
    let mut registry = ResourceIndexPipelineOperationRegistry::default();
    for definition in builtin_pipeline_definitions() {
        for node in definition.nodes {
            registry
                .register(node.operation, node.kind)
                .expect("built-in operation kinds must be consistent");
        }
    }
    registry
}

/// Freezes the exact executable plans accepted by one batch. The snapshot is
/// self-contained so later registry generations cannot alter resumed work.
pub fn resource_index_pipeline_batch_snapshot(
    profile_id: &str,
) -> Result<ResourceIndexPipelineBatchSnapshot, &'static str> {
    resource_index_pipeline_batch_snapshot_from_catalog(
        &resource_index_pipeline_catalog(),
        profile_id,
    )
}

/// Freezes any validated active catalog, including future user-published
/// definitions. Registration remains a separate concern; execution never
/// reaches around the catalog supplied by that registry.
pub fn resource_index_pipeline_batch_snapshot_from_catalog(
    catalog: &ResourceIndexPipelineCatalog,
    profile_id: &str,
) -> Result<ResourceIndexPipelineBatchSnapshot, &'static str> {
    if !matches!(
        profile_id,
        RESOURCE_INDEX_PIPELINE_PROFILE_QUICK
            | RESOURCE_INDEX_PIPELINE_PROFILE_STUDY
            | RESOURCE_INDEX_PIPELINE_PROFILE_RESEARCH
    ) {
        return Err("resource.index_pipeline_profile_invalid");
    }
    catalog
        .validate()
        .map_err(|_| "resource.index_pipeline_catalog_invalid")?;
    let mut roots = catalog.compiled_plans.iter().filter(|plan| {
        plan.profile_id == profile_id && plan.role == ResourceIndexPipelineRole::PublishedRoot
    });
    let root_plan = roots
        .next()
        .cloned()
        .ok_or("resource.index_pipeline_root_missing")?;
    if roots.next().is_some() {
        return Err("resource.index_pipeline_root_ambiguous");
    }
    let mut active_by_classification =
        BTreeMap::<String, &ResourceIndexPipelineCompiledPlan>::new();
    for plan in catalog.compiled_plans.iter().filter(|plan| {
        plan.profile_id == profile_id && plan.role == ResourceIndexPipelineRole::ResourceItem
    }) {
        active_by_classification
            .entry(plan.classification_id.clone())
            .and_modify(|active| {
                if compiled_plan_is_more_active(plan, active) {
                    *active = plan;
                }
            })
            .or_insert(plan);
    }
    let mut item_plans = active_by_classification
        .into_values()
        .cloned()
        .collect::<Vec<_>>();
    item_plans.sort_by(compare_compiled_plans);
    let mut classification_definitions = item_plans
        .iter()
        .map(|plan| ResourceIndexClassificationDefinition {
            classification_id: plan.classification_id.clone(),
            display_name: if plan.display_name.trim().is_empty() {
                plan.classification_id.clone()
            } else {
                plan.display_name.clone()
            },
            explanation: if plan.classification_description.trim().is_empty() {
                format!("Registered classification pipeline {}", plan.pipeline_id)
            } else {
                plan.classification_description.clone()
            },
        })
        .collect::<Vec<_>>();
    classification_definitions
        .sort_by(|left, right| left.classification_id.cmp(&right.classification_id));
    let snapshot = ResourceIndexPipelineBatchSnapshot {
        schema_version: RESOURCE_INDEX_PIPELINE_BATCH_SNAPSHOT_SCHEMA_VERSION,
        catalog_generation: catalog.generation,
        profile_id: profile_id.to_owned(),
        stage1_task_timeout_seconds: yichen_contracts::RESOURCE_STAGE1_TASK_TIMEOUT_DEFAULT_SECONDS,
        classification_definitions,
        root_plan,
        item_plans,
    };
    snapshot
        .validate()
        .map_err(|_| "resource.index_pipeline_snapshot_invalid")?;
    Ok(snapshot)
}

/// Active selection is version-first and independent from registry filename
/// order. Equal versions prefer the lexicographically smallest stable package
/// and pipeline identity so an accidental equal-version definition cannot
/// silently displace an existing plan.
fn compiled_plan_is_more_active(
    candidate: &ResourceIndexPipelineCompiledPlan,
    current: &ResourceIndexPipelineCompiledPlan,
) -> bool {
    candidate.pipeline_version > current.pipeline_version
        || candidate.pipeline_version == current.pipeline_version
            && (candidate.package_version > current.package_version
                || candidate.package_version == current.package_version
                    && (&candidate.package_id, &candidate.pipeline_id)
                        < (&current.package_id, &current.pipeline_id))
}

pub fn compile_resource_index_pipeline_catalog(
    generation: u64,
    pipelines: Vec<ResourceIndexPipelineDefinition>,
) -> Result<ResourceIndexPipelineCatalog, ResourceIndexPipelineCompileError> {
    compile_resource_index_pipeline_catalog_with_operations(
        generation,
        pipelines,
        &builtin_resource_index_operation_registry(),
    )
}

pub fn compile_resource_index_pipeline_catalog_with_operations(
    generation: u64,
    mut pipelines: Vec<ResourceIndexPipelineDefinition>,
    operations: &ResourceIndexPipelineOperationRegistry,
) -> Result<ResourceIndexPipelineCatalog, ResourceIndexPipelineCompileError> {
    for pipeline in &pipelines {
        for node in &pipeline.nodes {
            let Some(kind) = operations.operation_kind(&node.operation) else {
                return Err(ResourceIndexPipelineCompileError {
                    kind: ResourceIndexPipelineCompileErrorKind::UnknownOperation,
                    pipeline_id: Some(pipeline.pipeline_id.clone()),
                    node_id: Some(node.node_id.clone()),
                    operation: Some(node.operation.clone()),
                });
            };
            if kind != node.kind {
                return Err(ResourceIndexPipelineCompileError {
                    kind: ResourceIndexPipelineCompileErrorKind::OperationKindMismatch,
                    pipeline_id: Some(pipeline.pipeline_id.clone()),
                    node_id: Some(node.node_id.clone()),
                    operation: Some(node.operation.clone()),
                });
            }
        }
    }
    pipelines.sort_by(compare_pipeline_definitions);
    let mut compiled_plans = Vec::new();
    for pipeline in &pipelines {
        for profile in &pipeline.profiles {
            compiled_plans.push(seal_compiled_plan(
                pipeline.compile_for_profile(&profile.profile_id)?,
            ));
        }
    }
    compiled_plans.sort_by(compare_compiled_plans);
    let catalog = ResourceIndexPipelineCatalog {
        generation,
        pipelines,
        compiled_plans,
        registry_diagnostics: Vec::new(),
    };
    catalog.validate()?;
    Ok(catalog)
}

fn published_root_pipeline() -> ResourceIndexPipelineDefinition {
    use ResourceIndexPipelineDataKind::{
        FolderSnapshot, IndexCommitReceipt, ResolvedResourceItems, ResourceItemCandidates,
        ResourceItemSemanticIndex, ResourcePackageSemanticIndex, ResourceRootReference,
        ValidatedIndexDocument,
    };

    definition(
        "resource.index_pipeline.root",
        ResourceIndexPipelineRole::PublishedRoot,
        ResourceIndexPipelineCategory::DocumentText,
        applicability(
            "resource.package",
            "Resource package root",
            "Classifies resource items, dispatches registered item pipelines, aggregates one package, and owns the only credential commit boundary.",
        ),
        "Resource package root",
        "Compile one package-level plan that dispatches heterogeneous resource items without treating a mixed package as one semantic resource type.",
        RESOURCE_INDEX_PIPELINE_ENTRY_NODE_ID,
        RESOURCE_INDEX_PIPELINE_TERMINAL_NODE_ID,
        vec![
            node(
                RESOURCE_INDEX_PIPELINE_ENTRY_NODE_ID,
                ResourceIndexPipelineNodeKind::Script,
                "Read folder snapshot",
                "Read the authorized folder structure and source marker without semantic interpretation.",
                RESOURCE_INDEX_PIPELINE_ENTRY_OPERATION,
                vec![port("resource_root", ResourceRootReference, false)],
                vec![port("folder_snapshot", FolderSnapshot, true)],
                &[],
                &[],
                vec![],
            ),
            node(
                "build_item_candidates",
                ResourceIndexPipelineNodeKind::Script,
                "Build item candidates",
                "Create deterministic candidate groups from paths, archives, manifests, and adjacent media.",
                "resource.index.build_item_candidates",
                vec![port("folder_snapshot", FolderSnapshot, false)],
                vec![port("item_candidates", ResourceItemCandidates, false)],
                &["local_facts"],
                &[],
                vec![],
            ),
            node(
                "classify_and_resolve_items",
                ResourceIndexPipelineNodeKind::Llm,
                "Classify and resolve items",
                "Choose extensible classification IDs and item boundaries; unresolved cases remain explicit instead of becoming a mixed semantic type.",
                "resource.index.classify_and_resolve_items",
                vec![port("item_candidates", ResourceItemCandidates, false)],
                vec![port("resolved_items", ResolvedResourceItems, true)],
                &[
                    "resource_classification",
                    "local_small_model_compatible",
                    "stage_fact_compatibility",
                ],
                &[],
                vec![
                    llm_field(
                        "classification.id",
                        "Classification ID",
                        "The registered logical resource type selected for one resource item.",
                        "Return one stable registry ID supported by evidence in the candidate facts; when uncertain, return the registered unknown value instead of inventing a type.",
                        ResourceIndexPipelineFieldValueType::Text,
                        false,
                        ResourceIndexPipelineFieldScope::ResourceItem,
                        ResourceIndexPipelineUnknownPolicy::RequiredWhenUnverified,
                        ResourceIndexPipelineEvidenceRequirement::None,
                        &["The value must be suitable for registry dispatch."],
                        &[],
                    ),
                    llm_field(
                        "classification.confidence",
                        "Classification confidence",
                        "A bounded confidence score for the selected logical resource type.",
                        "Return a decimal from zero through one based only on candidate and local facts; do not turn confidence into a fabricated probability.",
                        ResourceIndexPipelineFieldValueType::Decimal,
                        false,
                        ResourceIndexPipelineFieldScope::ResourceItem,
                        ResourceIndexPipelineUnknownPolicy::Forbidden,
                        ResourceIndexPipelineEvidenceRequirement::None,
                        &["The value must be between 0 and 1."],
                        &[],
                    ),
                    llm_field(
                        "classification.reason",
                        "Classification reason",
                        "A short explanation of which observable facts support the classification.",
                        "Mention the decisive file, directory, manifest, or media facts; do not add web claims at this local classification stage.",
                        ResourceIndexPipelineFieldValueType::Text,
                        false,
                        ResourceIndexPipelineFieldScope::ResourceItem,
                        ResourceIndexPipelineUnknownPolicy::Allowed,
                        ResourceIndexPipelineEvidenceRequirement::None,
                        &["Keep the reason concise and auditable."],
                        &[],
                    ),
                ],
            ),
            node(
                "dispatch_item_pipelines",
                ResourceIndexPipelineNodeKind::Policy,
                "Dispatch item pipelines",
                "Resolve classification and selected depth to one registered item-pipeline version without invoking or choosing a model itself.",
                "resource.index.dispatch_item_pipelines",
                vec![port("resolved_items", ResolvedResourceItems, false)],
                vec![port("item_semantic_index", ResourceItemSemanticIndex, true)],
                &["pipeline_registry"],
                &[],
                vec![],
            ),
            node(
                "aggregate_package_semantics",
                ResourceIndexPipelineNodeKind::Llm,
                "Aggregate package semantics",
                "Summarize validated item results once while preserving item boundaries and provenance.",
                "resource.index.aggregate_package_semantics",
                vec![port(
                    "item_semantic_index",
                    ResourceItemSemanticIndex,
                    false,
                )],
                vec![port(
                    "package_semantic_index",
                    ResourcePackageSemanticIndex,
                    false,
                )],
                &["semantic_aggregation"],
                &[],
                vec![
                    llm_field(
                        "package.summary",
                        "Package summary",
                        "A concise description of the package as a collection of its resolved resource items.",
                        "Summarize item relationships without flattening distinct works into one item or repeating raw file facts.",
                        ResourceIndexPipelineFieldValueType::LongText,
                        false,
                        ResourceIndexPipelineFieldScope::ResourcePackage,
                        ResourceIndexPipelineUnknownPolicy::Allowed,
                        ResourceIndexPipelineEvidenceRequirement::Optional,
                        &["Preserve item boundaries in the wording."],
                        &[],
                    ),
                    llm_field(
                        "package.research_notes",
                        "Package research notes",
                        "A provenance-oriented account of uncertain relationships between package items.",
                        "State conflicts and unresolved relationships explicitly; never merge independent evidence chains.",
                        ResourceIndexPipelineFieldValueType::LongText,
                        false,
                        ResourceIndexPipelineFieldScope::ResourcePackage,
                        ResourceIndexPipelineUnknownPolicy::RequiredWhenUnverified,
                        ResourceIndexPipelineEvidenceRequirement::Required,
                        &["Every factual relationship must retain an item or evidence reference."],
                        &[RESEARCH_PROFILE_ID],
                    ),
                ],
            ),
            node(
                MATERIALIZE_TEXT_ARTIFACTS_NODE_ID,
                ResourceIndexPipelineNodeKind::Script,
                "Materialize text artifacts",
                "Move reviews, reception records, analysis, and long-form synthesis into identity-scoped YCR text artifacts before staging. The durable index keeps only bounded artifact titles, leads, and opaque references; this typed boundary never fabricates semantic field values.",
                MATERIALIZE_TEXT_ARTIFACTS_OPERATION,
                vec![port(
                    "package_semantic_index",
                    ResourcePackageSemanticIndex,
                    false,
                )],
                vec![port(
                    "artifact_backed_package_semantic_index",
                    ResourcePackageSemanticIndex,
                    false,
                )],
                &[
                    "artifact_reference_projection",
                    "text_artifact_materialization",
                    "ycr_managed_content",
                ],
                &[],
                vec![],
            ),
            node(
                "validate_and_stage_index",
                ResourceIndexPipelineNodeKind::Policy,
                "Validate and stage index",
                "Validate field contracts, item IDs, provenance, source fencing, and exactly one complete staged document.",
                "resource.index.validate_and_stage",
                vec![
                    port("folder_snapshot", FolderSnapshot, false),
                    port("resolved_items", ResolvedResourceItems, false),
                    port("item_semantic_index", ResourceItemSemanticIndex, false),
                    port(
                        "package_semantic_index",
                        ResourcePackageSemanticIndex,
                        false,
                    ),
                ],
                vec![port("validated_index", ValidatedIndexDocument, false)],
                &["schema_validation", "source_fence"],
                &[],
                vec![],
            ),
            node(
                RESOURCE_INDEX_PIPELINE_TERMINAL_NODE_ID,
                ResourceIndexPipelineNodeKind::Commit,
                "Commit index package",
                "Compare the frozen source and credential revisions, validate a temporary package, and atomically replace the credential once.",
                RESOURCE_INDEX_PIPELINE_TERMINAL_OPERATION,
                vec![port("validated_index", ValidatedIndexDocument, false)],
                vec![port("commit_receipt", IndexCommitReceipt, false)],
                &["atomic_commit"],
                &[],
                vec![],
            ),
        ],
        vec![
            edge(
                RESOURCE_INDEX_PIPELINE_ENTRY_NODE_ID,
                "folder_snapshot",
                "build_item_candidates",
                "folder_snapshot",
            ),
            edge(
                RESOURCE_INDEX_PIPELINE_ENTRY_NODE_ID,
                "folder_snapshot",
                "validate_and_stage_index",
                "folder_snapshot",
            ),
            edge(
                "build_item_candidates",
                "item_candidates",
                "classify_and_resolve_items",
                "item_candidates",
            ),
            edge(
                "classify_and_resolve_items",
                "resolved_items",
                "dispatch_item_pipelines",
                "resolved_items",
            ),
            edge(
                "classify_and_resolve_items",
                "resolved_items",
                "validate_and_stage_index",
                "resolved_items",
            ),
            edge(
                "dispatch_item_pipelines",
                "item_semantic_index",
                "aggregate_package_semantics",
                "item_semantic_index",
            ),
            edge(
                "dispatch_item_pipelines",
                "item_semantic_index",
                "validate_and_stage_index",
                "item_semantic_index",
            ),
            edge(
                "aggregate_package_semantics",
                "package_semantic_index",
                MATERIALIZE_TEXT_ARTIFACTS_NODE_ID,
                "package_semantic_index",
            ),
            edge(
                MATERIALIZE_TEXT_ARTIFACTS_NODE_ID,
                "artifact_backed_package_semantic_index",
                "validate_and_stage_index",
                "package_semantic_index",
            ),
            edge(
                "validate_and_stage_index",
                "validated_index",
                RESOURCE_INDEX_PIPELINE_TERMINAL_NODE_ID,
                "validated_index",
            ),
        ],
    )
}

fn document_pipeline() -> ResourceIndexPipelineDefinition {
    use ResourceIndexPipelineDataKind::{
        ResolvedResourceItems, ResourceItemEvidence, ResourceItemSemanticIndex,
        ResourceItemTechnicalFacts,
    };

    definition(
        "resource.index_pipeline.document_text",
        ResourceIndexPipelineRole::ResourceItem,
        ResourceIndexPipelineCategory::DocumentText,
        applicability(
            "resource.document",
            "Document or book",
            "Documents, books, papers, and text-oriented works with bibliographic and study-oriented fields.",
        ),
        "Document and book",
        "Index local document facts quickly, then optionally add bibliography, critical reception, and a sourced research overview.",
        "probe_document_local_facts",
        "validate_document_item",
        vec![
            node(
                "probe_document_local_facts",
                ResourceIndexPipelineNodeKind::Script,
                "Probe document facts",
                "Project bounded file metadata and any already-extracted document facets without assigning semantic meaning.",
                "resource.index.probe_document_local_facts",
                vec![port("resolved_items", ResolvedResourceItems, false)],
                vec![port("technical_facts", ResourceItemTechnicalFacts, true)],
                &["local_facts", "document_probe"],
                &[],
                vec![
                    script_field(
                        "document.file_format",
                        "File format",
                        "One unambiguous document format from an existing technical facet or detected file extension.",
                        "Use an existing parser fact when present, otherwise one mechanically detected extension; leave unknown when formats conflict.",
                        ResourceIndexPipelineFieldValueType::Text,
                        false,
                    ),
                    script_field(
                        "document.detected_formats",
                        "Detected formats",
                        "All bounded file extensions mechanically observed inside this document item.",
                        "Copy the sorted detected-format set exactly; do not turn an extension into a content claim.",
                        ResourceIndexPipelineFieldValueType::Text,
                        true,
                    ),
                    script_field(
                        "document.total_size_bytes",
                        "Total size in bytes",
                        "The sum of file sizes in the mechanically resolved document boundary.",
                        "Copy the bounded filesystem total exactly, including zero when the observed files are empty.",
                        ResourceIndexPipelineFieldValueType::Integer,
                        false,
                    ),
                    script_field(
                        "document.modified_at_unix_ms",
                        "Latest modification time",
                        "The latest available filesystem modification time in Unix milliseconds.",
                        "Copy the observed timestamp exactly; leave unknown when the filesystem did not provide one.",
                        ResourceIndexPipelineFieldValueType::Integer,
                        false,
                    ),
                    script_field(
                        "document.page_count",
                        "Page count",
                        "The mechanically observed page count when the format exposes one.",
                        "Write the parser count; leave unknown when the format has no reliable page model.",
                        ResourceIndexPipelineFieldValueType::Integer,
                        false,
                    ),
                    script_field(
                        "document.encrypted",
                        "Encryption flag",
                        "Whether an existing document technical facet reports encryption.",
                        "Copy one unambiguous parser result; leave unknown when no facet exists or results conflict.",
                        ResourceIndexPipelineFieldValueType::Boolean,
                        false,
                    ),
                ],
            ),
            node(
                "summarize_document_basics",
                ResourceIndexPipelineNodeKind::Llm,
                "Summarize document basics",
                "Produce a low-cost title, concise summary, and search terms from local facts only.",
                "resource.index.summarize_document_basics",
                vec![port("technical_facts", ResourceItemTechnicalFacts, false)],
                vec![port("semantic_index", ResourceItemSemanticIndex, true)],
                &["semantic_generation", "stage_fact_compatibility"],
                &[],
                vec![
                    llm_field(
                        "document.display_title",
                        "Display title",
                        "A readable title for finding the document in the local resource library.",
                        "Prefer an embedded or visible title; use the file stem only as a labelled fallback and return unknown when neither is meaningful.",
                        ResourceIndexPipelineFieldValueType::Text,
                        false,
                        ResourceIndexPipelineFieldScope::ResourceItem,
                        ResourceIndexPipelineUnknownPolicy::Allowed,
                        ResourceIndexPipelineEvidenceRequirement::None,
                        &["Do not present a file stem as an official title."],
                        &[],
                    ),
                    llm_field(
                        "document.concise_summary",
                        "Concise summary",
                        "A short account of the document's apparent subject based on bounded local text.",
                        "Use only locally supplied excerpts, separate uncertainty from fact, and keep the result concise.",
                        ResourceIndexPipelineFieldValueType::LongText,
                        false,
                        ResourceIndexPipelineFieldScope::ResourceItem,
                        ResourceIndexPipelineUnknownPolicy::Allowed,
                        ResourceIndexPipelineEvidenceRequirement::None,
                        &["Do not invent missing chapters or conclusions."],
                        &[],
                    ),
                ],
            ),
            node(
                "search_document_identity",
                ResourceIndexPipelineNodeKind::Llm,
                "Search bibliographic identity",
                "Search for authorship, edition, publication, and stable citation sources independently from public reception.",
                "resource.index.search_document_identity",
                vec![port("technical_facts", ResourceItemTechnicalFacts, false)],
                vec![port("identity_evidence", ResourceItemEvidence, true)],
                &[
                    "network_search",
                    "identity_evidence",
                    "stage_fact_compatibility",
                ],
                &[STUDY_PROFILE_ID, RESEARCH_PROFILE_ID],
                vec![
                    llm_field(
                        "document.creators",
                        "Authors and creators",
                        "People or organizations credited with creating the identified work.",
                        "Return names only when a source matches the same work and edition; preserve multiple creators and explicit unknowns.",
                        ResourceIndexPipelineFieldValueType::Text,
                        true,
                        ResourceIndexPipelineFieldScope::ResourceItem,
                        ResourceIndexPipelineUnknownPolicy::RequiredWhenUnverified,
                        ResourceIndexPipelineEvidenceRequirement::Required,
                        &["Every creator claim must cite a retained source URL."],
                        &[STUDY_PROFILE_ID, RESEARCH_PROFILE_ID],
                    ),
                    llm_object_field(
                        "document.publication_identity",
                        "Publication identity",
                        "The edition, publisher or institution, publication date, and stable identifier for this version.",
                        "Keep edition-specific facts together, do not merge facts from different editions, and state unknown for every unresolved component.",
                        false,
                        ResourceIndexPipelineFieldScope::ResourceItem,
                        ResourceIndexPipelineUnknownPolicy::RequiredWhenUnverified,
                        ResourceIndexPipelineEvidenceRequirement::Required,
                        &["Do not combine publication facts from incompatible editions."],
                        &[STUDY_PROFILE_ID, RESEARCH_PROFILE_ID],
                        false,
                        vec![
                            object_property(
                                "work_title",
                                "Work title",
                                "The title belonging to this exact publication identity.",
                                "Use the verified title of the matched work and edition.",
                                ResourceIndexPipelineFieldValueType::Text,
                                false,
                                true,
                            ),
                            object_property(
                                "edition",
                                "Edition",
                                "The edition or version statement attached to this publication.",
                                "Fill only when the source distinguishes an edition or version.",
                                ResourceIndexPipelineFieldValueType::Text,
                                false,
                                false,
                            ),
                            object_property(
                                "publisher_or_institution",
                                "Publisher or institution",
                                "The publisher or responsible institution for this edition.",
                                "Preserve the verified organization name without merging editions.",
                                ResourceIndexPipelineFieldValueType::Text,
                                false,
                                false,
                            ),
                            object_property(
                                "publication_date",
                                "Publication date",
                                "The calendar date of this edition when a full date is available.",
                                "Use YYYY-MM-DD only; omit rather than invent missing month or day.",
                                ResourceIndexPipelineFieldValueType::Date,
                                false,
                                false,
                            ),
                            object_property(
                                "stable_identifier",
                                "Stable identifier",
                                "An ISBN, DOI, catalog identifier, or comparable edition identifier.",
                                "Retain the identifier exactly as published.",
                                ResourceIndexPipelineFieldValueType::Text,
                                false,
                                false,
                            ),
                        ],
                    ),
                ],
            ),
            node(
                "build_document_study_index",
                ResourceIndexPipelineNodeKind::Llm,
                "Build study index",
                "Combine local text with verified bibliographic evidence into study-oriented fields.",
                "resource.index.build_document_study_index",
                vec![
                    port("technical_facts", ResourceItemTechnicalFacts, false),
                    port("identity_evidence", ResourceItemEvidence, false),
                ],
                vec![port("study_semantics", ResourceItemSemanticIndex, true)],
                &["learning_index"],
                &[STUDY_PROFILE_ID, RESEARCH_PROFILE_ID],
                vec![
                    llm_field(
                        "document.key_concepts",
                        "Key concepts",
                        "Important concepts a student should use to understand or retrieve the document.",
                        "Select concepts supported by the local text and identified work; use short normalized phrases and avoid generic filler.",
                        ResourceIndexPipelineFieldValueType::Text,
                        true,
                        ResourceIndexPipelineFieldScope::ResourceItem,
                        ResourceIndexPipelineUnknownPolicy::Allowed,
                        ResourceIndexPipelineEvidenceRequirement::Optional,
                        &["Each concept must be grounded in supplied text or identity evidence."],
                        &[STUDY_PROFILE_ID, RESEARCH_PROFILE_ID],
                    ),
                    llm_field(
                        "document.citation_entry",
                        "Citation entry",
                        "A compact citation-ready projection of the verified publication identity.",
                        "Use only verified components, mark missing components explicitly, and never fabricate an identifier.",
                        ResourceIndexPipelineFieldValueType::Text,
                        false,
                        ResourceIndexPipelineFieldScope::ResourceItem,
                        ResourceIndexPipelineUnknownPolicy::RequiredWhenUnverified,
                        ResourceIndexPipelineEvidenceRequirement::Required,
                        &["The citation must remain traceable to publication evidence."],
                        &[STUDY_PROFILE_ID, RESEARCH_PROFILE_ID],
                    ),
                ],
            ),
            node(
                "search_document_reception",
                ResourceIndexPipelineNodeKind::Llm,
                "Search critical reception",
                "Search reviews, scholarly discussion, ratings, or disputes as a separate evidence objective.",
                "resource.index.search_document_reception",
                vec![port("technical_facts", ResourceItemTechnicalFacts, false)],
                vec![port("reception_evidence", ResourceItemEvidence, false)],
                &["network_search", "reception_evidence"],
                &[RESEARCH_PROFILE_ID],
                vec![llm_object_field(
                    "document.reception",
                    "Reception and disputes",
                    "Attributed critical, scholarly, or public responses to the identified work.",
                    "Separate each viewpoint and source, retain dates where available, and do not turn one review into a consensus.",
                    true,
                    ResourceIndexPipelineFieldScope::ResourceItem,
                    ResourceIndexPipelineUnknownPolicy::RequiredWhenUnverified,
                    ResourceIndexPipelineEvidenceRequirement::Required,
                    &["Every viewpoint must retain its source URL and attribution."],
                    &[RESEARCH_PROFILE_ID],
                    false,
                    vec![
                        object_property(
                            "viewpoint",
                            "Viewpoint",
                            "One attributed critical, scholarly, or public assessment.",
                            "State the assessment faithfully without converting it into consensus.",
                            ResourceIndexPipelineFieldValueType::LongText,
                            false,
                            true,
                        ),
                        object_property(
                            "attribution",
                            "Attribution",
                            "The author, publication, institution, or community responsible for the viewpoint.",
                            "Name the responsible source when it is available.",
                            ResourceIndexPipelineFieldValueType::Text,
                            false,
                            false,
                        ),
                        object_property(
                            "publication_date",
                            "Publication date",
                            "The date associated with this response.",
                            "Use YYYY-MM-DD only when the complete date is verified.",
                            ResourceIndexPipelineFieldValueType::Date,
                            false,
                            false,
                        ),
                    ],
                )],
            ),
            node(
                "write_document_research_overview",
                ResourceIndexPipelineNodeKind::Llm,
                "Write research overview",
                "Generate a clearly labelled synthesis after local facts, bibliographic identity, and reception evidence are stable.",
                "resource.index.write_document_research_overview",
                vec![
                    port("technical_facts", ResourceItemTechnicalFacts, false),
                    port("evidence", ResourceItemEvidence, true),
                ],
                vec![port("research_semantics", ResourceItemSemanticIndex, true)],
                &["long_form_generation"],
                &[RESEARCH_PROFILE_ID],
                vec![llm_field(
                    "document.research_overview",
                    "Research overview",
                    "A long-form synthesis of the work, its context, reception, and unresolved questions.",
                    "Write an original synthesis, distinguish source claims from interpretation, cite retained evidence, and never imitate an external review as original fact.",
                    ResourceIndexPipelineFieldValueType::LongText,
                    false,
                    ResourceIndexPipelineFieldScope::ResourceItem,
                    ResourceIndexPipelineUnknownPolicy::Allowed,
                    ResourceIndexPipelineEvidenceRequirement::Required,
                    &["Label the field as model-produced semantic synthesis."],
                    &[RESEARCH_PROFILE_ID],
                )],
            ),
            item_terminal(
                "validate_document_item",
                "resource.index.validate_document_item",
            ),
        ],
        vec![
            edge(
                "probe_document_local_facts",
                "technical_facts",
                "summarize_document_basics",
                "technical_facts",
            ),
            edge(
                "probe_document_local_facts",
                "technical_facts",
                "search_document_identity",
                "technical_facts",
            ),
            edge(
                "probe_document_local_facts",
                "technical_facts",
                "build_document_study_index",
                "technical_facts",
            ),
            edge(
                "probe_document_local_facts",
                "technical_facts",
                "search_document_reception",
                "technical_facts",
            ),
            edge(
                "probe_document_local_facts",
                "technical_facts",
                "write_document_research_overview",
                "technical_facts",
            ),
            edge(
                "search_document_identity",
                "identity_evidence",
                "build_document_study_index",
                "identity_evidence",
            ),
            edge(
                "search_document_identity",
                "identity_evidence",
                "write_document_research_overview",
                "evidence",
            ),
            edge(
                "search_document_reception",
                "reception_evidence",
                "write_document_research_overview",
                "evidence",
            ),
            edge(
                "summarize_document_basics",
                "semantic_index",
                "validate_document_item",
                "semantic_index",
            ),
            edge(
                "build_document_study_index",
                "study_semantics",
                "validate_document_item",
                "semantic_index",
            ),
            edge(
                "write_document_research_overview",
                "research_semantics",
                "validate_document_item",
                "semantic_index",
            ),
        ],
    )
}

fn image_pipeline() -> ResourceIndexPipelineDefinition {
    lightweight_visual_pipeline(
        "resource.index_pipeline.image_collection",
        ResourceIndexPipelineCategory::ImageCollection,
        "resource.image",
        "Image or graphic work",
        "image",
        "probe_image_local_facts",
        "validate_image_item",
    )
}

fn video_pipeline() -> ResourceIndexPipelineDefinition {
    lightweight_visual_pipeline(
        "resource.index_pipeline.video_av",
        ResourceIndexPipelineCategory::VideoAv,
        "resource.video",
        "Video or audiovisual work",
        "video",
        "probe_video_local_facts",
        "validate_video_item",
    )
}

#[allow(clippy::too_many_arguments)]
fn lightweight_visual_pipeline(
    pipeline_id: &str,
    category: ResourceIndexPipelineCategory,
    classification_id: &str,
    display_name: &str,
    prefix: &str,
    probe_node_id: &str,
    terminal_node_id: &str,
) -> ResourceIndexPipelineDefinition {
    use ResourceIndexPipelineDataKind::{
        ResolvedResourceItems, ResourceItemEvidence, ResourceItemSemanticIndex,
        ResourceItemTechnicalFacts,
    };

    let summary_node_id = format!("summarize_{prefix}_basics");
    let identity_node_id = format!("search_{prefix}_identity");
    let study_node_id = format!("build_{prefix}_study_index");
    let reception_node_id = format!("search_{prefix}_reception");
    let research_node_id = format!("write_{prefix}_research_context");
    let technical_field_id = format!("{prefix}.technical_profile");
    let title_field_id = format!("{prefix}.display_title");
    let identity_field_id = format!("{prefix}.work_identity");
    let study_field_id = format!("{prefix}.study_context");
    let reception_field_id = format!("{prefix}.reception");
    let research_field_id = format!("{prefix}.research_context");

    definition(
        pipeline_id,
        ResourceIndexPipelineRole::ResourceItem,
        category,
        applicability(
            classification_id,
            display_name,
            &format!(
                "A compatibility {prefix} pipeline using the same versioned registry and depth profiles as the primary samples."
            ),
        ),
        display_name,
        &format!(
            "Index local {prefix} facts, then optionally add sourced identity, reception, and research context."
        ),
        probe_node_id,
        terminal_node_id,
        vec![
            node(
                probe_node_id,
                ResourceIndexPipelineNodeKind::Script,
                &format!("Probe {prefix} facts"),
                &format!(
                    "Read bounded technical {prefix} metadata and representative evidence without changing the resource."
                ),
                &format!("resource.index.probe_{prefix}_local_facts"),
                vec![port("resolved_items", ResolvedResourceItems, false)],
                vec![port("technical_facts", ResourceItemTechnicalFacts, true)],
                &["local_facts", "visual_probe"],
                &[],
                vec![script_object_field(
                    &technical_field_id,
                    "Technical profile",
                    &format!(
                        "Mechanically observed technical properties of the {prefix} resource."
                    ),
                    "Use bounded parser output exactly, retain source references, and leave unsupported properties unknown.",
                    false,
                    true,
                    vec![
                        object_property(
                            "total_size_bytes",
                            "Total size in bytes",
                            "The mechanically observed total byte size represented by this profile.",
                            "Copy the non-negative integer from the frozen local facts.",
                            ResourceIndexPipelineFieldValueType::Integer,
                            false,
                            true,
                        ),
                        object_property(
                            "modified_at_unix_ms",
                            "Modification time",
                            "The local modification time expressed as Unix milliseconds.",
                            "Copy the integer only when the filesystem supplied it.",
                            ResourceIndexPipelineFieldValueType::Integer,
                            false,
                            false,
                        ),
                        object_property(
                            "detected_formats",
                            "Detected formats",
                            "The bounded set of mechanically detected file formats.",
                            "Copy each non-blank normalized format without inference.",
                            ResourceIndexPipelineFieldValueType::Text,
                            true,
                            false,
                        ),
                        object_property(
                            "completeness",
                            "Inspection completeness",
                            "The mechanical inspection completeness state.",
                            "Copy the bounded state from the frozen local facts.",
                            ResourceIndexPipelineFieldValueType::Text,
                            false,
                            false,
                        ),
                    ],
                )],
            ),
            node(
                &summary_node_id,
                ResourceIndexPipelineNodeKind::Llm,
                &format!("Summarize {prefix} basics"),
                &format!("Produce a low-cost searchable description from local {prefix} facts."),
                &format!("resource.index.summarize_{prefix}_basics"),
                vec![port("technical_facts", ResourceItemTechnicalFacts, false)],
                vec![port("semantic_index", ResourceItemSemanticIndex, true)],
                &["semantic_generation", "stage_fact_compatibility"],
                &[],
                vec![llm_field(
                    &title_field_id,
                    "Display title",
                    &format!("A readable local title for the {prefix} resource."),
                    "Prefer embedded metadata, preserve local fallback status, and return unknown when no meaningful title exists.",
                    ResourceIndexPipelineFieldValueType::Text,
                    false,
                    ResourceIndexPipelineFieldScope::ResourceItem,
                    ResourceIndexPipelineUnknownPolicy::Allowed,
                    ResourceIndexPipelineEvidenceRequirement::None,
                    &["Do not claim a canonical external identity from a filename."],
                    &[],
                )],
            ),
            node(
                &identity_node_id,
                ResourceIndexPipelineNodeKind::Llm,
                &format!("Search {prefix} identity"),
                &format!(
                    "Search for the matching work, creator, edition, release, or publication evidence for this {prefix}."
                ),
                &format!("resource.index.search_{prefix}_identity"),
                vec![port("technical_facts", ResourceItemTechnicalFacts, false)],
                vec![port("identity_evidence", ResourceItemEvidence, true)],
                &[
                    "network_search",
                    "identity_evidence",
                    "stage_fact_compatibility",
                ],
                &[STUDY_PROFILE_ID, RESEARCH_PROFILE_ID],
                vec![llm_object_field(
                    &identity_field_id,
                    "Work identity",
                    &format!(
                        "The externally verified work and edition represented by the {prefix} resource."
                    ),
                    "Match observable facts before choosing an identity, retain direct source URLs, and keep conflicting candidates explicit.",
                    false,
                    ResourceIndexPipelineFieldScope::ResourceItem,
                    ResourceIndexPipelineUnknownPolicy::RequiredWhenUnverified,
                    ResourceIndexPipelineEvidenceRequirement::Required,
                    &["Every external identity component must retain a source."],
                    &[STUDY_PROFILE_ID, RESEARCH_PROFILE_ID],
                    false,
                    vec![
                        object_property(
                            "work_title",
                            "Work title",
                            "The verified title of the externally identified work.",
                            "Use the title from the matched evidence, not the local filename alone.",
                            ResourceIndexPipelineFieldValueType::Text,
                            false,
                            true,
                        ),
                        object_property(
                            "creator",
                            "Creator",
                            "A creator attributed to the matched work.",
                            "Keep distinct creator names as separate values.",
                            ResourceIndexPipelineFieldValueType::Text,
                            true,
                            false,
                        ),
                        object_property(
                            "edition_or_release",
                            "Edition or release",
                            "The edition, release, or version matching the local resource.",
                            "Fill only when observable facts support the match.",
                            ResourceIndexPipelineFieldValueType::Text,
                            false,
                            false,
                        ),
                    ],
                )],
            ),
            node(
                &study_node_id,
                ResourceIndexPipelineNodeKind::Llm,
                &format!("Build {prefix} study index"),
                &format!(
                    "Combine local facts with verified {prefix} identity for study and retrieval."
                ),
                &format!("resource.index.build_{prefix}_study_index"),
                vec![
                    port("technical_facts", ResourceItemTechnicalFacts, false),
                    port("identity_evidence", ResourceItemEvidence, false),
                ],
                vec![port("study_semantics", ResourceItemSemanticIndex, true)],
                &["learning_index"],
                &[STUDY_PROFILE_ID, RESEARCH_PROFILE_ID],
                vec![llm_field(
                    &study_field_id,
                    "Study context",
                    &format!(
                        "Themes, creators, context, and retrieval concepts for studying the {prefix} work."
                    ),
                    "Use local facts and retained identity evidence, distinguish observation from interpretation, and preserve unknowns.",
                    ResourceIndexPipelineFieldValueType::LongText,
                    false,
                    ResourceIndexPipelineFieldScope::ResourceItem,
                    ResourceIndexPipelineUnknownPolicy::Allowed,
                    ResourceIndexPipelineEvidenceRequirement::Required,
                    &["External factual claims must remain source-linked."],
                    &[STUDY_PROFILE_ID, RESEARCH_PROFILE_ID],
                )],
            ),
            node(
                &reception_node_id,
                ResourceIndexPipelineNodeKind::Llm,
                &format!("Search {prefix} reception"),
                &format!(
                    "Search attributed reviews, ratings, commentary, and disputes about the {prefix} work."
                ),
                &format!("resource.index.search_{prefix}_reception"),
                vec![port("technical_facts", ResourceItemTechnicalFacts, false)],
                vec![port("reception_evidence", ResourceItemEvidence, false)],
                &["network_search", "reception_evidence"],
                &[RESEARCH_PROFILE_ID],
                vec![llm_object_field(
                    &reception_field_id,
                    "Reception",
                    &format!(
                        "Attributed critical or public responses to the identified {prefix} work."
                    ),
                    "Keep viewpoints, sources, and dates separate; do not turn one opinion into consensus.",
                    true,
                    ResourceIndexPipelineFieldScope::ResourceItem,
                    ResourceIndexPipelineUnknownPolicy::RequiredWhenUnverified,
                    ResourceIndexPipelineEvidenceRequirement::Required,
                    &["Every viewpoint must retain attribution and a source URL."],
                    &[RESEARCH_PROFILE_ID],
                    false,
                    vec![
                        object_property(
                            "viewpoint",
                            "Viewpoint",
                            "One attributed critical or public response to the matched work.",
                            "Summarize the response faithfully without asserting consensus.",
                            ResourceIndexPipelineFieldValueType::LongText,
                            false,
                            true,
                        ),
                        object_property(
                            "attribution",
                            "Attribution",
                            "The author, publication, institution, or community responsible for the response.",
                            "Name the responsible source when the evidence provides it.",
                            ResourceIndexPipelineFieldValueType::Text,
                            false,
                            false,
                        ),
                        object_property(
                            "publication_date",
                            "Publication date",
                            "The verified date associated with this response.",
                            "Use YYYY-MM-DD only when the full date is known.",
                            ResourceIndexPipelineFieldValueType::Date,
                            false,
                            false,
                        ),
                    ],
                )],
            ),
            node(
                &research_node_id,
                ResourceIndexPipelineNodeKind::Llm,
                &format!("Write {prefix} research context"),
                &format!(
                    "Generate a labelled long-form synthesis after {prefix} identity and reception evidence are stable."
                ),
                &format!("resource.index.write_{prefix}_research_context"),
                vec![
                    port("technical_facts", ResourceItemTechnicalFacts, false),
                    port("evidence", ResourceItemEvidence, true),
                ],
                vec![port("research_semantics", ResourceItemSemanticIndex, true)],
                &["long_form_generation"],
                &[RESEARCH_PROFILE_ID],
                vec![llm_field(
                    &research_field_id,
                    "Research context",
                    &format!(
                        "A model-produced long-form synthesis of the {prefix} work and its reception."
                    ),
                    "Separate facts, attributed views, and model interpretation; cite retained evidence and do not copy source prose.",
                    ResourceIndexPipelineFieldValueType::LongText,
                    false,
                    ResourceIndexPipelineFieldScope::ResourceItem,
                    ResourceIndexPipelineUnknownPolicy::Allowed,
                    ResourceIndexPipelineEvidenceRequirement::Required,
                    &["Label the result as model-produced semantic synthesis."],
                    &[RESEARCH_PROFILE_ID],
                )],
            ),
            item_terminal(
                terminal_node_id,
                &format!("resource.index.{terminal_node_id}"),
            ),
        ],
        vec![
            edge(
                probe_node_id,
                "technical_facts",
                &summary_node_id,
                "technical_facts",
            ),
            edge(
                probe_node_id,
                "technical_facts",
                &identity_node_id,
                "technical_facts",
            ),
            edge(
                probe_node_id,
                "technical_facts",
                &study_node_id,
                "technical_facts",
            ),
            edge(
                probe_node_id,
                "technical_facts",
                &reception_node_id,
                "technical_facts",
            ),
            edge(
                probe_node_id,
                "technical_facts",
                &research_node_id,
                "technical_facts",
            ),
            edge(
                &identity_node_id,
                "identity_evidence",
                &study_node_id,
                "identity_evidence",
            ),
            edge(
                &identity_node_id,
                "identity_evidence",
                &research_node_id,
                "evidence",
            ),
            edge(
                &reception_node_id,
                "reception_evidence",
                &research_node_id,
                "evidence",
            ),
            edge(
                &summary_node_id,
                "semantic_index",
                terminal_node_id,
                "semantic_index",
            ),
            edge(
                &study_node_id,
                "study_semantics",
                terminal_node_id,
                "semantic_index",
            ),
            edge(
                &research_node_id,
                "research_semantics",
                terminal_node_id,
                "semantic_index",
            ),
        ],
    )
}

fn music_pipeline() -> ResourceIndexPipelineDefinition {
    use ResourceIndexPipelineDataKind::{
        ResolvedResourceItems, ResourceItemEvidence, ResourceItemSemanticIndex,
        ResourceItemTechnicalFacts,
    };

    definition(
        "resource.index_pipeline.audio_music",
        ResourceIndexPipelineRole::ResourceItem,
        ResourceIndexPipelineCategory::AudioMusic,
        applicability(
            "resource.music",
            "Music release or recording",
            "Audio recordings and music releases with track, credit, release, and reception fields.",
        ),
        "Music release and recording",
        "Normalize local audio metadata first, then optionally identify the release and add sourced listening context.",
        "probe_audio_local_facts",
        "validate_music_item",
        vec![
            node(
                "probe_audio_local_facts",
                ResourceIndexPipelineNodeKind::Script,
                "Probe audio facts",
                "Project bounded file metadata and any already-extracted audio facets without changing the media.",
                "resource.index.probe_audio_local_facts",
                vec![port("resolved_items", ResolvedResourceItems, false)],
                vec![port("raw_audio_facts", ResourceItemTechnicalFacts, false)],
                &["local_facts", "audio_probe"],
                &[],
                vec![
                    script_field(
                        "music.detected_formats",
                        "Detected formats",
                        "All bounded audio file extensions mechanically observed inside this music item.",
                        "Copy the sorted detected-format set exactly; do not infer codec from an extension.",
                        ResourceIndexPipelineFieldValueType::Text,
                        true,
                    ),
                    script_field(
                        "music.total_size_bytes",
                        "Total size in bytes",
                        "The sum of file sizes in the mechanically resolved music boundary.",
                        "Copy the bounded filesystem total exactly, including zero when the observed files are empty.",
                        ResourceIndexPipelineFieldValueType::Integer,
                        false,
                    ),
                    script_field(
                        "music.modified_at_unix_ms",
                        "Latest modification time",
                        "The latest available filesystem modification time in Unix milliseconds.",
                        "Copy the observed timestamp exactly; leave unknown when the filesystem did not provide one.",
                        ResourceIndexPipelineFieldValueType::Integer,
                        false,
                    ),
                    script_field(
                        "music.duration_seconds",
                        "Duration",
                        "The mechanically measured playback duration in seconds for one available audio facet.",
                        "Convert one existing duration-ms fact to seconds; keep unknown for absent or ambiguous multi-stream facts.",
                        ResourceIndexPipelineFieldValueType::Decimal,
                        false,
                    ),
                    script_field(
                        "music.codec",
                        "Audio codec",
                        "One unambiguous codec identifier from the available audio technical facets.",
                        "Copy a codec only when existing facets agree; never infer it from the filename extension.",
                        ResourceIndexPipelineFieldValueType::Text,
                        false,
                    ),
                ],
            ),
            node(
                "normalize_embedded_music_metadata",
                ResourceIndexPipelineNodeKind::Script,
                "Normalize available audio facts",
                "Expose already-extracted audio technical facets as a bounded object; metadata not present in the source snapshot remains unknown.",
                "resource.index.normalize_embedded_music_metadata",
                vec![port("raw_audio_facts", ResourceItemTechnicalFacts, false)],
                vec![port("technical_facts", ResourceItemTechnicalFacts, true)],
                &["metadata_normalization"],
                &[],
                vec![script_object_field(
                    "music.audio_stream_facts",
                    "Audio stream facts",
                    "The bounded audio technical facets already present in the mechanical snapshot.",
                    "Copy existing audio facets exactly; leave unknown when no audio parser facts are available.",
                    false,
                    true,
                    vec![object_property(
                        "audio_facet_count",
                        "Audio facet count",
                        "The number of mechanically retained audio facet records.",
                        "Copy the exact non-negative count from the normalized local facts.",
                        ResourceIndexPipelineFieldValueType::Integer,
                        false,
                        true,
                    )],
                )],
            ),
            node(
                "summarize_music_basics",
                ResourceIndexPipelineNodeKind::Llm,
                "Summarize music basics",
                "Produce a searchable local description from normalized audio facts and embedded tags.",
                "resource.index.summarize_music_basics",
                vec![port("technical_facts", ResourceItemTechnicalFacts, false)],
                vec![port("semantic_index", ResourceItemSemanticIndex, true)],
                &["semantic_generation", "stage_fact_compatibility"],
                &[],
                vec![
                    llm_field(
                        "music.display_title",
                        "Display title",
                        "A readable local title for the recording or release.",
                        "Prefer consistent embedded tags; mark fallback names as local labels and return unknown when tags conflict.",
                        ResourceIndexPipelineFieldValueType::Text,
                        false,
                        ResourceIndexPipelineFieldScope::ResourceItem,
                        ResourceIndexPipelineUnknownPolicy::Allowed,
                        ResourceIndexPipelineEvidenceRequirement::None,
                        &["Do not resolve an official release from tags alone."],
                        &[],
                    ),
                    llm_field(
                        "music.search_keywords",
                        "Search keywords",
                        "Concise terms for finding the recording by visible local characteristics.",
                        "Use normalized titles, credits, and format facts; remove duplicate and generic terms.",
                        ResourceIndexPipelineFieldValueType::Text,
                        true,
                        ResourceIndexPipelineFieldScope::ResourceItem,
                        ResourceIndexPipelineUnknownPolicy::Allowed,
                        ResourceIndexPipelineEvidenceRequirement::None,
                        &["Keywords must be grounded in local metadata."],
                        &[],
                    ),
                ],
            ),
            node(
                "search_music_release_identity",
                ResourceIndexPipelineNodeKind::Llm,
                "Search release identity",
                "Search for canonical release, performer, composer, label, date, and catalogue evidence.",
                "resource.index.search_music_release_identity",
                vec![port("technical_facts", ResourceItemTechnicalFacts, false)],
                vec![port("identity_evidence", ResourceItemEvidence, true)],
                &[
                    "network_search",
                    "identity_evidence",
                    "stage_fact_compatibility",
                ],
                &[STUDY_PROFILE_ID, RESEARCH_PROFILE_ID],
                vec![
                    llm_object_field(
                        "music.release_identity",
                        "Release identity",
                        "The specific release or recording edition that matches the local files.",
                        "Match track structure and credits before selecting a release; keep conflicting candidate releases explicit.",
                        false,
                        ResourceIndexPipelineFieldScope::ResourceItem,
                        ResourceIndexPipelineUnknownPolicy::RequiredWhenUnverified,
                        ResourceIndexPipelineEvidenceRequirement::Required,
                        &["Retain a source URL for every edition-specific claim."],
                        &[STUDY_PROFILE_ID, RESEARCH_PROFILE_ID],
                        false,
                        vec![
                            object_property(
                                "release_title",
                                "Release title",
                                "The verified title of the matched release or recording edition.",
                                "Use the title belonging to the release supported by local track and credit evidence.",
                                ResourceIndexPipelineFieldValueType::Text,
                                false,
                                true,
                            ),
                            object_property(
                                "edition",
                                "Edition",
                                "The edition, issue, pressing, or release variant.",
                                "Fill only when evidence distinguishes the edition.",
                                ResourceIndexPipelineFieldValueType::Text,
                                false,
                                false,
                            ),
                            object_property(
                                "label",
                                "Label",
                                "The label or publisher responsible for this release.",
                                "Retain the verified label name.",
                                ResourceIndexPipelineFieldValueType::Text,
                                false,
                                false,
                            ),
                            object_property(
                                "release_date",
                                "Release date",
                                "The full calendar date for this release when available.",
                                "Use YYYY-MM-DD only when all date components are verified.",
                                ResourceIndexPipelineFieldValueType::Date,
                                false,
                                false,
                            ),
                            object_property(
                                "catalog_number",
                                "Catalog number",
                                "The catalog identifier attached to this release.",
                                "Copy the identifier exactly as published.",
                                ResourceIndexPipelineFieldValueType::Text,
                                false,
                                false,
                            ),
                        ],
                    ),
                    llm_object_field(
                        "music.creators_and_performers",
                        "Creators and performers",
                        "Attributed composers, performers, conductors, ensembles, or producers for this recording.",
                        "Preserve credit roles and distinguish work creators from release performers; do not merge namesakes.",
                        true,
                        ResourceIndexPipelineFieldScope::ResourceItem,
                        ResourceIndexPipelineUnknownPolicy::RequiredWhenUnverified,
                        ResourceIndexPipelineEvidenceRequirement::Required,
                        &["Every role attribution must cite a retained source."],
                        &[STUDY_PROFILE_ID, RESEARCH_PROFILE_ID],
                        false,
                        vec![
                            object_property(
                                "name",
                                "Name",
                                "The verified name of one credited person or ensemble.",
                                "Preserve the credited form of the name and keep namesakes distinct.",
                                ResourceIndexPipelineFieldValueType::Text,
                                false,
                                true,
                            ),
                            object_property(
                                "role",
                                "Role",
                                "The credited role for this creator or performer.",
                                "Use the source's role and distinguish composition from performance or production.",
                                ResourceIndexPipelineFieldValueType::Text,
                                false,
                                true,
                            ),
                        ],
                    ),
                ],
            ),
            node(
                "build_music_release_index",
                ResourceIndexPipelineNodeKind::Llm,
                "Build release index",
                "Combine local track structure with verified release and credit evidence.",
                "resource.index.build_music_release_index",
                vec![
                    port("technical_facts", ResourceItemTechnicalFacts, false),
                    port("identity_evidence", ResourceItemEvidence, false),
                ],
                vec![port("release_semantics", ResourceItemSemanticIndex, true)],
                &["release_index"],
                &[STUDY_PROFILE_ID, RESEARCH_PROFILE_ID],
                vec![
                    llm_object_field(
                        "music.canonical_track_structure",
                        "Canonical track structure",
                        "The ordered disc and track structure for the matched release.",
                        "Reconcile local numbering with release evidence, preserve unmatched files, and never silently reorder uncertain tracks.",
                        true,
                        ResourceIndexPipelineFieldScope::ResourceItem,
                        ResourceIndexPipelineUnknownPolicy::RequiredWhenUnverified,
                        ResourceIndexPipelineEvidenceRequirement::Required,
                        &["Every canonical position must map to a local source or explicit gap."],
                        &[STUDY_PROFILE_ID, RESEARCH_PROFILE_ID],
                        false,
                        vec![
                            object_property(
                                "position",
                                "Track position",
                                "The canonical disc and track position for this entry.",
                                "Use a stable textual position such as 1-03 and never silently reorder uncertainty.",
                                ResourceIndexPipelineFieldValueType::Text,
                                false,
                                true,
                            ),
                            object_property(
                                "track_title",
                                "Track title",
                                "The canonical title at this track position.",
                                "Use the matched release title and preserve unknown gaps explicitly.",
                                ResourceIndexPipelineFieldValueType::Text,
                                false,
                                true,
                            ),
                            object_property(
                                "local_source",
                                "Local source",
                                "The local item reference matched to this canonical position.",
                                "Copy the local source reference when a confident match exists.",
                                ResourceIndexPipelineFieldValueType::Text,
                                false,
                                false,
                            ),
                        ],
                    ),
                    llm_field(
                        "music.release_summary",
                        "Release summary",
                        "A concise sourced description of the recording or release context.",
                        "Describe the matched edition and credited performance without making aesthetic claims not found in evidence.",
                        ResourceIndexPipelineFieldValueType::LongText,
                        false,
                        ResourceIndexPipelineFieldScope::ResourceItem,
                        ResourceIndexPipelineUnknownPolicy::Allowed,
                        ResourceIndexPipelineEvidenceRequirement::Required,
                        &["Separate release facts from interpretation."],
                        &[STUDY_PROFILE_ID, RESEARCH_PROFILE_ID],
                    ),
                ],
            ),
            node(
                "search_music_reception",
                ResourceIndexPipelineNodeKind::Llm,
                "Search music reception",
                "Search attributed reviews, ratings, awards, and public discussion separately from release identity.",
                "resource.index.search_music_reception",
                vec![port("technical_facts", ResourceItemTechnicalFacts, false)],
                vec![port("reception_evidence", ResourceItemEvidence, false)],
                &["network_search", "reception_evidence"],
                &[RESEARCH_PROFILE_ID],
                vec![llm_object_field(
                    "music.reception",
                    "Reception",
                    "Attributed reviews, ratings, awards, and recurring public discussion about the release.",
                    "Record source, author or community, date, and viewpoint; do not convert popularity into quality fact.",
                    true,
                    ResourceIndexPipelineFieldScope::ResourceItem,
                    ResourceIndexPipelineUnknownPolicy::RequiredWhenUnverified,
                    ResourceIndexPipelineEvidenceRequirement::Required,
                    &["Keep contradictory viewpoints separate."],
                    &[RESEARCH_PROFILE_ID],
                    false,
                    vec![
                        object_property(
                            "viewpoint",
                            "Viewpoint",
                            "One attributed review, rating interpretation, award note, or recurring discussion point.",
                            "State the attributed viewpoint without converting popularity into quality fact.",
                            ResourceIndexPipelineFieldValueType::LongText,
                            false,
                            true,
                        ),
                        object_property(
                            "attribution",
                            "Attribution",
                            "The critic, publication, award body, or community responsible for the viewpoint.",
                            "Name the responsible source when available.",
                            ResourceIndexPipelineFieldValueType::Text,
                            false,
                            false,
                        ),
                        object_property(
                            "publication_date",
                            "Publication date",
                            "The verified date associated with this reception record.",
                            "Use YYYY-MM-DD only for a complete verified date.",
                            ResourceIndexPipelineFieldValueType::Date,
                            false,
                            false,
                        ),
                    ],
                )],
            ),
            node(
                "write_music_listening_context",
                ResourceIndexPipelineNodeKind::Llm,
                "Write listening context",
                "Generate a sourced long-form overview of the release, performance context, and reception.",
                "resource.index.write_music_listening_context",
                vec![
                    port("technical_facts", ResourceItemTechnicalFacts, false),
                    port("evidence", ResourceItemEvidence, true),
                ],
                vec![port("research_semantics", ResourceItemSemanticIndex, true)],
                &["long_form_generation"],
                &[RESEARCH_PROFILE_ID],
                vec![llm_field(
                    "music.listening_context",
                    "Listening context",
                    "A model-produced long-form synthesis of release context and attributed reception.",
                    "Distinguish credits and sourced views from the model's synthesis, cite evidence, and avoid copying reviews.",
                    ResourceIndexPipelineFieldValueType::LongText,
                    false,
                    ResourceIndexPipelineFieldScope::ResourceItem,
                    ResourceIndexPipelineUnknownPolicy::Allowed,
                    ResourceIndexPipelineEvidenceRequirement::Required,
                    &["Label the result as model-produced semantic synthesis."],
                    &[RESEARCH_PROFILE_ID],
                )],
            ),
            item_terminal("validate_music_item", "resource.index.validate_music_item"),
        ],
        vec![
            edge(
                "probe_audio_local_facts",
                "raw_audio_facts",
                "normalize_embedded_music_metadata",
                "raw_audio_facts",
            ),
            edge(
                "normalize_embedded_music_metadata",
                "technical_facts",
                "summarize_music_basics",
                "technical_facts",
            ),
            edge(
                "normalize_embedded_music_metadata",
                "technical_facts",
                "search_music_release_identity",
                "technical_facts",
            ),
            edge(
                "normalize_embedded_music_metadata",
                "technical_facts",
                "build_music_release_index",
                "technical_facts",
            ),
            edge(
                "normalize_embedded_music_metadata",
                "technical_facts",
                "search_music_reception",
                "technical_facts",
            ),
            edge(
                "normalize_embedded_music_metadata",
                "technical_facts",
                "write_music_listening_context",
                "technical_facts",
            ),
            edge(
                "search_music_release_identity",
                "identity_evidence",
                "build_music_release_index",
                "identity_evidence",
            ),
            edge(
                "search_music_release_identity",
                "identity_evidence",
                "write_music_listening_context",
                "evidence",
            ),
            edge(
                "search_music_reception",
                "reception_evidence",
                "write_music_listening_context",
                "evidence",
            ),
            edge(
                "summarize_music_basics",
                "semantic_index",
                "validate_music_item",
                "semantic_index",
            ),
            edge(
                "build_music_release_index",
                "release_semantics",
                "validate_music_item",
                "semantic_index",
            ),
            edge(
                "write_music_listening_context",
                "research_semantics",
                "validate_music_item",
                "semantic_index",
            ),
        ],
    )
}

fn software_pipeline() -> ResourceIndexPipelineDefinition {
    use ResourceIndexPipelineDataKind::{
        ResolvedResourceItems, ResourceItemEvidence, ResourceItemSemanticIndex,
        ResourceItemTechnicalFacts,
    };

    let mut pipeline = definition(
        "resource.index_pipeline.software_game",
        ResourceIndexPipelineRole::ResourceItem,
        ResourceIndexPipelineCategory::SoftwareGame,
        applicability(
            "resource.software",
            "Software",
            "Non-game applications, utilities, developer tools, and other software packages. Choose resource.software only when the primary resource is not a game.",
        ),
        "Software",
        "Inspect non-game software packages safely, then optionally add official release, installation, support, and sourced reputation information.",
        "probe_software_local_facts",
        "validate_software_item",
        vec![
            node(
                "probe_software_local_facts",
                ResourceIndexPipelineNodeKind::Script,
                "Probe software facts",
                "Project bounded file metadata and any already-extracted software facets without executing binaries.",
                "resource.index.probe_software_local_facts",
                vec![port("resolved_items", ResolvedResourceItems, false)],
                vec![port(
                    "raw_software_facts",
                    ResourceItemTechnicalFacts,
                    false,
                )],
                &["local_facts", "static_software_probe"],
                &[],
                vec![
                    script_field(
                        "software.package_format",
                        "Package format",
                        "One unambiguous mechanically detected archive, installer, disk image, or executable extension.",
                        "Copy one detected format only when unambiguous; use static inspection and never launch software.",
                        ResourceIndexPipelineFieldValueType::Text,
                        false,
                    ),
                    script_field(
                        "software.detected_formats",
                        "Detected formats",
                        "All bounded file extensions mechanically observed inside this software item.",
                        "Copy the sorted detected-format set exactly without making compatibility claims.",
                        ResourceIndexPipelineFieldValueType::Text,
                        true,
                    ),
                    script_field(
                        "software.total_size_bytes",
                        "Total size in bytes",
                        "The sum of file sizes in the mechanically resolved software boundary.",
                        "Copy the bounded filesystem total exactly, including zero when the observed files are empty.",
                        ResourceIndexPipelineFieldValueType::Integer,
                        false,
                    ),
                    script_field(
                        "software.modified_at_unix_ms",
                        "Latest modification time",
                        "The latest available filesystem modification time in Unix milliseconds.",
                        "Copy the observed timestamp exactly; leave unknown when the filesystem did not provide one.",
                        ResourceIndexPipelineFieldValueType::Integer,
                        false,
                    ),
                    script_field(
                        "software.detected_version",
                        "Detected version",
                        "A version string read from trusted local metadata or manifests.",
                        "Preserve the raw source and return unknown when no static source exposes a version.",
                        ResourceIndexPipelineFieldValueType::Text,
                        false,
                    ),
                    script_field(
                        "software.target_platforms",
                        "Target platforms",
                        "Platforms present in existing statically extracted software facets.",
                        "List only mechanically observed platform values; leave unknown when no software facet exists.",
                        ResourceIndexPipelineFieldValueType::Text,
                        true,
                    ),
                    script_field(
                        "software.target_architectures",
                        "Target architectures",
                        "Architectures present in existing statically extracted software facets.",
                        "List only mechanically observed architecture values; leave unknown when no software facet exists.",
                        ResourceIndexPipelineFieldValueType::Text,
                        true,
                    ),
                    script_field(
                        "software.installer_kind",
                        "Installer kind",
                        "One unambiguous installer kind from existing statically extracted software facets.",
                        "Copy the static facet value only when available and unambiguous; never execute the package.",
                        ResourceIndexPipelineFieldValueType::Text,
                        false,
                    ),
                ],
            ),
            node(
                "enforce_static_software_boundary",
                ResourceIndexPipelineNodeKind::Policy,
                "Enforce static inspection boundary",
                "Reject any probe plan that would execute or install resource software and retain a reviewable safety decision.",
                "resource.index.enforce_static_software_boundary",
                vec![port(
                    "raw_software_facts",
                    ResourceItemTechnicalFacts,
                    false,
                )],
                vec![port("technical_facts", ResourceItemTechnicalFacts, true)],
                &["execution_prohibition", "policy_validation"],
                &[],
                vec![policy_field(
                    "software.static_inspection_status",
                    "Static inspection status",
                    "Whether all local software facts were collected without executing resource binaries.",
                    "Return passed only when every probe stayed within static inspection; otherwise block the pipeline with the offending operation.",
                    ResourceIndexPipelineFieldValueType::Text,
                )],
            ),
            node(
                "summarize_software_basics",
                ResourceIndexPipelineNodeKind::Llm,
                "Summarize software basics",
                "Produce a searchable local description from manifests, file structure, and bundled documentation.",
                "resource.index.summarize_software_basics",
                vec![port("technical_facts", ResourceItemTechnicalFacts, false)],
                vec![port("semantic_index", ResourceItemSemanticIndex, true)],
                &["semantic_generation", "stage_fact_compatibility"],
                &[],
                vec![
                    llm_field(
                        "software.display_name",
                        "Display name",
                        "A readable local name for the software or game package.",
                        "Prefer manifest or bundled documentation names; mark folder-name fallbacks and return unknown when ambiguous.",
                        ResourceIndexPipelineFieldValueType::Text,
                        false,
                        ResourceIndexPipelineFieldScope::ResourceItem,
                        ResourceIndexPipelineUnknownPolicy::Allowed,
                        ResourceIndexPipelineEvidenceRequirement::None,
                        &["Do not claim a canonical product identity from a folder name."],
                        &[],
                    ),
                    llm_field(
                        "software.local_summary",
                        "Local summary",
                        "A concise account of what the package appears to contain based on static local evidence.",
                        "Use manifests and documentation only, mention uncertainty, and never imply the program was executed or verified operationally.",
                        ResourceIndexPipelineFieldValueType::LongText,
                        false,
                        ResourceIndexPipelineFieldScope::ResourceItem,
                        ResourceIndexPipelineUnknownPolicy::Allowed,
                        ResourceIndexPipelineEvidenceRequirement::None,
                        &["Never report runtime behavior as observed."],
                        &[],
                    ),
                ],
            ),
            node(
                "search_software_release_identity",
                ResourceIndexPipelineNodeKind::Llm,
                "Search official release identity",
                "Search official product, publisher, version, release, support, and platform sources.",
                "resource.index.search_software_release_identity",
                vec![port("technical_facts", ResourceItemTechnicalFacts, false)],
                vec![port("identity_evidence", ResourceItemEvidence, true)],
                &[
                    "network_search",
                    "identity_evidence",
                    "stage_fact_compatibility",
                ],
                &[STUDY_PROFILE_ID, RESEARCH_PROFILE_ID],
                vec![
                    llm_object_field(
                        "software.product_identity",
                        "Product identity",
                        "The official product, edition, publisher or developer, and release corresponding to the local package.",
                        "Match version, platform, and package evidence before choosing a product; retain conflicts and unknown components.",
                        false,
                        ResourceIndexPipelineFieldScope::ResourceItem,
                        ResourceIndexPipelineUnknownPolicy::RequiredWhenUnverified,
                        ResourceIndexPipelineEvidenceRequirement::Required,
                        &["Prefer official release or publisher sources for identity claims."],
                        &[STUDY_PROFILE_ID, RESEARCH_PROFILE_ID],
                        false,
                        vec![
                            object_property(
                                "product_name",
                                "Product name",
                                "The official name of the matched software product.",
                                "Use the official product name supported by version and package evidence.",
                                ResourceIndexPipelineFieldValueType::Text,
                                false,
                                true,
                            ),
                            object_property(
                                "version_or_edition",
                                "Version or edition",
                                "The version or edition matching the local package.",
                                "Preserve the verified version string without normalizing away distinctions.",
                                ResourceIndexPipelineFieldValueType::Text,
                                false,
                                false,
                            ),
                            object_property(
                                "publisher_or_developer",
                                "Publisher or developer",
                                "The organization responsible for this product or release.",
                                "Use the role and organization stated by the evidence.",
                                ResourceIndexPipelineFieldValueType::Text,
                                true,
                                false,
                            ),
                            object_property(
                                "platform",
                                "Platform",
                                "A platform supported by the matched package or release.",
                                "List only platforms supported by local facts or retained evidence.",
                                ResourceIndexPipelineFieldValueType::Text,
                                true,
                                false,
                            ),
                        ],
                    ),
                    llm_field(
                        "software.official_support_urls",
                        "Official support links",
                        "Official documentation, download, release-note, or support locations for the matched product.",
                        "Return direct relevant URLs with their purpose; reject unrelated mirrors and generic search pages.",
                        ResourceIndexPipelineFieldValueType::Url,
                        true,
                        ResourceIndexPipelineFieldScope::ResourceItem,
                        ResourceIndexPipelineUnknownPolicy::RequiredWhenUnverified,
                        ResourceIndexPipelineEvidenceRequirement::Required,
                        &["Every URL must identify the matched product and purpose."],
                        &[STUDY_PROFILE_ID, RESEARCH_PROFILE_ID],
                    ),
                ],
            ),
            node(
                "build_software_usage_index",
                ResourceIndexPipelineNodeKind::Llm,
                "Build usage index",
                "Combine static facts and official evidence into installation, compatibility, and learning-oriented guidance.",
                "resource.index.build_software_usage_index",
                vec![
                    port("technical_facts", ResourceItemTechnicalFacts, false),
                    port("identity_evidence", ResourceItemEvidence, false),
                ],
                vec![port("usage_semantics", ResourceItemSemanticIndex, true)],
                &["usage_guidance"],
                &[STUDY_PROFILE_ID, RESEARCH_PROFILE_ID],
                vec![
                    llm_field(
                        "software.installation_guidance",
                        "Installation guidance",
                        "A concise source-based outline of installation prerequisites and safe first steps.",
                        "Use official documentation and local package facts, distinguish platforms, and do not execute or promise successful installation.",
                        ResourceIndexPipelineFieldValueType::LongText,
                        false,
                        ResourceIndexPipelineFieldScope::ResourceItem,
                        ResourceIndexPipelineUnknownPolicy::RequiredWhenUnverified,
                        ResourceIndexPipelineEvidenceRequirement::Required,
                        &["Separate verified requirements from suggested precautions."],
                        &[STUDY_PROFILE_ID, RESEARCH_PROFILE_ID],
                    ),
                    llm_object_field(
                        "software.compatibility_notes",
                        "Compatibility notes",
                        "Known platform, version, dependency, or edition constraints relevant to this package.",
                        "Tie each note to local facts or official evidence and preserve unresolved mismatches.",
                        true,
                        ResourceIndexPipelineFieldScope::ResourceItem,
                        ResourceIndexPipelineUnknownPolicy::RequiredWhenUnverified,
                        ResourceIndexPipelineEvidenceRequirement::Required,
                        &["Do not generalize compatibility across unmatched versions."],
                        &[STUDY_PROFILE_ID, RESEARCH_PROFILE_ID],
                        false,
                        vec![
                            object_property(
                                "constraint",
                                "Compatibility constraint",
                                "One verified platform, version, dependency, or edition constraint.",
                                "State one bounded constraint and preserve unresolved mismatches.",
                                ResourceIndexPipelineFieldValueType::LongText,
                                false,
                                true,
                            ),
                            object_property(
                                "affected_platform",
                                "Affected platform",
                                "The platform to which this constraint applies.",
                                "Fill only when the evidence identifies the platform.",
                                ResourceIndexPipelineFieldValueType::Text,
                                false,
                                false,
                            ),
                            object_property(
                                "version_scope",
                                "Version scope",
                                "The product or dependency versions covered by this constraint.",
                                "Keep the source's version scope without generalizing it.",
                                ResourceIndexPipelineFieldValueType::Text,
                                false,
                                false,
                            ),
                        ],
                    ),
                ],
            ),
            node(
                "search_software_reputation",
                ResourceIndexPipelineNodeKind::Llm,
                "Search software reputation",
                "Search attributed reviews, maintainer reports, public issues, and security discussion separately from official identity.",
                "resource.index.search_software_reputation",
                vec![port("technical_facts", ResourceItemTechnicalFacts, false)],
                vec![port("reputation_evidence", ResourceItemEvidence, false)],
                &["network_search", "reception_evidence"],
                &[RESEARCH_PROFILE_ID],
                vec![llm_object_field(
                    "software.reputation_and_risks",
                    "Reputation and reported risks",
                    "Attributed reviews, recurring issues, maintenance signals, and public security discussion for the matched version or product.",
                    "Separate verified advisories, maintainer statements, reviews, and community reports; do not label an unverified report as a vulnerability.",
                    true,
                    ResourceIndexPipelineFieldScope::ResourceItem,
                    ResourceIndexPipelineUnknownPolicy::RequiredWhenUnverified,
                    ResourceIndexPipelineEvidenceRequirement::Required,
                    &["Every claim must retain source type, date, and URL."],
                    &[RESEARCH_PROFILE_ID],
                    false,
                    vec![
                        object_property(
                            "claim",
                            "Reported claim",
                            "One attributed review, recurring issue, maintenance signal, or security discussion claim.",
                            "State the claim with its reported status and do not promote an unverified report to fact.",
                            ResourceIndexPipelineFieldValueType::LongText,
                            false,
                            true,
                        ),
                        object_property(
                            "source_type",
                            "Source type",
                            "The kind of source behind this claim, such as advisory, maintainer statement, review, or community report.",
                            "Use a concise source type that preserves the evidence's authority level.",
                            ResourceIndexPipelineFieldValueType::Text,
                            false,
                            true,
                        ),
                        object_property(
                            "publication_date",
                            "Publication date",
                            "The verified date associated with the claim.",
                            "Use YYYY-MM-DD only when the full date is known.",
                            ResourceIndexPipelineFieldValueType::Date,
                            false,
                            false,
                        ),
                    ],
                )],
            ),
            node(
                "write_software_assessment",
                ResourceIndexPipelineNodeKind::Llm,
                "Write software assessment",
                "Generate a long-form, source-aware assessment after identity and public evidence are stable.",
                "resource.index.write_software_assessment",
                vec![
                    port("technical_facts", ResourceItemTechnicalFacts, false),
                    port("evidence", ResourceItemEvidence, true),
                ],
                vec![port("research_semantics", ResourceItemSemanticIndex, true)],
                &["long_form_generation"],
                &[RESEARCH_PROFILE_ID],
                vec![llm_field(
                    "software.research_assessment",
                    "Research assessment",
                    "A model-produced synthesis of product context, maintenance, compatibility, reception, and unresolved risks.",
                    "Separate local facts, official statements, public reports, and model interpretation; cite all external claims and keep unknowns visible.",
                    ResourceIndexPipelineFieldValueType::LongText,
                    false,
                    ResourceIndexPipelineFieldScope::ResourceItem,
                    ResourceIndexPipelineUnknownPolicy::Allowed,
                    ResourceIndexPipelineEvidenceRequirement::Required,
                    &[
                        "Label the result as model-produced semantic synthesis, not a security verdict.",
                    ],
                    &[RESEARCH_PROFILE_ID],
                )],
            ),
            item_terminal(
                "validate_software_item",
                "resource.index.validate_software_item",
            ),
        ],
        vec![
            edge(
                "probe_software_local_facts",
                "raw_software_facts",
                "enforce_static_software_boundary",
                "raw_software_facts",
            ),
            edge(
                "enforce_static_software_boundary",
                "technical_facts",
                "summarize_software_basics",
                "technical_facts",
            ),
            edge(
                "enforce_static_software_boundary",
                "technical_facts",
                "search_software_release_identity",
                "technical_facts",
            ),
            edge(
                "enforce_static_software_boundary",
                "technical_facts",
                "build_software_usage_index",
                "technical_facts",
            ),
            edge(
                "enforce_static_software_boundary",
                "technical_facts",
                "search_software_reputation",
                "technical_facts",
            ),
            edge(
                "enforce_static_software_boundary",
                "technical_facts",
                "write_software_assessment",
                "technical_facts",
            ),
            edge(
                "search_software_release_identity",
                "identity_evidence",
                "build_software_usage_index",
                "identity_evidence",
            ),
            edge(
                "search_software_release_identity",
                "identity_evidence",
                "write_software_assessment",
                "evidence",
            ),
            edge(
                "search_software_reputation",
                "reputation_evidence",
                "write_software_assessment",
                "evidence",
            ),
            edge(
                "summarize_software_basics",
                "semantic_index",
                "validate_software_item",
                "semantic_index",
            ),
            edge(
                "build_software_usage_index",
                "usage_semantics",
                "validate_software_item",
                "semantic_index",
            ),
            edge(
                "write_software_assessment",
                "research_semantics",
                "validate_software_item",
                "semantic_index",
            ),
        ],
    );
    // `resource.index_pipeline.software_game` is an established durable
    // identity. Version two narrows its classification from the historical
    // software/game umbrella to non-game software without invalidating frozen
    // version-one snapshots.
    pipeline.pipeline_version = 2;
    pipeline
}

fn game_pipeline() -> ResourceIndexPipelineDefinition {
    // Games currently use the proven static package field plan. They still
    // receive their own durable classification and pipeline identities so
    // later stages never have to infer game-vs-software from shared fields.
    let mut pipeline = software_pipeline();
    pipeline.pipeline_id = "resource.index_pipeline.game".to_owned();
    pipeline.pipeline_version = 1;
    pipeline.applicability = applicability(
        "resource.game",
        "Game",
        "Video games and other interactive digital games. Choose resource.game for a game; never route a game through resource.software.",
    );
    pipeline.display_name = "Game".to_owned();
    pipeline.description = "Inspect game packages safely with the shared static software field plan, then optionally add official release, installation, support, and sourced reputation information.".to_owned();
    pipeline
}

#[allow(clippy::too_many_arguments)]
fn definition(
    pipeline_id: &str,
    role: ResourceIndexPipelineRole,
    category: ResourceIndexPipelineCategory,
    applicability: ResourceIndexPipelineApplicability,
    display_name: &str,
    description: &str,
    entry_node_id: &str,
    terminal_node_id: &str,
    nodes: Vec<ResourceIndexPipelineNode>,
    edges: Vec<ResourceIndexPipelineEdge>,
) -> ResourceIndexPipelineDefinition {
    ResourceIndexPipelineDefinition {
        schema_version: RESOURCE_INDEX_PIPELINE_SCHEMA_VERSION,
        package_id: BUILTIN_PACKAGE_ID.to_owned(),
        package_version: BUILTIN_PACKAGE_VERSION,
        pipeline_version: 1,
        pipeline_id: pipeline_id.to_owned(),
        role,
        category,
        applicability,
        default_profile_id: QUICK_PROFILE_ID.to_owned(),
        profiles: depth_profiles(),
        display_name: display_name.to_owned(),
        description: description.to_owned(),
        entry_node_id: entry_node_id.to_owned(),
        terminal_node_id: terminal_node_id.to_owned(),
        nodes,
        edges,
    }
}

fn applicability(
    classification_id: &str,
    display_name: &str,
    description: &str,
) -> ResourceIndexPipelineApplicability {
    ResourceIndexPipelineApplicability {
        classification_id: classification_id.to_owned(),
        display_name: display_name.to_owned(),
        description: description.to_owned(),
    }
}

fn depth_profiles() -> Vec<ResourceIndexPipelineProfile> {
    vec![
        ResourceIndexPipelineProfile {
            profile_id: QUICK_PROFILE_ID.to_owned(),
            display_name: "Quick".to_owned(),
            description: "Local facts and a concise low-cost semantic projection.".to_owned(),
            audience_ids: vec!["general".to_owned()],
        },
        ResourceIndexPipelineProfile {
            profile_id: STUDY_PROFILE_ID.to_owned(),
            display_name: "Study".to_owned(),
            description: "Quick facts plus verified identity and learning or usage fields."
                .to_owned(),
            audience_ids: vec!["general".to_owned(), "student".to_owned()],
        },
        ResourceIndexPipelineProfile {
            profile_id: RESEARCH_PROFILE_ID.to_owned(),
            display_name: "Research".to_owned(),
            description:
                "Study fields plus sourced reception, conflicts, provenance, and long-form synthesis."
                    .to_owned(),
            audience_ids: vec!["student".to_owned(), "researcher".to_owned()],
        },
    ]
}

#[allow(clippy::too_many_arguments)]
fn node(
    node_id: &str,
    kind: ResourceIndexPipelineNodeKind,
    title: &str,
    description: &str,
    operation: &str,
    input_ports: Vec<ResourceIndexPipelinePort>,
    output_ports: Vec<ResourceIndexPipelinePort>,
    capability_hints: &[&str],
    activation_profiles: &[&str],
    field_contracts: Vec<ResourceIndexPipelineFieldContract>,
) -> ResourceIndexPipelineNode {
    ResourceIndexPipelineNode {
        node_id: node_id.to_owned(),
        kind,
        title: title.to_owned(),
        description: description.to_owned(),
        operation: operation.to_owned(),
        input_ports,
        output_ports,
        execution_binding: (kind == ResourceIndexPipelineNodeKind::Llm)
            .then_some(ResourceIndexModelBindingIntent::UseDefault),
        max_output_tokens: None,
        capability_hints: strings(capability_hints),
        activation_profiles: strings(activation_profiles),
        field_contracts,
    }
}

fn item_terminal(node_id: &str, operation: &str) -> ResourceIndexPipelineNode {
    node(
        node_id,
        ResourceIndexPipelineNodeKind::Policy,
        "Validate resource item",
        "Validate active field contracts, provenance, ownership, and unknown policy before emitting one item semantic index.",
        operation,
        vec![port(
            "semantic_index",
            ResourceIndexPipelineDataKind::ResourceItemSemanticIndex,
            true,
        )],
        vec![port(
            "validated_item",
            ResourceIndexPipelineDataKind::ResourceItemSemanticIndex,
            false,
        )],
        &["schema_validation"],
        &[],
        vec![],
    )
}

fn script_field(
    field_id: &str,
    display_name: &str,
    explanation: &str,
    filling_requirement: &str,
    value_type: ResourceIndexPipelineFieldValueType,
    multiple: bool,
) -> ResourceIndexPipelineFieldContract {
    field(
        field_id,
        display_name,
        explanation,
        filling_requirement,
        value_type,
        multiple,
        ResourceIndexPipelineFieldScope::ResourceItem,
        ResourceIndexPipelineFieldProducer::Script,
        ResourceIndexPipelineUnknownPolicy::Allowed,
        ResourceIndexPipelineEvidenceRequirement::None,
        &["Retain the local source reference used to produce this fact."],
        &[],
    )
}

fn policy_field(
    field_id: &str,
    display_name: &str,
    explanation: &str,
    filling_requirement: &str,
    value_type: ResourceIndexPipelineFieldValueType,
) -> ResourceIndexPipelineFieldContract {
    field(
        field_id,
        display_name,
        explanation,
        filling_requirement,
        value_type,
        false,
        ResourceIndexPipelineFieldScope::ResourceItem,
        ResourceIndexPipelineFieldProducer::Policy,
        ResourceIndexPipelineUnknownPolicy::Forbidden,
        ResourceIndexPipelineEvidenceRequirement::None,
        &["The policy result must be deterministic for the same frozen input."],
        &[],
    )
}

#[allow(clippy::too_many_arguments)]
fn llm_field(
    field_id: &str,
    display_name: &str,
    explanation: &str,
    filling_requirement: &str,
    value_type: ResourceIndexPipelineFieldValueType,
    multiple: bool,
    scope: ResourceIndexPipelineFieldScope,
    unknown_policy: ResourceIndexPipelineUnknownPolicy,
    evidence_requirement: ResourceIndexPipelineEvidenceRequirement,
    quality_rules: &[&str],
    activation_profiles: &[&str],
) -> ResourceIndexPipelineFieldContract {
    field(
        field_id,
        display_name,
        explanation,
        filling_requirement,
        value_type,
        multiple,
        scope,
        ResourceIndexPipelineFieldProducer::Llm,
        unknown_policy,
        evidence_requirement,
        quality_rules,
        activation_profiles,
    )
}

#[allow(clippy::too_many_arguments)]
fn llm_object_field(
    field_id: &str,
    display_name: &str,
    explanation: &str,
    filling_requirement: &str,
    multiple: bool,
    scope: ResourceIndexPipelineFieldScope,
    unknown_policy: ResourceIndexPipelineUnknownPolicy,
    evidence_requirement: ResourceIndexPipelineEvidenceRequirement,
    quality_rules: &[&str],
    activation_profiles: &[&str],
    allow_additional_properties: bool,
    properties: Vec<ResourceIndexPipelineJsonObjectPropertyContract>,
) -> ResourceIndexPipelineFieldContract {
    let mut contract = llm_field(
        field_id,
        display_name,
        explanation,
        filling_requirement,
        ResourceIndexPipelineFieldValueType::JsonObject,
        multiple,
        scope,
        unknown_policy,
        evidence_requirement,
        quality_rules,
        activation_profiles,
    );
    contract.json_object_contract = Some(ResourceIndexPipelineJsonObjectContract {
        allow_additional_properties,
        properties,
    });
    contract
}

fn script_object_field(
    field_id: &str,
    display_name: &str,
    explanation: &str,
    filling_requirement: &str,
    multiple: bool,
    allow_additional_properties: bool,
    properties: Vec<ResourceIndexPipelineJsonObjectPropertyContract>,
) -> ResourceIndexPipelineFieldContract {
    let mut contract = script_field(
        field_id,
        display_name,
        explanation,
        filling_requirement,
        ResourceIndexPipelineFieldValueType::JsonObject,
        multiple,
    );
    contract.json_object_contract = Some(ResourceIndexPipelineJsonObjectContract {
        allow_additional_properties,
        properties,
    });
    contract
}

#[allow(clippy::too_many_arguments)]
fn object_property(
    property_id: &str,
    display_name: &str,
    explanation: &str,
    filling_requirement: &str,
    value_type: ResourceIndexPipelineFieldValueType,
    multiple: bool,
    required: bool,
) -> ResourceIndexPipelineJsonObjectPropertyContract {
    ResourceIndexPipelineJsonObjectPropertyContract {
        property_id: property_id.to_owned(),
        display_name: display_name.to_owned(),
        explanation: explanation.to_owned(),
        filling_requirement: filling_requirement.to_owned(),
        value_type,
        cardinality: if multiple {
            ResourceIndexPipelineFieldCardinality::Multiple
        } else {
            ResourceIndexPipelineFieldCardinality::Single
        },
        minimum_values: u16::from(required),
        maximum_values: if multiple { 32 } else { 1 },
    }
}

#[allow(clippy::too_many_arguments)]
fn field(
    field_id: &str,
    display_name: &str,
    explanation: &str,
    filling_requirement: &str,
    value_type: ResourceIndexPipelineFieldValueType,
    multiple: bool,
    scope: ResourceIndexPipelineFieldScope,
    producer: ResourceIndexPipelineFieldProducer,
    unknown_policy: ResourceIndexPipelineUnknownPolicy,
    evidence_requirement: ResourceIndexPipelineEvidenceRequirement,
    quality_rules: &[&str],
    activation_profiles: &[&str],
) -> ResourceIndexPipelineFieldContract {
    ResourceIndexPipelineFieldContract {
        field_id: field_id.to_owned(),
        display_name: display_name.to_owned(),
        explanation: explanation.to_owned(),
        filling_requirement: filling_requirement.to_owned(),
        value_type,
        cardinality: if multiple {
            ResourceIndexPipelineFieldCardinality::Multiple
        } else {
            ResourceIndexPipelineFieldCardinality::Single
        },
        minimum_values: if producer == ResourceIndexPipelineFieldProducer::Script {
            0
        } else {
            1
        },
        maximum_values: if multiple { 32 } else { 1 },
        json_object_contract: None,
        scope,
        producer,
        unknown_policy,
        evidence_requirement,
        index_projection: Default::default(),
        quality_rules: strings(quality_rules),
        activation_profiles: strings(activation_profiles),
    }
}

#[cfg(test)]
mod stage1_identity_field_tests {
    use super::*;

    #[test]
    fn stage1_identity_catalog_is_small_stable_and_classification_independent() {
        let fields = builtin_stage1_identity_field_definitions();
        let ids = fields
            .iter()
            .map(|field| field.field_id.as_str())
            .collect::<Vec<_>>();

        assert_eq!(
            ids,
            vec![
                "identity.original_title",
                "identity.translated_titles",
                "identity.short_or_former_titles",
                "identity.responsible_entities",
                "identity.edition_or_version",
                "identity.release_time",
                "identity.parent_works",
                "identity.stable_identifiers",
            ]
        );
        assert!(fields.iter().all(|field| {
            field.scope == ResourceIndexPipelineFieldScope::ResourceItem
                && field.producer == ResourceIndexPipelineFieldProducer::Llm
                && field.activation_profiles.is_empty()
        }));
        assert_eq!(fields[0].minimum_values, 1);
        assert_eq!(fields[3].minimum_values, 1);
        assert_eq!(fields[1].minimum_values, 0);
        assert_eq!(fields[2].minimum_values, 0);
        assert!(fields[4..].iter().all(|field| field.minimum_values == 0));
        assert!(
            fields
                .iter()
                .all(|field| !field.filling_requirement.contains("提交暂无"))
        );
        for field_id in [
            "identity.original_title",
            "identity.responsible_entities",
            "identity.edition_or_version",
        ] {
            assert!(
                fields
                    .iter()
                    .find(|field| field.field_id == field_id)
                    .expect("stage1 missing-value field")
                    .filling_requirement
                    .contains("判为暂无")
            );
        }
        for field in fields {
            field.validate().expect("stage1 identity field validates");
        }
    }
}

fn port(
    port_id: &str,
    data_kind: ResourceIndexPipelineDataKind,
    allow_multiple: bool,
) -> ResourceIndexPipelinePort {
    ResourceIndexPipelinePort {
        port_id: port_id.to_owned(),
        data_kind,
        allow_multiple,
    }
}

fn edge(
    from_node: &str,
    from_port: &str,
    to_node: &str,
    to_port: &str,
) -> ResourceIndexPipelineEdge {
    ResourceIndexPipelineEdge {
        from_node: from_node.to_owned(),
        from_port: from_port.to_owned(),
        to_node: to_node.to_owned(),
        to_port: to_port.to_owned(),
    }
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

fn seal_compiled_plan(
    mut plan: ResourceIndexPipelineCompiledPlan,
) -> ResourceIndexPipelineCompiledPlan {
    plan.plan_hash.clear();
    let encoded = serde_json::to_vec(&plan).expect("compiled pipeline plan must serialize");
    let digest = Sha256::digest(encoded);
    let mut plan_hash = String::with_capacity(64);
    for byte in digest {
        write!(&mut plan_hash, "{byte:02x}").expect("writing to a String cannot fail");
    }
    plan.plan_hash = plan_hash;
    plan
}

fn compare_pipeline_definitions(
    left: &ResourceIndexPipelineDefinition,
    right: &ResourceIndexPipelineDefinition,
) -> std::cmp::Ordering {
    left.package_id
        .cmp(&right.package_id)
        .then_with(|| left.package_version.cmp(&right.package_version))
        .then_with(|| left.pipeline_id.cmp(&right.pipeline_id))
        .then_with(|| left.pipeline_version.cmp(&right.pipeline_version))
}

fn compare_compiled_plans(
    left: &ResourceIndexPipelineCompiledPlan,
    right: &ResourceIndexPipelineCompiledPlan,
) -> std::cmp::Ordering {
    left.package_id
        .cmp(&right.package_id)
        .then_with(|| left.package_version.cmp(&right.package_version))
        .then_with(|| left.pipeline_id.cmp(&right.pipeline_id))
        .then_with(|| left.pipeline_version.cmp(&right.pipeline_version))
        .then_with(|| left.profile_id.cmp(&right.profile_id))
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use super::*;

    #[test]
    fn builtins_auto_register_and_compile_one_plan_per_profile() {
        let catalog = resource_index_pipeline_catalog();
        assert!(catalog.validate().is_ok());
        assert_eq!(catalog.pipelines.len(), 7);
        assert_eq!(catalog.compiled_plans.len(), 21);
        assert_eq!(
            catalog
                .pipelines
                .iter()
                .filter(|pipeline| pipeline.role == ResourceIndexPipelineRole::PublishedRoot)
                .count(),
            1
        );
        assert!(catalog.compiled_plans.iter().all(|plan| {
            plan.plan_hash.len() == 64
                && plan
                    .plan_hash
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        }));
    }

    #[test]
    fn root_is_the_only_commit_authority() {
        let catalog = resource_index_pipeline_catalog();
        for pipeline in &catalog.pipelines {
            let commit_nodes = pipeline
                .nodes
                .iter()
                .filter(|node| node.kind == ResourceIndexPipelineNodeKind::Commit)
                .collect::<Vec<_>>();
            if pipeline.role == ResourceIndexPipelineRole::PublishedRoot {
                assert_eq!(commit_nodes.len(), 1);
                assert_eq!(
                    commit_nodes[0].node_id,
                    RESOURCE_INDEX_PIPELINE_TERMINAL_NODE_ID
                );
            } else {
                assert!(commit_nodes.is_empty());
            }
        }
    }

    #[test]
    fn root_materializes_text_artifacts_once_before_staging_for_every_profile() {
        let definition = published_root_pipeline();
        let materializers = definition
            .nodes
            .iter()
            .filter(|node| node.operation == MATERIALIZE_TEXT_ARTIFACTS_OPERATION)
            .collect::<Vec<_>>();
        assert_eq!(materializers.len(), 1);
        let materializer = materializers[0];
        assert_eq!(materializer.kind, ResourceIndexPipelineNodeKind::Script);
        assert!(materializer.activation_profiles.is_empty());
        assert!(materializer.field_contracts.is_empty());
        assert!(materializer.description.contains("YCR text artifacts"));
        assert!(
            materializer
                .description
                .contains("titles, leads, and opaque references")
        );
        assert_eq!(
            materializer
                .input_ports
                .iter()
                .map(|port| port.data_kind)
                .collect::<Vec<_>>(),
            vec![ResourceIndexPipelineDataKind::ResourcePackageSemanticIndex]
        );
        assert_eq!(
            materializer
                .output_ports
                .iter()
                .map(|port| port.data_kind)
                .collect::<Vec<_>>(),
            vec![ResourceIndexPipelineDataKind::ResourcePackageSemanticIndex]
        );
        assert_eq!(
            builtin_resource_index_operation_registry()
                .operation_kind(MATERIALIZE_TEXT_ARTIFACTS_OPERATION),
            Some(ResourceIndexPipelineNodeKind::Script)
        );

        for profile_id in [QUICK_PROFILE_ID, STUDY_PROFILE_ID, RESEARCH_PROFILE_ID] {
            let plan = seal_compiled_plan(
                definition
                    .compile_for_profile(profile_id)
                    .expect("root artifact boundary must compile for every profile"),
            );
            let ordinal = |node_id: &str| {
                plan.steps
                    .iter()
                    .position(|step| step.node_id == node_id)
                    .expect("required root step")
            };
            assert!(
                ordinal("aggregate_package_semantics")
                    < ordinal(MATERIALIZE_TEXT_ARTIFACTS_NODE_ID)
            );
            assert!(
                ordinal(MATERIALIZE_TEXT_ARTIFACTS_NODE_ID) < ordinal("validate_and_stage_index")
            );
            let materialize_step = plan
                .steps
                .iter()
                .find(|step| step.node_id == MATERIALIZE_TEXT_ARTIFACTS_NODE_ID)
                .expect("compiled materializer");
            assert_eq!(
                materialize_step.dependency_node_ids,
                vec!["aggregate_package_semantics"]
            );
            let stage_step = plan
                .steps
                .iter()
                .find(|step| step.node_id == "validate_and_stage_index")
                .expect("compiled stage step");
            assert!(
                stage_step
                    .dependency_node_ids
                    .iter()
                    .any(|node_id| node_id == MATERIALIZE_TEXT_ARTIFACTS_NODE_ID)
            );
            assert!(
                !stage_step
                    .dependency_node_ids
                    .iter()
                    .any(|node_id| node_id == "aggregate_package_semantics")
            );
            assert_eq!(plan.plan_hash.len(), 64);
        }

        let with_materializer = seal_compiled_plan(
            definition
                .compile_for_profile(RESEARCH_PROFILE_ID)
                .expect("materialized research root"),
        );
        let mut bypass = definition;
        bypass
            .nodes
            .retain(|node| node.node_id != MATERIALIZE_TEXT_ARTIFACTS_NODE_ID);
        bypass.edges.retain(|edge| {
            edge.from_node != MATERIALIZE_TEXT_ARTIFACTS_NODE_ID
                && edge.to_node != MATERIALIZE_TEXT_ARTIFACTS_NODE_ID
        });
        bypass.edges.push(edge(
            "aggregate_package_semantics",
            "package_semantic_index",
            "validate_and_stage_index",
            "package_semantic_index",
        ));
        let without_materializer = seal_compiled_plan(
            bypass
                .compile_for_profile(RESEARCH_PROFILE_ID)
                .expect("legacy direct research root"),
        );
        assert_ne!(with_materializer.plan_hash, without_materializer.plan_hash);
    }

    #[test]
    fn document_music_game_and_software_compile_all_profiles_incrementally() {
        let catalog = resource_index_pipeline_catalog();
        let item_plans = catalog
            .compiled_plans
            .iter()
            .filter(|plan| {
                plan.role == ResourceIndexPipelineRole::ResourceItem
                    && matches!(
                        plan.classification_id.as_str(),
                        "resource.document"
                            | "resource.game"
                            | "resource.music"
                            | "resource.software"
                    )
            })
            .collect::<Vec<_>>();
        assert_eq!(item_plans.len(), 12);

        for classification_id in [
            "resource.document",
            "resource.game",
            "resource.music",
            "resource.software",
        ] {
            let profiles = item_plans
                .iter()
                .filter(|plan| plan.classification_id == classification_id)
                .map(|plan| (plan.profile_id.as_str(), *plan))
                .collect::<BTreeMap<_, _>>();
            assert_eq!(profiles.len(), 3);
            let quick = profiles[QUICK_PROFILE_ID];
            let study = profiles[STUDY_PROFILE_ID];
            let research = profiles[RESEARCH_PROFILE_ID];
            assert!(quick.steps.len() < study.steps.len());
            assert!(study.steps.len() < research.steps.len());

            let quick_fields = field_ids(quick);
            let study_fields = field_ids(study);
            let research_fields = field_ids(research);
            assert!(quick_fields.is_subset(&study_fields));
            assert!(study_fields.is_subset(&research_fields));
            assert!(quick_fields.len() < study_fields.len());
            assert!(study_fields.len() < research_fields.len());
        }
    }

    #[test]
    fn game_and_software_keep_distinct_routes_while_reusing_the_static_field_plan() {
        let catalog = resource_index_pipeline_catalog();
        let game = catalog
            .pipelines
            .iter()
            .find(|pipeline| pipeline.applicability.classification_id == "resource.game")
            .expect("game pipeline");
        let software = catalog
            .pipelines
            .iter()
            .find(|pipeline| pipeline.applicability.classification_id == "resource.software")
            .expect("software pipeline");

        assert_eq!(game.pipeline_id, "resource.index_pipeline.game");
        assert_eq!(
            software.pipeline_id,
            "resource.index_pipeline.software_game"
        );
        assert_ne!(game.pipeline_id, software.pipeline_id);
        assert_eq!(game.pipeline_version, 1);
        assert_eq!(software.pipeline_version, 2);
        assert_eq!(game.category, ResourceIndexPipelineCategory::SoftwareGame);
        assert_eq!(
            software.category,
            ResourceIndexPipelineCategory::SoftwareGame
        );
        assert_eq!(
            game.nodes
                .iter()
                .flat_map(|node| &node.field_contracts)
                .map(|field| field.field_id.as_str())
                .collect::<Vec<_>>(),
            software
                .nodes
                .iter()
                .flat_map(|node| &node.field_contracts)
                .map(|field| field.field_id.as_str())
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn historical_software_game_snapshot_remains_valid_after_the_split() {
        let mut historical_software = software_pipeline();
        historical_software.pipeline_version = 1;
        historical_software.applicability = applicability(
            "resource.software",
            "Software or game",
            "Software packages and games indexed through static inspection without executing resource binaries.",
        );
        historical_software.display_name = "Software and game".to_owned();
        historical_software.description = "Inspect packages safely, then optionally add official release, installation, support, and sourced reputation information.".to_owned();
        let historical_catalog = compile_resource_index_pipeline_catalog(
            3,
            vec![published_root_pipeline(), historical_software],
        )
        .expect("historical catalog");
        let historical_snapshot = resource_index_pipeline_batch_snapshot_from_catalog(
            &historical_catalog,
            RESOURCE_INDEX_PIPELINE_PROFILE_QUICK,
        )
        .expect("historical snapshot");

        assert_eq!(historical_snapshot.catalog_generation, 3);
        assert_eq!(historical_snapshot.item_plans.len(), 1);
        assert_eq!(
            historical_snapshot.item_plans[0].classification_id,
            "resource.software"
        );
        assert_eq!(historical_snapshot.item_plans[0].pipeline_version, 1);
        historical_snapshot
            .validate()
            .expect("frozen version-one data remains readable");
        assert!(
            resource_index_pipeline_catalog()
                .pipelines
                .iter()
                .any(|pipeline| pipeline.applicability.classification_id == "resource.game")
        );
    }

    #[test]
    fn sample_set_covers_local_identity_reception_and_long_form_dimensions() {
        let catalog = resource_index_pipeline_catalog();
        let capabilities = catalog
            .pipelines
            .iter()
            .flat_map(|pipeline| &pipeline.nodes)
            .flat_map(|node| &node.capability_hints)
            .map(String::as_str)
            .collect::<BTreeSet<_>>();
        for expected in [
            "local_facts",
            "network_search",
            "identity_evidence",
            "reception_evidence",
            "long_form_generation",
        ] {
            assert!(capabilities.contains(expected), "missing {expected}");
        }

        let operation_sets = catalog
            .pipelines
            .iter()
            .filter(|pipeline| pipeline.role == ResourceIndexPipelineRole::ResourceItem)
            .map(|pipeline| {
                pipeline
                    .nodes
                    .iter()
                    .map(|node| node.operation.as_str())
                    .collect::<BTreeSet<_>>()
            })
            .collect::<Vec<_>>();
        assert!(operation_sets[0] != operation_sets[1]);
        assert!(operation_sets[1] != operation_sets[2]);
    }

    #[test]
    fn five_legacy_non_mixed_pipeline_ids_remain_registered() {
        let catalog = resource_index_pipeline_catalog();
        let pipeline_ids = catalog
            .pipelines
            .iter()
            .map(|pipeline| pipeline.pipeline_id.as_str())
            .collect::<BTreeSet<_>>();
        for expected in [
            "resource.index_pipeline.document_text",
            "resource.index_pipeline.game",
            "resource.index_pipeline.image_collection",
            "resource.index_pipeline.audio_music",
            "resource.index_pipeline.video_av",
            "resource.index_pipeline.software_game",
        ] {
            assert!(pipeline_ids.contains(expected), "missing {expected}");
        }
        assert!(catalog
            .pipelines
            .iter()
            .all(|pipeline| pipeline.category != ResourceIndexPipelineCategory::MixedCollection));
    }

    #[test]
    fn compiler_accepts_additional_versions_and_same_classification_profiles() {
        let root = published_root_pipeline();
        let first = document_pipeline();
        let mut alternate = first.clone();
        alternate.pipeline_id = "user.document.experimental".to_owned();
        alternate.pipeline_version = 2;
        alternate.display_name = "Experimental document profile".to_owned();
        let catalog = compile_resource_index_pipeline_catalog(99, vec![alternate, root, first])
            .expect("extensible compiled catalog");
        assert_eq!(catalog.pipelines.len(), 3);
        assert_eq!(catalog.compiled_plans.len(), 9);
        assert_eq!(
            catalog
                .pipelines
                .iter()
                .filter(|pipeline| {
                    pipeline.applicability.classification_id == "resource.document"
                })
                .count(),
            2
        );
    }

    #[test]
    fn compiler_keeps_pipeline_id_bound_to_one_logical_identity_across_versions() {
        let root = published_root_pipeline();
        let first = document_pipeline();
        let mut next_version = first.clone();
        next_version.package_version += 1;
        next_version.pipeline_version += 1;
        compile_resource_index_pipeline_catalog(
            98,
            vec![root.clone(), first.clone(), next_version],
        )
        .expect("versions of one logical pipeline remain extensible");

        let mut package_rebind = first.clone();
        package_rebind.package_id = "user.resource.hijack".to_owned();
        package_rebind.pipeline_version += 1;
        let mut role_rebind = first.clone();
        role_rebind.role = ResourceIndexPipelineRole::Enrichment;
        role_rebind.pipeline_version += 1;
        let mut classification_rebind = first.clone();
        classification_rebind.applicability.classification_id = "resource.dataset".to_owned();
        classification_rebind.pipeline_version += 1;

        for conflict in [package_rebind, role_rebind, classification_rebind] {
            let error = compile_resource_index_pipeline_catalog(
                99,
                vec![root.clone(), first.clone(), conflict],
            )
            .expect_err("one pipeline ID cannot be rebound to another logical identity");
            assert_eq!(
                error.kind(),
                ResourceIndexPipelineCompileErrorKind::Contract
            );
        }
    }

    #[test]
    fn compiler_rejects_unexecutable_item_work_and_field_budgets_at_activation() {
        let root = published_root_pipeline();
        let over_work = budget_test_item_pipeline(33, 0);
        assert_eq!(
            compile_resource_index_pipeline_catalog(100, vec![root.clone(), over_work])
                .expect_err("33 paid item nodes cannot fit one checkpoint")
                .kind(),
            ResourceIndexPipelineCompileErrorKind::Contract
        );

        let boundary_work = budget_test_item_pipeline(
            yichen_contracts::RESOURCE_INDEX_PIPELINE_MAX_ITEM_LLM_WORK,
            0,
        );
        boundary_work
            .validate()
            .expect("the exact work-boundary definition satisfies every non-budget contract");
        compile_resource_index_pipeline_catalog(101, vec![root.clone(), boundary_work])
            .expect("30 item nodes plus the two required root nodes is the legal boundary");

        let over_fields = budget_test_item_pipeline(
            9,
            yichen_contracts::RESOURCE_MANAGER_MAX_PIPELINE_FIELDS + 1,
        );
        assert_eq!(
            compile_resource_index_pipeline_catalog(102, vec![root.clone(), over_fields])
                .expect_err("compiled item fields cannot exceed durable projection capacity")
                .kind(),
            ResourceIndexPipelineCompileErrorKind::Contract
        );

        let boundary_fields =
            budget_test_item_pipeline(8, yichen_contracts::RESOURCE_MANAGER_MAX_PIPELINE_FIELDS);
        compile_resource_index_pipeline_catalog(103, vec![root, boundary_fields])
            .expect("the formal 512-field item projection boundary remains accepted");
    }

    #[test]
    fn snapshot_accepts_the_exact_multi_pipeline_work_boundary() {
        let root = published_root_pipeline();
        let first = budget_test_item_pipeline(15, 0);
        let mut second = first.clone();
        second.pipeline_id = "user.resource.pipeline.budget_test_secondary".to_owned();
        second.applicability.classification_id = "resource.budget_test_secondary".to_owned();
        let catalog = compile_resource_index_pipeline_catalog(104, vec![root, first, second])
            .expect("two independently legal item plans");
        let snapshot = resource_index_pipeline_batch_snapshot_from_catalog(
            &catalog,
            RESOURCE_INDEX_PIPELINE_PROFILE_QUICK,
        )
        .expect("legal boundary snapshot");

        assert_eq!(
            snapshot
                .conservative_llm_work_upper_bound(2)
                .expect("two 15-node plans plus two root nodes"),
            yichen_contracts::RESOURCE_INDEX_PIPELINE_MAX_LLM_WORK
        );
    }

    #[test]
    fn snapshot_freezes_catalog_only_classifications_and_loads_historical_shape() {
        let snapshot =
            resource_index_pipeline_batch_snapshot(RESOURCE_INDEX_PIPELINE_PROFILE_QUICK)
                .expect("built-in snapshot");
        assert_eq!(snapshot.classification_definitions.len(), 6);

        let mut historical_value = serde_json::to_value(&snapshot).expect("snapshot JSON");
        historical_value
            .as_object_mut()
            .expect("snapshot object")
            .remove("classification_definitions");
        let historical =
            serde_json::from_value::<ResourceIndexPipelineBatchSnapshot>(historical_value)
                .expect("historical snapshot");
        assert!(historical.classification_definitions.is_empty());
        historical
            .validate()
            .expect("historical snapshot remains valid");

        let mut catalog_only = snapshot;
        catalog_only.item_plans.clear();
        catalog_only.classification_definitions = vec![ResourceIndexClassificationDefinition {
            classification_id: "resource.unstructured".to_owned(),
            display_name: "Unstructured resource".to_owned(),
            explanation: "A resource classified in Stage 1 without a downstream pipeline."
                .to_owned(),
        }];
        catalog_only
            .validate()
            .expect("a frozen classification does not require a downstream pipeline");
    }

    #[test]
    fn snapshot_selects_highest_pipeline_then_package_version_and_keeps_old_freeze() {
        let root = published_root_pipeline();
        let first = document_pipeline();
        let first_pipeline_version = first.pipeline_version;
        let old_catalog =
            compile_resource_index_pipeline_catalog(40, vec![root.clone(), first.clone()])
                .expect("old catalog");
        let old_snapshot = resource_index_pipeline_batch_snapshot_from_catalog(
            &old_catalog,
            RESOURCE_INDEX_PIPELINE_PROFILE_STUDY,
        )
        .expect("old snapshot");

        let mut higher_pipeline = first.clone();
        higher_pipeline.pipeline_version = first.pipeline_version + 1;
        let mut higher_package = higher_pipeline.clone();
        higher_package.package_version = first.package_version + 1;
        let next_catalog = compile_resource_index_pipeline_catalog(
            41,
            vec![root, higher_package.clone(), first, higher_pipeline],
        )
        .expect("multi-version catalog");
        let next_snapshot = resource_index_pipeline_batch_snapshot_from_catalog(
            &next_catalog,
            RESOURCE_INDEX_PIPELINE_PROFILE_STUDY,
        )
        .expect("new snapshot");

        assert_eq!(old_snapshot.item_plans.len(), 1);
        assert_eq!(
            old_snapshot.item_plans[0].pipeline_version,
            first_pipeline_version
        );
        assert_eq!(old_snapshot.catalog_generation, 40);
        assert_eq!(next_snapshot.item_plans.len(), 1);
        assert_eq!(
            next_snapshot.item_plans[0].pipeline_version,
            higher_package.pipeline_version
        );
        assert_eq!(
            next_snapshot.item_plans[0].package_version,
            higher_package.package_version
        );
        assert_eq!(next_snapshot.catalog_generation, 41);
        assert_eq!(
            old_snapshot.item_plans[0].pipeline_version,
            first_pipeline_version
        );
    }

    #[test]
    fn frozen_snapshot_requires_globally_unique_pipeline_ids_distinct_from_root() {
        let snapshot =
            resource_index_pipeline_batch_snapshot(RESOURCE_INDEX_PIPELINE_PROFILE_STUDY)
                .expect("built-in frozen snapshot");
        assert!(snapshot.item_plans.len() >= 3);

        let mut root_collision = snapshot.clone();
        root_collision.item_plans[2].pipeline_id = root_collision.root_plan.pipeline_id.clone();
        assert!(
            root_collision.validate().is_err(),
            "an item plan cannot reuse the root runtime lookup identity"
        );

        let mut item_collision = snapshot;
        item_collision.item_plans[1].pipeline_id = item_collision.item_plans[0].pipeline_id.clone();
        assert!(
            item_collision.validate().is_err(),
            "active item plans must remain globally unique by pipeline ID"
        );
    }

    #[test]
    fn historical_snapshot_without_object_shapes_still_validates_but_new_definition_does_not() {
        let snapshot =
            resource_index_pipeline_batch_snapshot(RESOURCE_INDEX_PIPELINE_PROFILE_RESEARCH)
                .expect("built-in frozen snapshot");
        let mut historical = serde_json::to_value(snapshot).expect("snapshot JSON");
        fn remove_object_shapes(value: &mut serde_json::Value) {
            match value {
                serde_json::Value::Array(values) => {
                    for value in values {
                        remove_object_shapes(value);
                    }
                }
                serde_json::Value::Object(object) => {
                    object.remove("json_object_contract");
                    for value in object.values_mut() {
                        remove_object_shapes(value);
                    }
                }
                _ => {}
            }
        }
        remove_object_shapes(&mut historical);
        let historical = serde_json::from_value::<ResourceIndexPipelineBatchSnapshot>(historical)
            .expect("historical snapshot deserialization");
        historical
            .validate()
            .expect("accepted historical snapshot remains resumable");
        assert!(
            historical
                .item_plans
                .iter()
                .flat_map(|plan| &plan.steps)
                .flat_map(|step| &step.fields)
                .any(|compiled| compiled.field.value_type
                    == ResourceIndexPipelineFieldValueType::JsonObject
                    && compiled.field.json_object_contract.is_none())
        );

        let mut new_definition = document_pipeline();
        let object_field = new_definition
            .nodes
            .iter_mut()
            .flat_map(|node| &mut node.field_contracts)
            .find(|field| field.value_type == ResourceIndexPipelineFieldValueType::JsonObject)
            .expect("built-in object field");
        object_field.json_object_contract = None;
        assert!(
            new_definition.validate().is_err(),
            "a newly compiled object field must declare its shape"
        );
    }

    #[test]
    fn compiler_rejects_unregistered_operations_before_catalog_activation() {
        let root = published_root_pipeline();
        let mut invalid = document_pipeline();
        let node = invalid
            .nodes
            .iter_mut()
            .find(|node| node.kind == ResourceIndexPipelineNodeKind::Llm)
            .expect("LLM node");
        node.operation = "resource.index.operation_typo".to_owned();
        let error = compile_resource_index_pipeline_catalog(99, vec![root, invalid])
            .expect_err("unknown operation must be isolated before activation");
        assert_eq!(
            error.kind(),
            ResourceIndexPipelineCompileErrorKind::UnknownOperation
        );
        assert_eq!(error.operation(), Some("resource.index.operation_typo"));
    }

    #[test]
    fn every_compiled_field_keeps_its_full_prompt_contract() {
        for plan in resource_index_pipeline_catalog().compiled_plans {
            for step in plan.steps {
                for compiled in step.fields {
                    assert_eq!(
                        compiled.prompt_projection,
                        compiled.field.prompt_projection()
                    );
                    for required in [
                        &compiled.field.field_id,
                        &compiled.field.display_name,
                        &compiled.field.explanation,
                        &compiled.field.filling_requirement,
                    ] {
                        assert!(compiled.prompt_projection.contains(required));
                    }
                }
            }
        }
    }

    #[test]
    fn llm_nodes_use_workbench_default_and_classification_only_advertises_local_compatibility() {
        let catalog = resource_index_pipeline_catalog();
        for node in catalog
            .pipelines
            .iter()
            .flat_map(|pipeline| &pipeline.nodes)
            .filter(|node| node.kind == ResourceIndexPipelineNodeKind::Llm)
        {
            assert_eq!(
                node.execution_binding,
                Some(ResourceIndexModelBindingIntent::UseDefault)
            );
        }
        let classifier = catalog
            .pipelines
            .iter()
            .flat_map(|pipeline| &pipeline.nodes)
            .find(|node| node.node_id == "classify_and_resolve_items")
            .expect("classification node");
        assert!(
            classifier
                .capability_hints
                .iter()
                .any(|hint| hint == "local_small_model_compatible")
        );
        assert_eq!(
            classifier.execution_binding,
            Some(ResourceIndexModelBindingIntent::UseDefault)
        );
    }

    #[test]
    fn plan_hash_is_stable_and_changes_with_field_binding_or_version() {
        let first = resource_index_pipeline_catalog();
        let second = resource_index_pipeline_catalog();
        assert_eq!(
            first
                .compiled_plans
                .iter()
                .map(|plan| &plan.plan_hash)
                .collect::<Vec<_>>(),
            second
                .compiled_plans
                .iter()
                .map(|plan| &plan.plan_hash)
                .collect::<Vec<_>>()
        );

        let base = document_pipeline();
        let base_plan = seal_compiled_plan(
            base.compile_for_profile(STUDY_PROFILE_ID)
                .expect("base study plan"),
        );

        let mut changed_field = base.clone();
        changed_field
            .nodes
            .iter_mut()
            .flat_map(|node| &mut node.field_contracts)
            .find(|field| field.field_id == "document.creators")
            .expect("creator field")
            .filling_requirement
            .push_str(" Keep authority identifiers when available.");
        let changed_field_plan = seal_compiled_plan(
            changed_field
                .compile_for_profile(STUDY_PROFILE_ID)
                .expect("changed field plan"),
        );
        assert_ne!(base_plan.plan_hash, changed_field_plan.plan_hash);

        let mut changed_binding = base.clone();
        changed_binding
            .nodes
            .iter_mut()
            .find(|node| node.node_id == "search_document_identity")
            .expect("identity node")
            .execution_binding = Some(ResourceIndexModelBindingIntent::Explicit {
            channel_id: "research-channel".to_owned(),
            model_id: "research-model".to_owned(),
        });
        let changed_binding_plan = seal_compiled_plan(
            changed_binding
                .compile_for_profile(STUDY_PROFILE_ID)
                .expect("changed binding plan"),
        );
        assert_ne!(base_plan.plan_hash, changed_binding_plan.plan_hash);

        let mut changed_output_budget = base.clone();
        changed_output_budget
            .nodes
            .iter_mut()
            .find(|node| node.node_id == "search_document_identity")
            .expect("identity node")
            .max_output_tokens = Some(32_768);
        let changed_output_budget_plan = seal_compiled_plan(
            changed_output_budget
                .compile_for_profile(STUDY_PROFILE_ID)
                .expect("changed output-budget plan"),
        );
        assert_ne!(base_plan.plan_hash, changed_output_budget_plan.plan_hash);

        let mut changed_classification_description = base.clone();
        changed_classification_description
            .applicability
            .description
            .push_str(" Include verified research datasets.");
        let changed_classification_description_plan = seal_compiled_plan(
            changed_classification_description
                .compile_for_profile(STUDY_PROFILE_ID)
                .expect("changed classification description plan"),
        );
        assert_ne!(
            base_plan.plan_hash,
            changed_classification_description_plan.plan_hash
        );

        let mut changed_version = base;
        changed_version.pipeline_version += 1;
        let changed_version_plan = seal_compiled_plan(
            changed_version
                .compile_for_profile(STUDY_PROFILE_ID)
                .expect("changed version plan"),
        );
        assert_ne!(base_plan.plan_hash, changed_version_plan.plan_hash);
    }

    #[test]
    fn software_sample_never_executes_resource_binaries() {
        let pipeline = software_pipeline();
        let probe = pipeline
            .nodes
            .iter()
            .find(|node| node.node_id == "probe_software_local_facts")
            .expect("software probe");
        assert!(probe.description.contains("without executing binaries"));
        assert!(pipeline.nodes.iter().any(|node| {
            node.node_id == "enforce_static_software_boundary"
                && node.kind == ResourceIndexPipelineNodeKind::Policy
        }));
    }

    fn field_ids(plan: &ResourceIndexPipelineCompiledPlan) -> BTreeSet<&str> {
        plan.steps
            .iter()
            .flat_map(|step| &step.fields)
            .map(|field| field.field.field_id.as_str())
            .collect()
    }
}
