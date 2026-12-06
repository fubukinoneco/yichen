use yichen_contracts::{
    RESOURCE_STAGE2_SCHEMA_ID, RESOURCE_STAGE2_SCHEMA_VERSION,
    ResourceIndexClassificationDefinition, ResourceIndexPipelineDataKind,
    ResourceIndexPipelineEdge, ResourceIndexPipelineEvidenceRequirement,
    ResourceIndexPipelineFieldCardinality, ResourceIndexPipelineFieldContract,
    ResourceIndexPipelineFieldIndexProjection, ResourceIndexPipelineFieldProducer,
    ResourceIndexPipelineFieldScope, ResourceIndexPipelineFieldValueType,
    ResourceIndexPipelineJsonObjectContract, ResourceIndexPipelineJsonObjectPropertyContract,
    ResourceIndexPipelineNodeKind, ResourceIndexPipelinePort, ResourceIndexPipelineUnknownPolicy,
    ResourceIndexSchemaManifest, ResourceStage2CanvasAnnotation,
    ResourceStage2CanvasAnnotationAnchor, ResourceStage2CanvasPosition,
    ResourceStage2ClassificationCatalogAggregate, ResourceStage2ClassificationCatalogVersion,
    ResourceStage2PipelineBinding, ResourceStage2PipelineCatalogAggregate,
    ResourceStage2PipelineEntry, ResourceStage2PipelineNode, ResourceStage2PipelineNodeConfig,
    ResourceStage2PipelineVersion, ResourceStage2PromptEntry,
    default_resource_index_classification_definitions, resource_index_schema_manifest_sha256,
};

use super::{
    RESOURCE_STAGE2_PUBLICATION_STAGE_ID, Stage2DomainError, validate_stage2_catalogs,
    validate_stage2_pipeline_catalog_for_storage,
};

pub const RESOURCE_STAGE2_SEED_TEXT_CLASSIFICATION_ID: &str = "resource.document";
pub const RESOURCE_STAGE2_SEED_MUSIC_CLASSIFICATION_ID: &str = "resource.music";
pub const RESOURCE_STAGE2_SEED_GAME_CLASSIFICATION_ID: &str = "resource.game";
pub const RESOURCE_STAGE2_SEED_IMAGE_CLASSIFICATION_ID: &str = "resource.image";
pub const RESOURCE_STAGE2_SEED_SOFTWARE_CLASSIFICATION_ID: &str = "resource.software";
pub const RESOURCE_STAGE2_SEED_VIDEO_CLASSIFICATION_ID: &str = "resource.video";
/// Compatibility alias for call sites that historically treated the first
/// seed as the default route. The first seed is now the text pipeline.
pub const RESOURCE_STAGE2_SEED_DEFAULT_CLASSIFICATION_ID: &str =
    RESOURCE_STAGE2_SEED_TEXT_CLASSIFICATION_ID;
/// Compatibility alias used by generic multi-pipeline tests and old callers.
/// No archive classification is published by the current seed catalog.
pub const RESOURCE_STAGE2_SEED_ALT_CLASSIFICATION_ID: &str =
    RESOURCE_STAGE2_SEED_MUSIC_CLASSIFICATION_ID;
pub const RESOURCE_STAGE2_SEED_TEXT_PIPELINE_ID: &str = "stage2.text_review";
pub const RESOURCE_STAGE2_SEED_MUSIC_PIPELINE_ID: &str = "stage2.music_review";
pub const RESOURCE_STAGE2_SEED_GAME_PIPELINE_ID: &str = "stage2.game_review";
pub const RESOURCE_STAGE2_SEED_IMAGE_PIPELINE_ID: &str = "stage2.image_review";
pub const RESOURCE_STAGE2_SEED_SOFTWARE_PIPELINE_ID: &str = "stage2.software_review";
pub const RESOURCE_STAGE2_SEED_VIDEO_PIPELINE_ID: &str = "stage2.video_review";
pub const RESOURCE_STAGE2_SEED_DEFAULT_PIPELINE_ID: &str = RESOURCE_STAGE2_SEED_TEXT_PIPELINE_ID;
pub const RESOURCE_STAGE2_SEED_ALT_PIPELINE_ID: &str = RESOURCE_STAGE2_SEED_MUSIC_PIPELINE_ID;
pub const RESOURCE_STAGE2_SEED_CATALOG_VERSION: u64 = 5;
pub const RESOURCE_STAGE2_SEED_PIPELINE_VERSION: u64 = 5;

const LEGACY_GENERAL_CLASSIFICATION_ID: &str = "resource.general";
const LEGACY_TEXT_CLASSIFICATION_ID: &str = "resource.text";
const LEGACY_ARCHIVE_CLASSIFICATION_ID: &str = "resource.archive_register";
const LEGACY_GENERAL_PIPELINE_ID: &str = "stage2.general_review";
const LEGACY_ARCHIVE_PIPELINE_ID: &str = "stage2.archive_register";

pub fn seed_stage2_catalogs(
    created_at_unix_ms: u64,
) -> Result<
    (
        ResourceStage2ClassificationCatalogAggregate,
        ResourceStage2PipelineCatalogAggregate,
    ),
    Stage2DomainError,
> {
    if created_at_unix_ms == 0 {
        return Err(Stage2DomainError::validation(
            "seed catalog timestamp must be positive",
        ));
    }
    let stage1_definitions = default_resource_index_classification_definitions();
    let shared = |classification_id: &str| {
        stage1_definitions
            .iter()
            .find(|definition| definition.classification_id == classification_id)
            .cloned()
            .ok_or_else(|| {
                Stage2DomainError::validation(format!(
                    "shared Stage 1 classification {classification_id} is missing"
                ))
            })
    };
    let text = shared(RESOURCE_STAGE2_SEED_TEXT_CLASSIFICATION_ID)?;
    let music = shared(RESOURCE_STAGE2_SEED_MUSIC_CLASSIFICATION_ID)?;
    let game = shared(RESOURCE_STAGE2_SEED_GAME_CLASSIFICATION_ID)?;
    let image = shared(RESOURCE_STAGE2_SEED_IMAGE_CLASSIFICATION_ID)?;
    let software = shared(RESOURCE_STAGE2_SEED_SOFTWARE_CLASSIFICATION_ID)?;
    let video = shared(RESOURCE_STAGE2_SEED_VIDEO_CLASSIFICATION_ID)?;
    let classifications = ResourceStage2ClassificationCatalogAggregate {
        catalog_id: "stage2.classifications".to_owned(),
        generation: RESOURCE_STAGE2_SEED_CATALOG_VERSION,
        draft: None,
        versions: vec![ResourceStage2ClassificationCatalogVersion {
            version: RESOURCE_STAGE2_SEED_CATALOG_VERSION,
            definitions: stage1_definitions,
            // Compatibility storage only. New sessions resolve the exact
            // frozen Stage 1 definition and never consult these mappings.
            legacy_mappings: Vec::new(),
            published_at_unix_ms: created_at_unix_ms,
        }],
    };

    let text_pipeline = build_review_pipeline(
        RESOURCE_STAGE2_SEED_TEXT_PIPELINE_ID,
        RESOURCE_STAGE2_SEED_PIPELINE_VERSION,
        "文本信息管道",
        "填写资源说明、百科、标签、题材、评论和有来源的学术评价原文。",
        text.clone(),
        vec![
            classification_tag_task(
                "text_genre_tags",
                "文本题材标签",
                "文本材料的主题、题材、体裁或论述类型。",
                "为 text_genre_tags 填写 0 到 16 个稳定、去重的文本题材、体裁或论述类型标签，不需要来源；没有可靠标签时按缺失编码提交“暂无”。复查标签属于当前资源后使用 submit_stage2_node_result 提交。",
            ),
            academic_assessment_task(),
        ],
        created_at_unix_ms,
    )?;
    let music_pipeline = build_review_pipeline(
        RESOURCE_STAGE2_SEED_MUSIC_PIPELINE_ID,
        RESOURCE_STAGE2_SEED_PIPELINE_VERSION,
        "音乐评述管道",
        "填写资源说明、百科、标签、音乐风格和有来源的评论原文。",
        music.clone(),
        vec![classification_tag_task(
            "music_style_tags",
            "音乐风格标签",
            "音乐的风格、流派或听感标签。",
            "为 music_style_tags 填写 0 到 16 个稳定、去重的音乐风格或流派标签，不需要来源；没有可靠标签时按缺失编码提交“暂无”。复查标签属于当前资源后使用 submit_stage2_node_result 提交。",
        )],
        created_at_unix_ms,
    )?;
    let game_pipeline = build_review_pipeline(
        RESOURCE_STAGE2_SEED_GAME_PIPELINE_ID,
        RESOURCE_STAGE2_SEED_PIPELINE_VERSION,
        "游戏评述管道",
        "填写资源说明、百科、标签、游戏分类和有来源的评论原文。",
        game.clone(),
        vec![classification_tag_task(
            "game_category_tags",
            "游戏分类标签",
            "游戏的作品类型、平台或玩法分类标签。",
            "为 game_category_tags 填写 0 到 16 个稳定、去重的游戏类型、平台或玩法标签，不需要来源；没有可靠标签时按缺失编码提交“暂无”。复查标签属于当前资源后使用 submit_stage2_node_result 提交。",
        )],
        created_at_unix_ms,
    )?;
    let image_pipeline = build_review_pipeline(
        RESOURCE_STAGE2_SEED_IMAGE_PIPELINE_ID,
        RESOURCE_STAGE2_SEED_PIPELINE_VERSION,
        "图像信息管道",
        "填写图像资源说明、百科、标签和有来源的评论原文。",
        image.clone(),
        Vec::new(),
        created_at_unix_ms,
    )?;
    let software_pipeline = build_review_pipeline(
        RESOURCE_STAGE2_SEED_SOFTWARE_PIPELINE_ID,
        RESOURCE_STAGE2_SEED_PIPELINE_VERSION,
        "软件信息管道",
        "填写非游戏软件资源说明、百科、标签和有来源的评论原文。",
        software.clone(),
        Vec::new(),
        created_at_unix_ms,
    )?;
    let video_pipeline = build_review_pipeline(
        RESOURCE_STAGE2_SEED_VIDEO_PIPELINE_ID,
        RESOURCE_STAGE2_SEED_PIPELINE_VERSION,
        "视频信息管道",
        "填写视频资源说明、百科、标签和有来源的评论原文。",
        video.clone(),
        Vec::new(),
        created_at_unix_ms,
    )?;
    let pipelines = ResourceStage2PipelineCatalogAggregate {
        catalog_id: "stage2.pipelines".to_owned(),
        generation: RESOURCE_STAGE2_SEED_CATALOG_VERSION,
        additional_prompt: String::new(),
        pipelines: vec![
            ResourceStage2PipelineEntry {
                pipeline_id: RESOURCE_STAGE2_SEED_TEXT_PIPELINE_ID.to_owned(),
                draft: None,
                versions: vec![text_pipeline],
            },
            ResourceStage2PipelineEntry {
                pipeline_id: RESOURCE_STAGE2_SEED_MUSIC_PIPELINE_ID.to_owned(),
                draft: None,
                versions: vec![music_pipeline],
            },
            ResourceStage2PipelineEntry {
                pipeline_id: RESOURCE_STAGE2_SEED_GAME_PIPELINE_ID.to_owned(),
                draft: None,
                versions: vec![game_pipeline],
            },
            ResourceStage2PipelineEntry {
                pipeline_id: RESOURCE_STAGE2_SEED_IMAGE_PIPELINE_ID.to_owned(),
                draft: None,
                versions: vec![image_pipeline],
            },
            ResourceStage2PipelineEntry {
                pipeline_id: RESOURCE_STAGE2_SEED_SOFTWARE_PIPELINE_ID.to_owned(),
                draft: None,
                versions: vec![software_pipeline],
            },
            ResourceStage2PipelineEntry {
                pipeline_id: RESOURCE_STAGE2_SEED_VIDEO_PIPELINE_ID.to_owned(),
                draft: None,
                versions: vec![video_pipeline],
            },
        ],
        bindings: vec![
            ResourceStage2PipelineBinding {
                classification_id: RESOURCE_STAGE2_SEED_TEXT_CLASSIFICATION_ID.to_owned(),
                stage_id: RESOURCE_STAGE2_PUBLICATION_STAGE_ID.to_owned(),
                pipeline_id: RESOURCE_STAGE2_SEED_TEXT_PIPELINE_ID.to_owned(),
                pipeline_version: RESOURCE_STAGE2_SEED_PIPELINE_VERSION,
            },
            ResourceStage2PipelineBinding {
                classification_id: RESOURCE_STAGE2_SEED_MUSIC_CLASSIFICATION_ID.to_owned(),
                stage_id: RESOURCE_STAGE2_PUBLICATION_STAGE_ID.to_owned(),
                pipeline_id: RESOURCE_STAGE2_SEED_MUSIC_PIPELINE_ID.to_owned(),
                pipeline_version: RESOURCE_STAGE2_SEED_PIPELINE_VERSION,
            },
            ResourceStage2PipelineBinding {
                classification_id: RESOURCE_STAGE2_SEED_GAME_CLASSIFICATION_ID.to_owned(),
                stage_id: RESOURCE_STAGE2_PUBLICATION_STAGE_ID.to_owned(),
                pipeline_id: RESOURCE_STAGE2_SEED_GAME_PIPELINE_ID.to_owned(),
                pipeline_version: RESOURCE_STAGE2_SEED_PIPELINE_VERSION,
            },
            ResourceStage2PipelineBinding {
                classification_id: RESOURCE_STAGE2_SEED_IMAGE_CLASSIFICATION_ID.to_owned(),
                stage_id: RESOURCE_STAGE2_PUBLICATION_STAGE_ID.to_owned(),
                pipeline_id: RESOURCE_STAGE2_SEED_IMAGE_PIPELINE_ID.to_owned(),
                pipeline_version: RESOURCE_STAGE2_SEED_PIPELINE_VERSION,
            },
            ResourceStage2PipelineBinding {
                classification_id: RESOURCE_STAGE2_SEED_SOFTWARE_CLASSIFICATION_ID.to_owned(),
                stage_id: RESOURCE_STAGE2_PUBLICATION_STAGE_ID.to_owned(),
                pipeline_id: RESOURCE_STAGE2_SEED_SOFTWARE_PIPELINE_ID.to_owned(),
                pipeline_version: RESOURCE_STAGE2_SEED_PIPELINE_VERSION,
            },
            ResourceStage2PipelineBinding {
                classification_id: RESOURCE_STAGE2_SEED_VIDEO_CLASSIFICATION_ID.to_owned(),
                stage_id: RESOURCE_STAGE2_PUBLICATION_STAGE_ID.to_owned(),
                pipeline_id: RESOURCE_STAGE2_SEED_VIDEO_PIPELINE_ID.to_owned(),
                pipeline_version: RESOURCE_STAGE2_SEED_PIPELINE_VERSION,
            },
        ],
    };
    validate_stage2_catalogs(&classifications, &pipelines)?;
    Ok((classifications, pipelines))
}

/// Upgrades only the exact built-in catalog shipped before the 2026-08 Stage 2
/// rebuild. Published versions are retained so frozen sessions remain
/// executable; the six current pipelines are appended at the seed version and
/// become the only current bindings. Any authored or unfamiliar catalog is left
/// untouched.
pub fn upgrade_legacy_stage2_seed_catalogs(
    current_classifications: &ResourceStage2ClassificationCatalogAggregate,
    current_pipelines: &ResourceStage2PipelineCatalogAggregate,
    published_at_unix_ms: u64,
) -> Result<
    Option<(
        ResourceStage2ClassificationCatalogAggregate,
        ResourceStage2PipelineCatalogAggregate,
    )>,
    Stage2DomainError,
> {
    if !is_legacy_builtin_seed(current_classifications, current_pipelines) {
        return Ok(None);
    }

    let (target_classifications, target_pipelines) = seed_stage2_catalogs(published_at_unix_ms)?;
    let target_classification_version = target_classifications
        .versions
        .last()
        .cloned()
        .ok_or_else(|| {
            Stage2DomainError::validation("current seed classification version is missing")
        })?;

    let mut upgraded_classifications = current_classifications.clone();
    upgraded_classifications.generation = current_classifications
        .generation
        .checked_add(1)
        .ok_or_else(|| Stage2DomainError::validation("classification generation overflow"))?;
    upgraded_classifications
        .versions
        .push(target_classification_version);

    let mut upgraded_pipelines = current_pipelines.clone();
    upgraded_pipelines.generation = current_pipelines
        .generation
        .checked_add(1)
        .ok_or_else(|| Stage2DomainError::validation("pipeline generation overflow"))?;
    for target_entry in target_pipelines.pipelines {
        let target_version = target_entry.versions.into_iter().next().ok_or_else(|| {
            Stage2DomainError::validation("current seed pipeline version is missing")
        })?;
        if let Some(entry) = upgraded_pipelines
            .pipelines
            .iter_mut()
            .find(|entry| entry.pipeline_id == target_entry.pipeline_id)
        {
            entry.versions.push(target_version);
        } else {
            upgraded_pipelines
                .pipelines
                .push(ResourceStage2PipelineEntry {
                    pipeline_id: target_entry.pipeline_id,
                    draft: None,
                    versions: vec![target_version],
                });
        }
    }
    upgraded_pipelines.bindings = target_pipelines.bindings;

    validate_stage2_catalogs(&upgraded_classifications, &upgraded_pipelines)?;
    Ok(Some((upgraded_classifications, upgraded_pipelines)))
}

/// Pipeline-only migration for the production Stage 2 catalog. The legacy
/// classification aggregate is deliberately not consulted: it is retained,
/// when present, only so historical sessions can be inspected exactly.
pub fn upgrade_builtin_stage2_pipeline_catalog(
    current: &ResourceStage2PipelineCatalogAggregate,
    published_at_unix_ms: u64,
) -> Result<Option<ResourceStage2PipelineCatalogAggregate>, Stage2DomainError> {
    let allowed_pipeline_ids = std::collections::BTreeSet::from([
        LEGACY_GENERAL_PIPELINE_ID,
        LEGACY_ARCHIVE_PIPELINE_ID,
        RESOURCE_STAGE2_SEED_TEXT_PIPELINE_ID,
        RESOURCE_STAGE2_SEED_MUSIC_PIPELINE_ID,
        RESOURCE_STAGE2_SEED_GAME_PIPELINE_ID,
        RESOURCE_STAGE2_SEED_IMAGE_PIPELINE_ID,
        RESOURCE_STAGE2_SEED_SOFTWARE_PIPELINE_ID,
        RESOURCE_STAGE2_SEED_VIDEO_PIPELINE_ID,
    ]);
    if current.catalog_id != "stage2.pipelines"
        || current.pipelines.is_empty()
        || current.pipelines.iter().any(|entry| {
            entry.draft.is_some() || !allowed_pipeline_ids.contains(entry.pipeline_id.as_str())
        })
        || current.bindings.iter().any(|binding| {
            binding.stage_id != RESOURCE_STAGE2_PUBLICATION_STAGE_ID
                || !allowed_pipeline_ids.contains(binding.pipeline_id.as_str())
        })
    {
        return Ok(None);
    }
    // A saved node prompt is published as the next immutable pipeline version.
    // It is no longer the built-in seed and must never be rebound back to the
    // current built-in version on
    // startup.
    if current.pipelines.iter().any(|entry| {
        entry
            .versions
            .iter()
            .any(|version| version.version > RESOURCE_STAGE2_SEED_PIPELINE_VERSION)
    }) || current
        .bindings
        .iter()
        .any(|binding| binding.pipeline_version > RESOURCE_STAGE2_SEED_PIPELINE_VERSION)
    {
        return Ok(None);
    }
    let (_, target) = seed_stage2_catalogs(published_at_unix_ms)?;
    if current.bindings == target.bindings
        && target.pipelines.iter().all(|target_entry| {
            current.pipelines.iter().any(|entry| {
                entry.pipeline_id == target_entry.pipeline_id
                    && entry.versions.iter().any(|version| {
                        version.version == RESOURCE_STAGE2_SEED_PIPELINE_VERSION
                            && Some(version) == target_entry.versions.first()
                    })
            })
        })
    {
        return Ok(None);
    }

    let mut upgraded = current.clone();
    upgraded.generation = current
        .generation
        .checked_add(1)
        .ok_or_else(|| Stage2DomainError::validation("pipeline generation overflow"))?;
    for target_entry in target.pipelines {
        let target_version = target_entry.versions.into_iter().next().ok_or_else(|| {
            Stage2DomainError::validation("current seed pipeline version is missing")
        })?;
        if let Some(entry) = upgraded
            .pipelines
            .iter_mut()
            .find(|entry| entry.pipeline_id == target_entry.pipeline_id)
        {
            if let Some(existing) = entry
                .versions
                .iter()
                .find(|version| version.version == target_version.version)
            {
                if existing != &target_version {
                    return Ok(None);
                }
            } else {
                entry.versions.push(target_version);
            }
        } else {
            upgraded.pipelines.push(ResourceStage2PipelineEntry {
                pipeline_id: target_entry.pipeline_id,
                draft: None,
                versions: vec![target_version],
            });
        }
    }
    upgraded.bindings = target.bindings;
    validate_stage2_pipeline_catalog_for_storage(&upgraded)?;
    Ok(Some(upgraded))
}

fn is_legacy_builtin_seed(
    classifications: &ResourceStage2ClassificationCatalogAggregate,
    pipelines: &ResourceStage2PipelineCatalogAggregate,
) -> bool {
    if classifications.catalog_id != "stage2.classifications"
        || pipelines.catalog_id != "stage2.pipelines"
        || classifications.draft.is_some()
        || pipelines
            .pipelines
            .iter()
            .any(|entry| entry.draft.is_some())
        || classifications.versions.len() != 1
        || classifications.versions[0].version != 1
    {
        return false;
    }
    let classification_ids = classifications.versions[0]
        .definitions
        .iter()
        .map(|definition| definition.classification_id.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    let expected_classification_ids = std::collections::BTreeSet::from([
        LEGACY_GENERAL_CLASSIFICATION_ID,
        RESOURCE_STAGE2_SEED_MUSIC_CLASSIFICATION_ID,
        RESOURCE_STAGE2_SEED_GAME_CLASSIFICATION_ID,
        LEGACY_TEXT_CLASSIFICATION_ID,
        LEGACY_ARCHIVE_CLASSIFICATION_ID,
    ]);
    if classification_ids != expected_classification_ids
        || !classifications.versions[0].legacy_mappings.is_empty()
    {
        return false;
    }

    let pipeline_ids = pipelines
        .pipelines
        .iter()
        .map(|entry| entry.pipeline_id.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    let expected_pipeline_ids = std::collections::BTreeSet::from([
        LEGACY_GENERAL_PIPELINE_ID,
        RESOURCE_STAGE2_SEED_MUSIC_PIPELINE_ID,
        RESOURCE_STAGE2_SEED_GAME_PIPELINE_ID,
        RESOURCE_STAGE2_SEED_TEXT_PIPELINE_ID,
        LEGACY_ARCHIVE_PIPELINE_ID,
    ]);
    if pipeline_ids != expected_pipeline_ids
        || pipelines
            .pipelines
            .iter()
            .any(|entry| entry.versions.len() != 1 || entry.versions[0].version != 1)
        || pipelines.bindings.len() != 5
        || !legacy_pipeline_fields_match(
            pipelines,
            LEGACY_GENERAL_PIPELINE_ID,
            &["comment_review", "encyclopedia", "reading_review", "tags"],
        )
        || !legacy_pipeline_fields_match(
            pipelines,
            RESOURCE_STAGE2_SEED_MUSIC_PIPELINE_ID,
            &[
                "comment_review",
                "encyclopedia",
                "music_style_tags",
                "reading_review",
                "tags",
            ],
        )
        || !legacy_pipeline_fields_match(
            pipelines,
            RESOURCE_STAGE2_SEED_GAME_PIPELINE_ID,
            &[
                "comment_review",
                "encyclopedia",
                "game_category_tags",
                "reading_review",
                "tags",
            ],
        )
        || !legacy_pipeline_fields_match(
            pipelines,
            RESOURCE_STAGE2_SEED_TEXT_PIPELINE_ID,
            &[
                "comment_review",
                "encyclopedia",
                "reading_review",
                "tags",
                "text_genre_tags",
                "text_is_academic",
            ],
        )
        || !legacy_pipeline_fields_match(
            pipelines,
            LEGACY_ARCHIVE_PIPELINE_ID,
            &["access_restrictions", "archive_coverage", "reference_links"],
        )
    {
        return false;
    }

    pipelines.bindings.iter().all(|binding| {
        binding.stage_id == RESOURCE_STAGE2_PUBLICATION_STAGE_ID
            && binding.pipeline_version == 1
            && matches!(
                (
                    binding.classification_id.as_str(),
                    binding.pipeline_id.as_str()
                ),
                (LEGACY_GENERAL_CLASSIFICATION_ID, LEGACY_GENERAL_PIPELINE_ID)
                    | (
                        RESOURCE_STAGE2_SEED_MUSIC_CLASSIFICATION_ID,
                        RESOURCE_STAGE2_SEED_MUSIC_PIPELINE_ID
                    )
                    | (
                        RESOURCE_STAGE2_SEED_GAME_CLASSIFICATION_ID,
                        RESOURCE_STAGE2_SEED_GAME_PIPELINE_ID
                    )
                    | (
                        LEGACY_TEXT_CLASSIFICATION_ID,
                        RESOURCE_STAGE2_SEED_TEXT_PIPELINE_ID
                    )
                    | (LEGACY_ARCHIVE_CLASSIFICATION_ID, LEGACY_ARCHIVE_PIPELINE_ID)
            )
    })
}

fn legacy_pipeline_fields_match(
    pipelines: &ResourceStage2PipelineCatalogAggregate,
    pipeline_id: &str,
    expected: &[&str],
) -> bool {
    let Some(version) = pipelines
        .pipelines
        .iter()
        .find(|entry| entry.pipeline_id == pipeline_id)
        .and_then(|entry| entry.versions.first())
    else {
        return false;
    };
    let actual = version
        .output_manifest
        .field_definitions
        .iter()
        .map(|field| field.field_id.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    let expected = expected
        .iter()
        .copied()
        .collect::<std::collections::BTreeSet<_>>();
    actual == expected
}

struct SeedTask {
    node_id: String,
    title: String,
    field: ResourceIndexPipelineFieldContract,
    task_template: String,
    required_features: Vec<String>,
    note: String,
}

fn build_review_pipeline(
    _pipeline_id: &str,
    version: u64,
    display_name: &str,
    description: &str,
    classification: ResourceIndexClassificationDefinition,
    extra_tasks: Vec<SeedTask>,
    created_at_unix_ms: u64,
) -> Result<ResourceStage2PipelineVersion, Stage2DomainError> {
    let mut tasks = vec![resource_definition_task(), encyclopedia_task(), tags_task()];
    tasks.extend(extra_tasks);
    tasks.push(comment_task());

    let mut manifest = ResourceIndexSchemaManifest {
        schema_manifest_sha256: "0".repeat(64),
        stage_id: RESOURCE_STAGE2_PUBLICATION_STAGE_ID.to_owned(),
        schema_id: RESOURCE_STAGE2_SCHEMA_ID.to_owned(),
        schema_version: u64::from(RESOURCE_STAGE2_SCHEMA_VERSION),
        field_definitions: tasks.iter().map(|task| task.field.clone()).collect(),
        classification_definitions: vec![classification],
        created_at_unix_ms,
    };
    manifest.schema_manifest_sha256 = resource_index_schema_manifest_sha256(&manifest)
        .map_err(|error| Stage2DomainError::validation(error.to_string()))?;

    let mut prompts = Vec::with_capacity(tasks.len());
    let mut nodes = vec![ResourceStage2PipelineNode {
        node_id: "input".to_owned(),
        kind: ResourceIndexPipelineNodeKind::Script,
        title: "读取第一阶段身份".to_owned(),
        description: "读取原名、作者或责任主体、版本和正式分类。".to_owned(),
        config: ResourceStage2PipelineNodeConfig::FixedInput,
        input_ports: Vec::new(),
        output_ports: vec![port("out")],
        output_field_ids: Vec::new(),
        required_features: Vec::new(),
        position: position(0.0),
        note: "脚本只构造三个身份字段；节点之间不继承模型上下文。".to_owned(),
    }];
    let mut edges = Vec::with_capacity(tasks.len() + 1);
    let mut previous_node = "input".to_owned();
    for (index, task) in tasks.iter().enumerate() {
        let prompt_id = format!("prompt-{}", task.node_id);
        prompts.push(ResourceStage2PromptEntry {
            prompt_entry_id: prompt_id.clone(),
            goal: task.task_template.clone(),
            method_guidance: String::new(),
            extra_requirements: String::new(),
        });
        nodes.push(ResourceStage2PipelineNode {
            node_id: task.node_id.clone(),
            kind: ResourceIndexPipelineNodeKind::Llm,
            title: task.title.clone(),
            description: task.field.explanation.clone(),
            config: ResourceStage2PipelineNodeConfig::PromptStep {
                prompt_entry_id: prompt_id,
            },
            input_ports: vec![port("in")],
            output_ports: vec![port("out")],
            output_field_ids: vec![task.field.field_id.clone()],
            required_features: task.required_features.clone(),
            position: position((index + 1) as f64 * 240.0),
            note: task.note.clone(),
        });
        edges.push(edge(&previous_node, &task.node_id));
        previous_node = task.node_id.clone();
    }

    nodes.push(ResourceStage2PipelineNode {
        node_id: "complete".to_owned(),
        kind: ResourceIndexPipelineNodeKind::Commit,
        title: "列入第二阶段审查表".to_owned(),
        description: "所有节点都已明确提交内容或暂无结果后列入人工审查。".to_owned(),
        config: ResourceStage2PipelineNodeConfig::Completion,
        input_ports: vec![port("in")],
        output_ports: Vec::new(),
        output_field_ids: Vec::new(),
        required_features: Vec::new(),
        position: position((tasks.len() + 1) as f64 * 240.0),
        note: "没有独立的最终核查节点；准确性复查属于每个节点自己的任务。".to_owned(),
    });
    edges.push(edge(&previous_node, "complete"));

    Ok(ResourceStage2PipelineVersion {
        version,
        display_name: display_name.to_owned(),
        description: description.to_owned(),
        entry_node_id: "input".to_owned(),
        terminal_node_id: "complete".to_owned(),
        prompts,
        nodes,
        edges,
        annotations: vec![ResourceStage2CanvasAnnotation {
            annotation_id: "main-flow".to_owned(),
            text: "每个模型节点都是独立任务：三个身份字段加当前节点完整提示词。".to_owned(),
            anchor: ResourceStage2CanvasAnnotationAnchor::Canvas,
            position: ResourceStage2CanvasPosition { x: 0.0, y: -140.0 },
        }],
        output_schema_manifest_sha256: manifest.schema_manifest_sha256.clone(),
        output_manifest: manifest,
        published_at_unix_ms: created_at_unix_ms,
    })
}

fn resource_definition_task() -> SeedTask {
    SeedTask {
        node_id: "resource-definition".to_owned(),
        title: "填写资源说明".to_owned(),
        field: text_field(
            "resource_definition",
            "资源说明",
            "一段简短、客观的资源说明。",
            "只说明这个资源是什么，不重复第一阶段身份，不写评价或宣传语；无法可靠填写时提交暂无。",
            ResourceIndexPipelineFieldValueType::Text,
            ResourceIndexPipelineFieldCardinality::Single,
            0,
            1,
            ResourceIndexPipelineUnknownPolicy::Allowed,
        ),
        task_template: "为已确定身份的资源填写简短、客观的 resource_definition，只说明它是什么，不评价、不猜测；没有可靠内容时按缺失编码提交“暂无”。复查内容属于当前资源后使用 submit_stage2_node_result 提交。".to_owned(),
        required_features: Vec::new(),
        note: "普通语义节点；只写 resource_definition，不搜索或改写资源身份。".to_owned(),
    }
}

fn encyclopedia_task() -> SeedTask {
    SeedTask {
        node_id: "encyclopedia".to_owned(),
        title: "索引百科".to_owned(),
        field: encyclopedia_field(),
        task_template: "始终用 search_wikipedia 和 read_wikipedia_page 查询维基百科；仅当 search_baidu_baike 和 read_baidu_baike 都已暴露时再查询百度百科。任一来源有可靠词条即可填写中性 encyclopedia；两方都有时合并去重。百科 API 技术故障时，可用网页搜索定位公开百科页面，再用 read_web_page_full 读取正文。按 {article} 填写，并把实际使用的百科 URL 放入 sources；没有可靠词条时按缺失编码提交“暂无”，不要自行撰写。复查正文、来源和资源归属后使用 submit_stage2_node_result 提交。".to_owned(),
        required_features: vec!["web_search".to_owned()],
        note: "search_wikipedia 与 read_wikipedia_page 是始终可用的基础路径。search_baidu_baike 与 read_baidu_baike 由宿主按当前用户的 Key 配置条件暴露；模型只能在两个工具都实际可用时调用。API 技术故障后的公开网页来源用 read_web_page_full 读取完整正文。".to_owned(),
    }
}

fn tags_task() -> SeedTask {
    SeedTask {
        node_id: "tags".to_owned(),
        title: "填写标签".to_owned(),
        field: text_field(
            "tags",
            "标签",
            "便于检索和筛选的主题、形式或用途标签。",
            "填写 1 到 16 个稳定、去重的短标签；标签是第二阶段唯一必填字段。",
            ResourceIndexPipelineFieldValueType::Text,
            ResourceIndexPipelineFieldCardinality::Multiple,
            1,
            16,
            ResourceIndexPipelineUnknownPolicy::Forbidden,
        ),
        task_template: "为 tags 填写 1 到 16 个稳定、去重的主题、形式或用途标签，不需要来源。tags 是必填字段：必须从已给资源身份或内容产出至少 1 个合格标签，不得提交“暂无”。复查标签属于当前资源后使用 submit_stage2_node_result 提交。".to_owned(),
        required_features: Vec::new(),
        note: "唯一必填节点；不要求来源。".to_owned(),
    }
}

fn encyclopedia_field() -> ResourceIndexPipelineFieldContract {
    ResourceIndexPipelineFieldContract {
        field_id: "encyclopedia".to_owned(),
        display_name: "百科说明".to_owned(),
        explanation: "基于实际可用的维基百科与可选百度百科词条形成的中性百科说明。".to_owned(),
        filling_requirement:
            "维基百科始终查询，百度百科仅在工具可用时查询；缺少一方不阻断。实际使用的词条 URL 只放在字段 sources，没有可靠词条时提交暂无。".to_owned(),
        value_type: ResourceIndexPipelineFieldValueType::JsonObject,
        cardinality: ResourceIndexPipelineFieldCardinality::Single,
        minimum_values: 0,
        maximum_values: 1,
        json_object_contract: Some(ResourceIndexPipelineJsonObjectContract {
            allow_additional_properties: false,
            properties: vec![ResourceIndexPipelineJsonObjectPropertyContract {
                property_id: "article".to_owned(),
                display_name: "百科正文".to_owned(),
                explanation: "综合实际找到的百科词条后形成的中性说明正文。".to_owned(),
                filling_requirement: "说明对象、背景、主要特征和必要版本边界。".to_owned(),
                value_type: ResourceIndexPipelineFieldValueType::LongText,
                cardinality: ResourceIndexPipelineFieldCardinality::Single,
                minimum_values: 1,
                maximum_values: 1,
            }],
        }),
        scope: ResourceIndexPipelineFieldScope::ResourceItem,
        producer: ResourceIndexPipelineFieldProducer::Llm,
        unknown_policy: ResourceIndexPipelineUnknownPolicy::Allowed,
        evidence_requirement: ResourceIndexPipelineEvidenceRequirement::Optional,
        index_projection: ResourceIndexPipelineFieldIndexProjection::Searchable,
        quality_rules: Vec::new(),
        activation_profiles: Vec::new(),
    }
}

fn comment_task() -> SeedTask {
    SeedTask {
        node_id: "comment-review".to_owned(),
        title: "索引评论、评价和文章".to_owned(),
        field: quoted_source_field(
            "comment",
            "评论、评价和文章",
            "与当前资源直接相关的外部评论、评价或文章完整原文。",
        ),
        task_template: "搜索与当前资源直接相关的评论、评价或文章，定位页面后用 read_web_page_full 读取完整正文。只收录来源原文，不写原创评论、不用搜索摘要代替正文；每条按 {kind, title, author?, url, full_text} 填写，并把 url 同时放入 comment.sources。找不到完整原文或原文超过可提交容量时，按缺失编码提交“暂无”，不得截断或摘要。复查原文、来源和资源归属后使用 submit_stage2_node_result 提交。".to_owned(),
        required_features: vec!["web_search".to_owned()],
        note: "全文引用节点；网页搜索只用于定位来源，read_web_page_full 读取页面完整文本响应，搜索结果摘要不是完整原文。完整原文超过可提交容量时不得截断或摘要，必须提交暂无。站点需要专用读取方式时应在该分类节点内扩展。".to_owned(),
    }
}

fn academic_assessment_task() -> SeedTask {
    SeedTask {
        node_id: "field-text_academic_assessment".to_owned(),
        title: "索引学术评价原文".to_owned(),
        field: quoted_source_field(
            "text_academic_assessment",
            "学术评价原文",
            "外部来源对当前文本学术属性或学术价值的完整评价原文。",
        ),
        task_template: "搜索外部来源对当前文本资源学术属性或价值的评价，定位页面后用 read_web_page_full 读取完整正文。只收录原文，不自行判断 is_academic，不生成置信度或理由；每条按 {kind, title, author?, url, full_text} 填写，并把 url 同时放入 text_academic_assessment.sources。找不到完整原文或原文超过容量时，按缺失编码提交“暂无”，不得截断或摘要。复查原文、来源和资源归属后使用 submit_stage2_node_result 提交。".to_owned(),
        required_features: vec!["web_search".to_owned()],
        note: "来源全文节点；用 read_web_page_full 读取页面完整文本响应，替代旧 boolean/confidence/reason 判断。完整原文超过可提交容量时不得截断或摘要，必须提交暂无。".to_owned(),
    }
}

fn classification_tag_task(
    field_id: &str,
    display_name: &str,
    explanation: &str,
    task_template: &str,
) -> SeedTask {
    SeedTask {
        node_id: format!("field-{field_id}"),
        title: format!("填写 {display_name}"),
        field: text_field(
            field_id,
            display_name,
            explanation,
            "填写 0 到 16 个稳定、去重的短标签；不能确认时提交暂无。",
            ResourceIndexPipelineFieldValueType::Text,
            ResourceIndexPipelineFieldCardinality::Multiple,
            0,
            16,
            ResourceIndexPipelineUnknownPolicy::Allowed,
        ),
        task_template: task_template.to_owned(),
        required_features: Vec::new(),
        note: "分类专属标签节点；不要求来源。".to_owned(),
    }
}

fn quoted_source_field(
    field_id: &str,
    display_name: &str,
    explanation: &str,
) -> ResourceIndexPipelineFieldContract {
    ResourceIndexPipelineFieldContract {
        field_id: field_id.to_owned(),
        display_name: display_name.to_owned(),
        explanation: explanation.to_owned(),
        filling_requirement: "每条记录都必须保留完整原文和来源 URL；找不到时整个字段提交暂无。"
            .to_owned(),
        value_type: ResourceIndexPipelineFieldValueType::JsonObject,
        cardinality: ResourceIndexPipelineFieldCardinality::Multiple,
        minimum_values: 0,
        maximum_values: 32,
        json_object_contract: Some(ResourceIndexPipelineJsonObjectContract {
            allow_additional_properties: false,
            properties: vec![
                ResourceIndexPipelineJsonObjectPropertyContract {
                    property_id: "kind".to_owned(),
                    display_name: "内容类型".to_owned(),
                    explanation: "评论、评价、访谈或文章等来源内容类型。".to_owned(),
                    filling_requirement: "使用来源实际内容类型。".to_owned(),
                    value_type: ResourceIndexPipelineFieldValueType::Text,
                    cardinality: ResourceIndexPipelineFieldCardinality::Single,
                    minimum_values: 1,
                    maximum_values: 1,
                },
                ResourceIndexPipelineJsonObjectPropertyContract {
                    property_id: "title".to_owned(),
                    display_name: "来源标题".to_owned(),
                    explanation: "被引用页面或文章的完整标题。".to_owned(),
                    filling_requirement: "保留来源标题原文。".to_owned(),
                    value_type: ResourceIndexPipelineFieldValueType::Text,
                    cardinality: ResourceIndexPipelineFieldCardinality::Single,
                    minimum_values: 1,
                    maximum_values: 1,
                },
                ResourceIndexPipelineJsonObjectPropertyContract {
                    property_id: "author".to_owned(),
                    display_name: "来源作者".to_owned(),
                    explanation: "来源明确署名的作者或机构。".to_owned(),
                    filling_requirement: "来源未署名时可省略。".to_owned(),
                    value_type: ResourceIndexPipelineFieldValueType::Text,
                    cardinality: ResourceIndexPipelineFieldCardinality::Single,
                    minimum_values: 0,
                    maximum_values: 1,
                },
                ResourceIndexPipelineJsonObjectPropertyContract {
                    property_id: "url".to_owned(),
                    display_name: "来源链接".to_owned(),
                    explanation: "完整原文所在的稳定 HTTP(S) 链接。".to_owned(),
                    filling_requirement: "每条记录必填。".to_owned(),
                    value_type: ResourceIndexPipelineFieldValueType::Url,
                    cardinality: ResourceIndexPipelineFieldCardinality::Single,
                    minimum_values: 1,
                    maximum_values: 1,
                },
                ResourceIndexPipelineJsonObjectPropertyContract {
                    property_id: "full_text".to_owned(),
                    display_name: "完整原文".to_owned(),
                    explanation: "来源中的完整评论、评价或文章正文。".to_owned(),
                    filling_requirement: "必须是完整引用，不得改写、总结或只填摘要。".to_owned(),
                    value_type: ResourceIndexPipelineFieldValueType::LongText,
                    cardinality: ResourceIndexPipelineFieldCardinality::Single,
                    minimum_values: 1,
                    maximum_values: 1,
                },
            ],
        }),
        scope: ResourceIndexPipelineFieldScope::ResourceItem,
        producer: ResourceIndexPipelineFieldProducer::Llm,
        unknown_policy: ResourceIndexPipelineUnknownPolicy::Allowed,
        evidence_requirement: ResourceIndexPipelineEvidenceRequirement::Required,
        index_projection: ResourceIndexPipelineFieldIndexProjection::Searchable,
        quality_rules: Vec::new(),
        activation_profiles: Vec::new(),
    }
}

#[allow(clippy::too_many_arguments)]
fn text_field(
    field_id: &str,
    display_name: &str,
    explanation: &str,
    filling_requirement: &str,
    value_type: ResourceIndexPipelineFieldValueType,
    cardinality: ResourceIndexPipelineFieldCardinality,
    minimum_values: u16,
    maximum_values: u16,
    unknown_policy: ResourceIndexPipelineUnknownPolicy,
) -> ResourceIndexPipelineFieldContract {
    ResourceIndexPipelineFieldContract {
        field_id: field_id.to_owned(),
        display_name: display_name.to_owned(),
        explanation: explanation.to_owned(),
        filling_requirement: filling_requirement.to_owned(),
        value_type,
        cardinality,
        minimum_values,
        maximum_values,
        json_object_contract: None,
        scope: ResourceIndexPipelineFieldScope::ResourceItem,
        producer: ResourceIndexPipelineFieldProducer::Llm,
        unknown_policy,
        evidence_requirement: ResourceIndexPipelineEvidenceRequirement::Optional,
        index_projection: ResourceIndexPipelineFieldIndexProjection::Searchable,
        quality_rules: Vec::new(),
        activation_profiles: Vec::new(),
    }
}

fn port(port_id: &str) -> ResourceIndexPipelinePort {
    ResourceIndexPipelinePort {
        port_id: port_id.to_owned(),
        data_kind: ResourceIndexPipelineDataKind::PublishedFactSnapshot,
        allow_multiple: false,
    }
}

fn edge(from_node: &str, to_node: &str) -> ResourceIndexPipelineEdge {
    ResourceIndexPipelineEdge {
        from_node: from_node.to_owned(),
        from_port: "out".to_owned(),
        to_node: to_node.to_owned(),
        to_port: "in".to_owned(),
    }
}

fn position(x: f64) -> ResourceStage2CanvasPosition {
    ResourceStage2CanvasPosition { x, y: 80.0 }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use super::*;
    use crate::stage2::stage2_all_pipeline_fields;

    #[test]
    fn seeds_bind_every_stage1_classification_to_one_independent_pipeline() {
        let (classifications, pipelines) = seed_stage2_catalogs(1_000).expect("seed catalogs");
        assert_eq!(
            classifications.versions[0].version,
            RESOURCE_STAGE2_SEED_CATALOG_VERSION
        );
        assert!(
            pipelines.bindings.iter().all(|binding| {
                binding.pipeline_version == RESOURCE_STAGE2_SEED_PIPELINE_VERSION
            })
        );
        assert_eq!(classifications.versions[0].definitions.len(), 6);
        assert_eq!(pipelines.pipelines.len(), 6);
        assert_eq!(pipelines.bindings.len(), 6);
        assert_eq!(
            classifications.versions[0].definitions,
            default_resource_index_classification_definitions()
        );
        assert!(
            classifications.versions[0]
                .definitions
                .iter()
                .all(|definition| !matches!(
                    definition.classification_id.as_str(),
                    "resource.general" | "resource.archive_register"
                ))
        );
        assert!(classifications.versions[0].legacy_mappings.is_empty());
        assert_eq!(
            pipelines
                .bindings
                .iter()
                .map(|binding| binding.classification_id.as_str())
                .collect::<BTreeSet<_>>(),
            BTreeSet::from([
                "resource.document",
                "resource.game",
                "resource.image",
                "resource.music",
                "resource.software",
                "resource.video",
            ])
        );
        assert_eq!(
            pipelines
                .bindings
                .iter()
                .map(|binding| binding.pipeline_id.as_str())
                .collect::<BTreeSet<_>>()
                .len(),
            6
        );

        let fields_for = |pipeline_id: &str| {
            pipelines
                .pipelines
                .iter()
                .find(|entry| entry.pipeline_id == pipeline_id)
                .expect("pipeline")
                .versions[0]
                .output_manifest
                .field_definitions
                .iter()
                .map(|field| field.field_id.as_str())
                .collect::<BTreeSet<_>>()
        };
        let text = fields_for(RESOURCE_STAGE2_SEED_TEXT_PIPELINE_ID);
        let music = fields_for(RESOURCE_STAGE2_SEED_MUSIC_PIPELINE_ID);
        let game = fields_for(RESOURCE_STAGE2_SEED_GAME_PIPELINE_ID);
        let image = fields_for(RESOURCE_STAGE2_SEED_IMAGE_PIPELINE_ID);
        let software = fields_for(RESOURCE_STAGE2_SEED_SOFTWARE_PIPELINE_ID);
        let video = fields_for(RESOURCE_STAGE2_SEED_VIDEO_PIPELINE_ID);
        for fields in [&text, &music, &game, &image, &software, &video] {
            assert!(fields.contains("resource_definition"));
            assert!(fields.contains("encyclopedia"));
            assert!(fields.contains("comment"));
            assert!(fields.contains("tags"));
            assert!(!fields.contains("comment_review"));
            assert!(!fields.contains("reading_review"));
        }
        assert!(text.contains("text_genre_tags"));
        assert!(text.contains("text_academic_assessment"));
        assert!(music.contains("music_style_tags"));
        assert!(game.contains("game_category_tags"));

        let text_pipeline = &pipelines.pipelines[0].versions[0];
        assert_eq!(
            text_pipeline
                .nodes
                .iter()
                .map(|node| node.node_id.as_str())
                .collect::<Vec<_>>(),
            vec![
                "input",
                "resource-definition",
                "encyclopedia",
                "tags",
                "field-text_genre_tags",
                "field-text_academic_assessment",
                "comment-review",
                "complete",
            ]
        );
        assert_eq!(text_pipeline.terminal_node_id, "complete");
        assert!(!text_pipeline.nodes.iter().any(|node| matches!(
            &node.config,
            ResourceStage2PipelineNodeConfig::FinalVerification { .. }
        )));
        assert!(text_pipeline.prompts.iter().all(|prompt| {
            !prompt.goal.trim().is_empty()
                && prompt.goal.contains("submit_stage2_node_result")
                && prompt.goal.contains("提交“暂无”")
                && prompt.goal.contains("复查")
                && !prompt.goal.contains("resource_stage2_write")
                && prompt.method_guidance.is_empty()
                && prompt.extra_requirements.is_empty()
        }));
        for pipeline in &pipelines.pipelines {
            for field in &pipeline.versions[0].output_manifest.field_definitions {
                if field.field_id == "tags" {
                    assert_eq!(field.minimum_values, 1);
                    assert_eq!(
                        field.unknown_policy,
                        ResourceIndexPipelineUnknownPolicy::Forbidden
                    );
                } else {
                    assert_eq!(
                        field.minimum_values, 0,
                        "{} must be optional",
                        field.field_id
                    );
                    assert_eq!(
                        field.unknown_policy,
                        ResourceIndexPipelineUnknownPolicy::Allowed
                    );
                }
            }
        }

        let prompt_for = |node_id: &str| {
            let node = text_pipeline
                .nodes
                .iter()
                .find(|node| node.node_id == node_id)
                .expect("task node");
            let ResourceStage2PipelineNodeConfig::PromptStep { prompt_entry_id } = &node.config
            else {
                panic!("task node must reference one prompt");
            };
            text_pipeline
                .prompts
                .iter()
                .find(|prompt| prompt.prompt_entry_id == *prompt_entry_id)
                .expect("task prompt")
        };
        let encyclopedia_prompt = prompt_for("encyclopedia");
        assert!(encyclopedia_prompt.goal.contains("百度百科"));
        assert!(encyclopedia_prompt.goal.contains("search_baidu_baike"));
        assert!(encyclopedia_prompt.goal.contains("read_baidu_baike"));
        assert!(encyclopedia_prompt.goal.contains("search_wikipedia"));
        assert!(encyclopedia_prompt.goal.contains("read_wikipedia_page"));
        assert!(encyclopedia_prompt.goal.contains("read_web_page_full"));
        assert!(
            encyclopedia_prompt
                .goal
                .contains("仅当 search_baidu_baike 和 read_baidu_baike 都已暴露时")
        );
        assert!(encyclopedia_prompt.goal.contains("两方都有时合并去重"));
        assert!(encyclopedia_prompt.goal.contains("不要自行撰写"));
        assert!(encyclopedia_prompt.goal.contains("百科 URL"));
        assert!(encyclopedia_prompt.goal.contains("sources"));
        assert!(!encyclopedia_prompt.goal.contains("source_titles"));
        assert!(!encyclopedia_prompt.goal.contains("source_urls"));
        assert!(!encyclopedia_prompt.goal.contains("正文结尾"));
        let encyclopedia_node = text_pipeline
            .nodes
            .iter()
            .find(|node| node.node_id == "encyclopedia")
            .expect("encyclopedia node");
        assert!(encyclopedia_node.note.contains("始终可用的基础路径"));
        assert!(encyclopedia_node.note.contains("条件暴露"));
        assert!(!encyclopedia_node.note.contains("YICHEN_RESOURCE_STAGE2"));
        assert_eq!(encyclopedia_node.required_features, vec!["web_search"]);
        let encyclopedia_field = text_pipeline
            .output_manifest
            .field_definitions
            .iter()
            .find(|field| field.field_id == "encyclopedia")
            .expect("encyclopedia field");
        assert_eq!(
            encyclopedia_field
                .json_object_contract
                .as_ref()
                .expect("encyclopedia object")
                .properties
                .iter()
                .map(|property| property.property_id.as_str())
                .collect::<Vec<_>>(),
            ["article"]
        );

        for field_id in ["comment", "text_academic_assessment"] {
            let field = text_pipeline
                .output_manifest
                .field_definitions
                .iter()
                .find(|field| field.field_id == field_id)
                .expect("quoted source field");
            assert_eq!(
                field.cardinality,
                ResourceIndexPipelineFieldCardinality::Multiple
            );
            assert_eq!(
                field.evidence_requirement,
                ResourceIndexPipelineEvidenceRequirement::Required
            );
            let properties = field
                .json_object_contract
                .as_ref()
                .expect("quoted source object")
                .properties
                .iter()
                .map(|property| property.property_id.as_str())
                .collect::<BTreeSet<_>>();
            assert_eq!(
                properties,
                BTreeSet::from(["author", "full_text", "kind", "title", "url"])
            );
            assert!(!properties.contains("is_academic"));
            assert!(!properties.contains("confidence"));
            assert!(!properties.contains("reason"));
        }
        assert!(
            prompt_for("comment-review")
                .goal
                .contains("comment.sources")
        );
        assert!(
            prompt_for("comment-review")
                .goal
                .contains("原文超过可提交容量")
        );
        assert!(
            prompt_for("comment-review")
                .goal
                .contains("read_web_page_full")
        );
        assert!(prompt_for("comment-review").goal.contains("不得截断或摘要"));
        assert!(
            prompt_for("field-text_academic_assessment")
                .goal
                .contains("text_academic_assessment.sources")
        );
        assert!(
            prompt_for("field-text_academic_assessment")
                .goal
                .contains("原文超过容量")
        );
        assert!(
            prompt_for("field-text_academic_assessment")
                .goal
                .contains("不得截断或摘要")
        );
        assert!(
            prompt_for("field-text_academic_assessment")
                .goal
                .contains("read_web_page_full")
        );
        for node_id in ["comment-review", "field-text_academic_assessment"] {
            let node = text_pipeline
                .nodes
                .iter()
                .find(|node| node.node_id == node_id)
                .expect("full-text node");
            assert!(node.note.contains("超过可提交容量时不得截断或摘要"));
        }

        let all_fields = stage2_all_pipeline_fields(&pipelines).expect("aggregate fields");
        let all_ids = all_fields
            .iter()
            .map(|field| field.field_id.as_str())
            .collect::<BTreeSet<_>>();
        assert!(all_ids.contains("comment"));
        assert!(all_ids.contains("music_style_tags"));
        assert!(all_ids.contains("text_academic_assessment"));
    }

    #[test]
    fn every_seed_pipeline_has_one_executable_path_through_all_nodes_to_completion() {
        let (_, pipelines) = seed_stage2_catalogs(1_000).expect("seed catalogs");

        for entry in &pipelines.pipelines {
            let pipeline = entry.versions.first().expect("seed pipeline version");
            let ordered = crate::stage2::stage2_topological_order(pipeline)
                .expect("seed pipeline must be acyclic and connected");
            assert_eq!(ordered.len(), pipeline.nodes.len(), "{}", entry.pipeline_id);
            assert_eq!(ordered.first(), Some(&pipeline.entry_node_id));
            assert_eq!(ordered.last(), Some(&pipeline.terminal_node_id));

            let terminal = pipeline
                .nodes
                .iter()
                .find(|node| node.node_id == pipeline.terminal_node_id)
                .expect("terminal node");
            assert!(matches!(
                &terminal.config,
                ResourceStage2PipelineNodeConfig::Completion
            ));

            let outgoing = pipeline.edges.iter().fold(
                BTreeMap::<&str, Vec<&str>>::new(),
                |mut graph, edge| {
                    graph
                        .entry(edge.from_node.as_str())
                        .or_default()
                        .push(edge.to_node.as_str());
                    graph
                },
            );
            let mut visited = BTreeSet::new();
            let mut current = pipeline.entry_node_id.as_str();
            loop {
                assert!(
                    visited.insert(current),
                    "{} repeats {current}",
                    entry.pipeline_id
                );
                if current == pipeline.terminal_node_id {
                    break;
                }
                let next = outgoing.get(current).expect("non-terminal successor");
                assert_eq!(next.len(), 1, "{} node {current}", entry.pipeline_id);
                current = next[0];
            }
            assert_eq!(visited.len(), pipeline.nodes.len(), "{}", entry.pipeline_id);

            let prompts = pipeline
                .prompts
                .iter()
                .map(|prompt| (prompt.prompt_entry_id.as_str(), prompt))
                .collect::<BTreeMap<_, _>>();
            let manifest_fields = pipeline
                .output_manifest
                .field_definitions
                .iter()
                .map(|field| field.field_id.as_str())
                .collect::<BTreeSet<_>>();
            let mut prompt_nodes = 0usize;
            for node in &pipeline.nodes {
                let ResourceStage2PipelineNodeConfig::PromptStep { prompt_entry_id } = &node.config
                else {
                    continue;
                };
                prompt_nodes += 1;
                let prompt = prompts
                    .get(prompt_entry_id.as_str())
                    .expect("prompt step must resolve its prompt");
                assert_eq!(node.output_field_ids.len(), 1, "{}", node.node_id);
                assert!(manifest_fields.contains(node.output_field_ids[0].as_str()));
                assert!(prompt.goal.contains(&node.output_field_ids[0]));
                assert!(prompt.goal.contains("submit_stage2_node_result"));
                assert!(prompt.goal.contains("提交“暂无”"));
                assert!(prompt.goal.contains("复查"));
            }
            assert_eq!(
                prompt_nodes,
                pipeline.prompts.len(),
                "{}",
                entry.pipeline_id
            );

            for node_id in ["encyclopedia", "comment-review"] {
                let node = pipeline
                    .nodes
                    .iter()
                    .find(|node| node.node_id == node_id)
                    .expect("shared external-source node");
                assert_eq!(node.required_features, ["web_search"]);
            }
            if let Some(node) = pipeline
                .nodes
                .iter()
                .find(|node| node.node_id == "field-text_academic_assessment")
            {
                assert_eq!(node.required_features, ["web_search"]);
            }
        }
    }

    #[test]
    fn pipeline_only_upgrade_restores_six_bindings_without_a_classification_aggregate() {
        let (_, mut pipelines) = seed_stage2_catalogs(1_000).expect("seed catalogs");
        pipelines.pipelines.retain(|entry| {
            matches!(
                entry.pipeline_id.as_str(),
                RESOURCE_STAGE2_SEED_TEXT_PIPELINE_ID
                    | RESOURCE_STAGE2_SEED_MUSIC_PIPELINE_ID
                    | RESOURCE_STAGE2_SEED_GAME_PIPELINE_ID
            )
        });
        pipelines.bindings.retain(|binding| {
            matches!(
                binding.classification_id.as_str(),
                RESOURCE_STAGE2_SEED_TEXT_CLASSIFICATION_ID
                    | RESOURCE_STAGE2_SEED_MUSIC_CLASSIFICATION_ID
                    | RESOURCE_STAGE2_SEED_GAME_CLASSIFICATION_ID
            )
        });
        pipelines.generation = RESOURCE_STAGE2_SEED_CATALOG_VERSION - 1;
        pipelines.additional_prompt = "保留当前第二阶段追加提示词".to_owned();

        let upgraded = upgrade_builtin_stage2_pipeline_catalog(&pipelines, 1_000)
            .expect("pipeline-only upgrade")
            .expect("upgrade required");
        assert_eq!(upgraded.pipelines.len(), 6);
        assert_eq!(upgraded.bindings.len(), 6);
        assert_eq!(upgraded.generation, RESOURCE_STAGE2_SEED_CATALOG_VERSION);
        assert_eq!(upgraded.additional_prompt, pipelines.additional_prompt);
    }

    #[test]
    fn pipeline_only_upgrade_rebinds_v4_without_overwriting_frozen_history() {
        let (_, mut current) = seed_stage2_catalogs(1_000).expect("seed catalogs");
        for entry in &mut current.pipelines {
            let version = entry.versions.first_mut().expect("seed version");
            version.version = 4;
            let encyclopedia_prompt = version
                .prompts
                .iter_mut()
                .find(|prompt| prompt.prompt_entry_id == "prompt-encyclopedia")
                .expect("encyclopedia prompt");
            encyclopedia_prompt.goal = "v4 frozen encyclopedia prompt".to_owned();
        }
        for binding in &mut current.bindings {
            binding.pipeline_version = 4;
        }

        let upgraded = upgrade_builtin_stage2_pipeline_catalog(&current, 2_000)
            .expect("pipeline upgrade")
            .expect("v4 requires fallback upgrade");
        assert!(
            upgraded.bindings.iter().all(|binding| {
                binding.pipeline_version == RESOURCE_STAGE2_SEED_PIPELINE_VERSION
            })
        );
        for entry in &upgraded.pipelines {
            let historical = entry
                .versions
                .iter()
                .find(|version| version.version == 4)
                .expect("frozen v4");
            assert_eq!(
                historical
                    .prompts
                    .iter()
                    .find(|prompt| prompt.prompt_entry_id == "prompt-encyclopedia")
                    .expect("historical prompt")
                    .goal,
                "v4 frozen encyclopedia prompt"
            );
            let current = entry
                .versions
                .iter()
                .find(|version| version.version == RESOURCE_STAGE2_SEED_PIPELINE_VERSION)
                .expect("current fallback version");
            assert!(
                current
                    .prompts
                    .iter()
                    .find(|prompt| prompt.prompt_entry_id == "prompt-encyclopedia")
                    .expect("current encyclopedia prompt")
                    .goal
                    .contains("都已暴露时再查询百度百科")
            );
        }
    }

    #[test]
    fn pipeline_only_upgrade_preserves_a_saved_node_prompt_version() {
        let (_, pipelines) = seed_stage2_catalogs(1_000).expect("seed catalogs");
        let binding = pipelines.bindings.first().expect("bound pipeline");
        let prompt_id = pipelines
            .pipelines
            .iter()
            .find(|entry| entry.pipeline_id == binding.pipeline_id)
            .and_then(|entry| {
                entry
                    .versions
                    .iter()
                    .find(|version| version.version == binding.pipeline_version)
            })
            .and_then(|version| version.prompts.first())
            .map(|prompt| prompt.prompt_entry_id.clone())
            .expect("bound prompt");
        let revised = crate::stage2::revise_stage2_pipeline_prompt_goal(
            &pipelines,
            &binding.pipeline_id,
            binding.pipeline_version,
            &prompt_id,
            "只执行保存后的节点任务。",
            2_000,
        )
        .expect("revise prompt");
        let revised_binding = revised
            .bindings
            .iter()
            .find(|candidate| {
                candidate.stage_id == binding.stage_id
                    && candidate.classification_id == binding.classification_id
            })
            .expect("revised binding");
        assert_eq!(
            revised_binding.pipeline_version,
            RESOURCE_STAGE2_SEED_PIPELINE_VERSION + 1
        );

        assert!(
            upgrade_builtin_stage2_pipeline_catalog(&revised, 3_000)
                .expect("upgrade check")
                .is_none(),
            "startup migration must not replace an authored prompt binding with seed v4"
        );
        let saved_prompt = revised
            .pipelines
            .iter()
            .find(|entry| entry.pipeline_id == revised_binding.pipeline_id)
            .and_then(|entry| {
                entry
                    .versions
                    .iter()
                    .find(|version| version.version == revised_binding.pipeline_version)
            })
            .and_then(|version| {
                version
                    .prompts
                    .iter()
                    .find(|prompt| prompt.prompt_entry_id == prompt_id)
            })
            .expect("saved prompt");
        assert_eq!(saved_prompt.goal, "只执行保存后的节点任务。");
    }
}
