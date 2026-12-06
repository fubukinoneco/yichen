use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Value, json};
use yichen_contracts::{
    RESOURCE_INDEX_PIPELINE_PROFILE_QUICK, RESOURCE_INDEX_PIPELINE_PROFILE_RESEARCH,
    RESOURCE_INDEX_PIPELINE_PROFILE_STUDY, RESOURCE_MANAGER_INDEX_MAX_ATTEMPTS,
    ResourceBoundaryKind, ResourceIndexModelBindingIntent, ResourceIndexPipelineCategory,
    ResourceIndexPipelineEvidenceRequirement, ResourceIndexPipelineFieldCardinality,
    ResourceIndexPipelineFieldContract, ResourceIndexPipelineFieldProducer,
    ResourceIndexPipelineFieldScope, ResourceIndexPipelineFieldValueType,
    ResourceIndexPipelineNodeKind, ResourceIndexPipelineRole, ResourceIndexPipelineUnknownPolicy,
    ResourceManagerFactCompleteness, ResourceManagerIndexActivityLoadRequest,
    ResourceManagerIndexActivityLoadResult, ResourceManagerIndexControlAction,
    ResourceManagerIndexControlRequest, ResourceManagerIndexControlSnapshot,
    ResourceManagerIndexControlState, ResourceManagerIndexProgressUpdateRequest,
    ResourceManagerIndexRunProgress, ResourceManagerIndexRunStatus, ResourceManagerIndexStatus,
    ResourceManagerItemLlmSemantics, ResourceManagerItemScriptFacts,
    ResourceManagerPackageLlmSemantics, ResourceManagerPackageScriptFacts,
    ResourceManagerResourceInfo, ResourceManagerResourceItem, ResourceManagerSourceRef,
    ResourceManagerTechnicalFacet,
};
use yichen_resource::{
    RESOURCE_INDEX_PIPELINE_REGISTRY_DIRECTORY, RESOURCE_ITEM_IDENTITY_BASIS_VERSION,
    ResourceIndexFieldIoErrorKind, ResourceIndexFieldValue, ResourceIndexFieldValueStatus,
    build_pipeline_field_request, build_resource_classification_request,
    build_resource_classification_request_from_snapshot, compile_resource_index_pipeline_catalog,
    discover_resource_item_candidates, load_resource_index_pipeline_registry,
    parse_pipeline_field_output, parse_resource_classification_output,
    project_local_pipeline_field_value, resource_index_pipeline_batch_snapshot,
    resource_index_pipeline_batch_snapshot_from_catalog, resource_index_pipeline_catalog,
};

static FIXTURE_SEQUENCE: AtomicU64 = AtomicU64::new(1);

#[test]
fn ordinary_student_and_scholar_profiles_are_progressive_across_every_domain() {
    let catalog = resource_index_pipeline_catalog();
    catalog.validate().expect("valid built-in catalog");

    let item_classifications = catalog
        .pipelines
        .iter()
        .filter(|pipeline| pipeline.role == ResourceIndexPipelineRole::ResourceItem)
        .map(|pipeline| pipeline.applicability.classification_id.as_str())
        .collect::<BTreeSet<_>>();
    assert_eq!(
        item_classifications,
        BTreeSet::from([
            "resource.document",
            "resource.game",
            "resource.image",
            "resource.music",
            "resource.software",
            "resource.video",
        ])
    );

    for classification_id in item_classifications {
        let quick = item_plan(
            &catalog,
            classification_id,
            RESOURCE_INDEX_PIPELINE_PROFILE_QUICK,
        );
        let study = item_plan(
            &catalog,
            classification_id,
            RESOURCE_INDEX_PIPELINE_PROFILE_STUDY,
        );
        let research = item_plan(
            &catalog,
            classification_id,
            RESOURCE_INDEX_PIPELINE_PROFILE_RESEARCH,
        );

        let quick_capabilities = capabilities(quick);
        let study_capabilities = capabilities(study);
        let research_capabilities = capabilities(research);
        assert!(quick_capabilities.contains("local_facts"));
        assert!(!quick_capabilities.contains("network_search"));
        assert!(study_capabilities.contains("network_search"));
        assert!(study_capabilities.contains("identity_evidence"));
        assert!(!study_capabilities.contains("reception_evidence"));
        assert!(research_capabilities.contains("reception_evidence"));
        assert!(research_capabilities.contains("long_form_generation"));

        let quick_fields = field_ids(quick);
        let study_fields = field_ids(study);
        let research_fields = field_ids(research);
        assert!(quick_fields.is_subset(&study_fields));
        assert!(study_fields.is_subset(&research_fields));
        assert!(quick_fields.len() < study_fields.len());
        assert!(study_fields.len() < research_fields.len());

        assert!(quick.steps.len() < study.steps.len());
        assert!(study.steps.len() < research.steps.len());
        assert!(
            research.steps.iter().any(|step| {
                step.kind == ResourceIndexPipelineNodeKind::Llm
                    && step
                        .capability_hints
                        .iter()
                        .any(|hint| hint == "long_form_generation")
                    && step.fields.iter().any(|field| {
                        field.field.value_type == ResourceIndexPipelineFieldValueType::LongText
                    })
            }),
            "{classification_id} must expose a real long-form research result"
        );
    }

    for profile in [
        RESOURCE_INDEX_PIPELINE_PROFILE_QUICK,
        RESOURCE_INDEX_PIPELINE_PROFILE_STUDY,
        RESOURCE_INDEX_PIPELINE_PROFILE_RESEARCH,
    ] {
        let snapshot = resource_index_pipeline_batch_snapshot(profile)
            .expect("persona profile must freeze to one self-contained batch snapshot");
        snapshot.validate().expect("valid frozen snapshot");
        assert_eq!(snapshot.profile_id, profile);
        assert_eq!(snapshot.item_plans.len(), 6);
    }
}

#[test]
fn document_music_and_software_are_not_one_template_with_different_labels() {
    let catalog = resource_index_pipeline_catalog();
    let cases = [
        (
            "resource.document",
            "document.publication_identity",
            "resource.index.search_document_reception",
        ),
        (
            "resource.music",
            "music.canonical_track_structure",
            "resource.index.normalize_embedded_music_metadata",
        ),
        (
            "resource.software",
            "software.compatibility_notes",
            "resource.index.enforce_static_software_boundary",
        ),
    ];
    let mut operation_sets = Vec::new();
    for (classification_id, distinguishing_field, distinguishing_operation) in cases {
        let plan = item_plan(
            &catalog,
            classification_id,
            RESOURCE_INDEX_PIPELINE_PROFILE_RESEARCH,
        );
        let operations = plan
            .steps
            .iter()
            .map(|step| step.operation.as_str())
            .collect::<BTreeSet<_>>();
        assert!(operations.contains(distinguishing_operation));
        assert!(field_ids(plan).contains(distinguishing_field));
        operation_sets.push(operations);
    }
    assert!(operation_sets[0] != operation_sets[1]);
    assert!(operation_sets[0] != operation_sets[2]);
    assert!(operation_sets[1] != operation_sets[2]);
}

#[test]
fn field_contract_remains_atomic_and_output_is_evidence_fenced() {
    let catalog = resource_index_pipeline_catalog();
    let plan = item_plan(
        &catalog,
        "resource.document",
        RESOURCE_INDEX_PIPELINE_PROFILE_RESEARCH,
    );
    let step = plan
        .steps
        .iter()
        .find(|step| step.node_id == "search_document_identity")
        .expect("document identity step");
    let allowed_urls = vec!["https://example.test/catalog/book".to_owned()];
    let request = build_pipeline_field_request(
        step,
        "acceptance-field-job",
        "acceptance-field-step",
        &json!({"item_id": "book", "local_title": "A bounded title"}),
        &allowed_urls,
        "Prefer the edition matching the supplied local facts.",
    )
    .expect("field request");
    let system_prompt = request
        .input
        .pointer("/messages/0/content")
        .and_then(Value::as_str)
        .expect("system prompt");
    for compiled in &step.fields {
        let atomic_unit =
            serde_json::to_string(&json!({"field": compiled.field})).expect("atomic field unit");
        assert!(
            system_prompt.contains(&atomic_unit),
            "field identity, explanation, and filling requirement must travel together"
        );
    }

    let valid = toolbox_output(json!({
        "schema_id": "yichen.resource_index.node_fields",
        "schema_version": 1,
        "node_id": step.node_id,
        "fields": [
            {
                "field_id": "document.creators",
                "status": "known",
                "values": ["Example Author"],
                "evidence_urls": allowed_urls,
            },
            {
                "field_id": "document.publication_identity",
                "status": "known",
                "values": [{
                    "work_title": "A bounded title",
                    "edition": "first",
                    "publisher_or_institution": "Example Press"
                }],
                "evidence_urls": ["https://example.test/catalog/book"],
            }
        ]
    }));
    let parsed = parse_pipeline_field_output(&valid, step, &allowed_urls)
        .expect("strictly valid evidence-backed output");
    assert_eq!(parsed.fields.len(), 2);

    let pending_confirmation = toolbox_output(json!({
        "schema_id": "yichen.resource_index.node_fields",
        "schema_version": 1,
        "node_id": step.node_id,
        "fields": [
            {
                "field_id": "document.creators",
                "status": "needs_confirmation",
                "values": [],
                "evidence_urls": [],
            },
            {
                "field_id": "document.publication_identity",
                "status": "unknown",
                "values": [],
                "evidence_urls": [],
            }
        ]
    }));
    let pending = parse_pipeline_field_output(&pending_confirmation, step, &allowed_urls)
        .expect("unknown and confirmation states remain explicit");
    assert!(
        pending
            .fields
            .iter()
            .any(|field| { field.status == ResourceIndexFieldValueStatus::NeedsConfirmation })
    );
    assert!(
        pending
            .fields
            .iter()
            .any(|field| { field.status == ResourceIndexFieldValueStatus::Unknown })
    );

    let invented_evidence = toolbox_output(json!({
        "schema_id": "yichen.resource_index.node_fields",
        "schema_version": 1,
        "node_id": step.node_id,
        "fields": [
            {
                "field_id": "document.creators",
                "status": "known",
                "values": ["Example Author"],
                "evidence_urls": ["https://invented.invalid/book"],
            },
            {
                "field_id": "document.publication_identity",
                "status": "known",
                "values": [{"work_title": "A bounded title", "edition": "first"}],
                "evidence_urls": ["https://invented.invalid/book"],
            }
        ]
    }));
    let failure = parse_pipeline_field_output(&invented_evidence, step, &allowed_urls)
        .expect_err("unretained evidence cannot be published");
    assert_eq!(
        failure.kind(),
        ResourceIndexFieldIoErrorKind::EvidenceMismatch
    );
    assert_eq!(failure.field_paths().len(), 2);
}

#[test]
fn heterogeneous_candidates_are_classified_independently_and_low_confidence_is_visible() {
    let root = fixture_root("classification");
    fs::create_dir_all(root.join("book")).expect("book directory");
    fs::create_dir_all(root.join("soundtrack")).expect("soundtrack directory");
    fs::create_dir_all(root.join("application")).expect("application directory");
    fs::write(root.join("book/notes.pdf"), b"pdf").expect("document");
    fs::write(root.join("soundtrack/theme.flac"), b"flac").expect("music");
    fs::write(root.join("application/setup.exe"), b"exe").expect("software");
    let credential = root.join("resource.ycr");
    fs::write(&credential, b"credential").expect("credential");

    let resource = discover_resource_item_candidates(&empty_resource(&root, &credential), 10)
        .expect("bounded mechanical discovery");
    assert_eq!(resource.items.len(), 3);
    let catalog = resource_index_pipeline_catalog();
    let request = build_resource_classification_request(
        &resource,
        &catalog,
        RESOURCE_INDEX_PIPELINE_PROFILE_STUDY,
        "acceptance-classification-job",
        "acceptance-classification-step",
    )
    .expect("classification request");
    assert!(
        request.channel_id.is_none() && request.model_id.is_none(),
        "classification continues to use the Workbench default chat route"
    );
    assert_eq!(request.parameters["max_tokens"], 8_192);
    let user_payload = request
        .input
        .pointer("/messages/1/content")
        .and_then(Value::as_str)
        .and_then(|value| serde_json::from_str::<Value>(value).ok())
        .expect("structured classification input");
    assert_eq!(
        user_payload["resource_mechanical_facts"]["items"]
            .as_array()
            .expect("items")
            .len(),
        3
    );
    let first_mechanical_item = &user_payload["resource_mechanical_facts"]["items"][0];
    assert!(first_mechanical_item["source_refs"].is_array());
    assert!(first_mechanical_item["script_facts"]["detected_formats"].is_array());
    assert!(first_mechanical_item["script_facts"]["technical_observations"].is_array());
    assert!(
        first_mechanical_item["script_facts"]
            .get("completeness")
            .is_some()
    );
    assert!(first_mechanical_item.get("evidence_window").is_some());

    let decisions = resource
        .items
        .iter()
        .map(|item| {
            let formats = item
                .script_facts
                .detected_formats
                .iter()
                .map(String::as_str)
                .collect::<BTreeSet<_>>();
            let (pipeline_id, classification_id, confidence) = if formats.contains("pdf") {
                    (
                        "resource.index_pipeline.document_text",
                        "resource.document",
                        9_500,
                    )
                } else if formats.contains("flac") {
                    (
                        "resource.index_pipeline.audio_music",
                        "resource.music",
                        9_200,
                    )
                } else {
                    (
                        "resource.index_pipeline.software_game",
                        "resource.software",
                        5_000,
                    )
                };
            json!({
                "item_id": item.item_id,
                "resolution": "resolved",
                "pipeline_id": pipeline_id,
                "classification_id": classification_id,
                "confidence_basis_points": confidence,
                "rationale": format!("Mechanical formats: {}", item.script_facts.detected_formats.join(", ")),
            })
        })
        .collect::<Vec<_>>();
    let output = toolbox_output(json!({
        "schema_id": "yichen.resource_index.classification",
        "schema_version": 2,
        "profile_id": RESOURCE_INDEX_PIPELINE_PROFILE_STUDY,
        "items": decisions,
    }));
    let parsed = parse_resource_classification_output(
        &output,
        &catalog,
        RESOURCE_INDEX_PIPELINE_PROFILE_STUDY,
        &resource,
    )
    .expect("independent classifications");
    assert_eq!(parsed.items.len(), 3);
    assert_eq!(
        parsed
            .items
            .iter()
            .filter_map(|item| item.classification_id.as_deref())
            .collect::<BTreeSet<_>>(),
        BTreeSet::from(["resource.document", "resource.music", "resource.software"])
    );
    assert!(
        parsed.items.iter().all(|item| !item.needs_confirmation),
        "a legal resolved route auto-continues even when confidence is low"
    );

    let explicitly_unresolved = toolbox_output(json!({
        "schema_id": "yichen.resource_index.classification",
        "schema_version": 2,
        "profile_id": RESOURCE_INDEX_PIPELINE_PROFILE_STUDY,
        "items": resource.items.iter().map(|item| json!({
            "item_id": item.item_id,
            "resolution": "unresolved",
            "pipeline_id": null,
            "classification_id": null,
            "confidence_basis_points": 9_200,
            "rationale": "No registered route is defensible from the bounded evidence."
        })).collect::<Vec<_>>(),
    }));
    let unresolved = parse_resource_classification_output(
        &explicitly_unresolved,
        &catalog,
        RESOURCE_INDEX_PIPELINE_PROFILE_STUDY,
        &resource,
    )
    .expect("unresolved confidence remains audit data rather than host control");
    assert!(
        unresolved.items.iter().all(|item| item.needs_confirmation),
        "only an explicit unresolved result enters manual classification"
    );

    fs::remove_dir_all(root).expect("fixture cleanup");
}

#[test]
fn mechanical_reconciliation_keeps_boundary_identity_and_tracks_added_or_removed_items() {
    assert_eq!(RESOURCE_ITEM_IDENTITY_BASIS_VERSION, 2);
    let root = fixture_root("reconciliation");
    fs::create_dir_all(root.join("bundle/media")).expect("bundle directory");
    fs::write(root.join("bundle/manual.pdf"), b"pdf").expect("document");
    fs::write(root.join("bundle/media/theme.flac"), b"flac").expect("music");
    fs::write(root.join("bundle/media/cover.png"), b"png").expect("image");
    let credential = root.join("resource.ycr");
    fs::write(&credential, b"credential").expect("credential");

    let first = discover_resource_item_candidates(&empty_resource(&root, &credential), 10)
        .expect("initial bounded discovery");
    let document_id = item_id_for_format(&first, "pdf");
    let music_id = item_id_for_format(&first, "flac");
    let image_id = item_id_for_format(&first, "png");

    fs::create_dir_all(root.join("bundle/audio")).expect("audio directory");
    fs::rename(
        root.join("bundle/media/theme.flac"),
        root.join("bundle/audio/theme.flac"),
    )
    .expect("move within the same mechanical boundary");
    fs::write(root.join("bundle/appendix.pdf"), b"appendix").expect("add document member");
    fs::remove_file(root.join("bundle/media/cover.png")).expect("remove image boundary");
    fs::write(root.join("bundle/setup.exe"), b"exe").expect("add software boundary");

    let reconciled =
        discover_resource_item_candidates(&first, 20).expect("reconciled bounded discovery");
    assert_eq!(item_id_for_format(&reconciled, "pdf"), document_id);
    assert_eq!(item_id_for_format(&reconciled, "flac"), music_id);
    assert!(reconciled.items.iter().all(|item| item.item_id != image_id));
    assert!(
        reconciled
            .items
            .iter()
            .any(|item| item.script_facts.detected_formats == ["exe"])
    );
    assert!(
        reconciled
            .items
            .iter()
            .find(|item| item.item_id == music_id)
            .expect("stable music item")
            .source_refs
            .iter()
            .any(|source| source.relative_ref == "bundle/audio/theme.flac")
    );

    fs::remove_dir_all(root).expect("fixture cleanup");
}

#[test]
fn builtin_local_adapters_project_real_document_music_and_software_facts_only() {
    let catalog = resource_index_pipeline_catalog();
    let document = item_plan(
        &catalog,
        "resource.document",
        RESOURCE_INDEX_PIPELINE_PROFILE_QUICK,
    );
    let music = item_plan(
        &catalog,
        "resource.music",
        RESOURCE_INDEX_PIPELINE_PROFILE_QUICK,
    );
    let software = item_plan(
        &catalog,
        "resource.software",
        RESOURCE_INDEX_PIPELINE_PROFILE_QUICK,
    );

    let document_item = item_with_facts(
        "document-item",
        "manual.pdf",
        4_096,
        vec!["pdf"],
        vec![ResourceManagerTechnicalFacet::Document {
            format: "pdf".to_owned(),
            page_count: Some(24),
            encrypted: Some(false),
        }],
    );
    assert_eq!(
        local_field(document, &document_item, "document.file_format").values,
        [json!("pdf")]
    );
    assert_eq!(
        local_field(document, &document_item, "document.total_size_bytes").values,
        [json!(4_096)]
    );
    assert_eq!(
        local_field(document, &document_item, "document.page_count").values,
        [json!(24)]
    );
    assert_eq!(
        local_field(document, &document_item, "document.encrypted").values,
        [json!(false)]
    );

    let music_item = item_with_facts(
        "music-item",
        "theme.flac",
        8_192,
        vec!["flac"],
        vec![ResourceManagerTechnicalFacet::Audio {
            duration_ms: Some(90_500),
            container: Some("flac".to_owned()),
            codec: Some("flac".to_owned()),
            sample_rate_hz: Some(44_100),
            bit_depth: Some(16),
            channels: Some(2),
            bitrate_bps: None,
            lossless: Some(true),
        }],
    );
    assert_eq!(
        local_field(music, &music_item, "music.duration_seconds").values,
        [json!(90.5)]
    );
    assert_eq!(
        local_field(music, &music_item, "music.codec").values,
        [json!("flac")]
    );
    assert_eq!(
        local_field(music, &music_item, "music.total_size_bytes").values,
        [json!(8_192)]
    );
    assert_eq!(
        local_field(music, &music_item, "music.audio_stream_facts").status,
        ResourceIndexFieldValueStatus::Known
    );

    let software_item = item_with_facts(
        "software-item",
        "setup.exe",
        16_384,
        vec!["exe"],
        vec![ResourceManagerTechnicalFacet::Software {
            platforms: vec!["windows".to_owned()],
            architectures: vec!["x86_64".to_owned()],
            version: Some("1.2.3".to_owned()),
            installer_kind: Some("portable_executable".to_owned()),
        }],
    );
    assert_eq!(
        local_field(software, &software_item, "software.detected_version").values,
        [json!("1.2.3")]
    );
    assert_eq!(
        local_field(software, &software_item, "software.target_platforms").values,
        [json!("windows")]
    );
    assert_eq!(
        local_field(software, &software_item, "software.target_architectures").values,
        [json!("x86_64")]
    );

    let no_parser_facts =
        item_with_facts("unknown-item", "unknown.pdf", 1, vec!["pdf"], Vec::new());
    assert_eq!(
        local_field(document, &no_parser_facts, "document.page_count").status,
        ResourceIndexFieldValueStatus::Unknown
    );
    assert_eq!(
        local_field(music, &no_parser_facts, "music.duration_seconds").status,
        ResourceIndexFieldValueStatus::Unknown
    );
    assert_eq!(
        local_field(software, &no_parser_facts, "software.detected_version").status,
        ResourceIndexFieldValueStatus::Unknown
    );
}

#[test]
fn a_new_definition_compiles_without_a_pipeline_specific_core_branch() {
    let built_in = resource_index_pipeline_catalog();
    let mut custom = built_in
        .pipelines
        .iter()
        .find(|pipeline| pipeline.applicability.classification_id == "resource.document")
        .expect("document definition")
        .clone();
    custom.package_id = "user.resource.dataset_pack".to_owned();
    custom.package_version = 1;
    custom.pipeline_id = "user.resource.pipeline.dataset".to_owned();
    custom.pipeline_version = 1;
    custom.category = ResourceIndexPipelineCategory::DocumentText;
    custom.applicability.classification_id = "resource.dataset".to_owned();
    custom.applicability.display_name = "Tabular dataset".to_owned();
    custom.applicability.description =
        "Tabular research data with a user-defined methodology field.".to_owned();
    custom.display_name = "User dataset pipeline".to_owned();
    let semantic_step = custom
        .nodes
        .iter_mut()
        .find(|node| node.node_id == "summarize_document_basics")
        .expect("reusable semantic operation");
    semantic_step.execution_binding = Some(ResourceIndexModelBindingIntent::Explicit {
        channel_id: "user-research-channel".to_owned(),
        model_id: "user-research-model".to_owned(),
    });
    semantic_step.field_contracts.push(ResourceIndexPipelineFieldContract {
        field_id: "dataset.methodology_notes".to_owned(),
        display_name: "Methodology notes".to_owned(),
        explanation: "How the dataset was produced, sampled, and transformed.".to_owned(),
        filling_requirement:
            "Use supplied documentation, distinguish reported methods from inference, and retain unknown gaps."
                .to_owned(),
        value_type: ResourceIndexPipelineFieldValueType::LongText,
        cardinality: ResourceIndexPipelineFieldCardinality::Single,
        minimum_values: 0,
        maximum_values: 1,
        json_object_contract: None,
        scope: ResourceIndexPipelineFieldScope::ResourceItem,
        producer: ResourceIndexPipelineFieldProducer::Llm,
        unknown_policy: ResourceIndexPipelineUnknownPolicy::Allowed,
        evidence_requirement: ResourceIndexPipelineEvidenceRequirement::Optional,
        index_projection: Default::default(),
        quality_rules: vec!["Do not invent sample sizes or collection methods.".to_owned()],
        activation_profiles: vec![
            RESOURCE_INDEX_PIPELINE_PROFILE_STUDY.to_owned(),
            RESOURCE_INDEX_PIPELINE_PROFILE_RESEARCH.to_owned(),
        ],
    });

    let mut definitions = built_in.pipelines;
    definitions.push(custom);
    let compiled = compile_resource_index_pipeline_catalog(99, definitions)
        .expect("custom definition must use the common compiler");
    compiled.validate().expect("custom catalog");
    let plan = item_plan(
        &compiled,
        "resource.dataset",
        RESOURCE_INDEX_PIPELINE_PROFILE_RESEARCH,
    );
    assert!(field_ids(plan).contains("dataset.methodology_notes"));
    let compiled_step = plan
        .steps
        .iter()
        .find(|step| step.node_id == "summarize_document_basics")
        .expect("compiled custom step");
    assert_eq!(
        compiled_step.execution_binding,
        Some(ResourceIndexModelBindingIntent::Explicit {
            channel_id: "user-research-channel".to_owned(),
            model_id: "user-research-model".to_owned(),
        })
    );
    let frozen = resource_index_pipeline_batch_snapshot_from_catalog(
        &compiled,
        RESOURCE_INDEX_PIPELINE_PROFILE_RESEARCH,
    )
    .expect("active custom catalog must freeze into a production batch snapshot");
    assert!(
        frozen
            .item_plans
            .iter()
            .any(|plan| plan.classification_id == "resource.dataset")
    );
}

#[test]
fn custom_classification_flows_from_registry_to_version_selected_frozen_snapshot() {
    let root = fixture_root("registry-snapshot");
    let directory = root.join(RESOURCE_INDEX_PIPELINE_REGISTRY_DIRECTORY);
    fs::create_dir_all(&directory).expect("registry directory");
    let mut version_one = resource_index_pipeline_catalog()
        .pipelines
        .into_iter()
        .find(|pipeline| pipeline.applicability.classification_id == "resource.document")
        .expect("document definition");
    version_one.package_id = "user.resource.dataset".to_owned();
    version_one.package_version = 1;
    version_one.pipeline_id = "user.resource.pipeline.dataset".to_owned();
    version_one.pipeline_version = 1;
    version_one.applicability.classification_id = "resource.dataset".to_owned();
    version_one.applicability.display_name = "Dataset".to_owned();
    let classification_description =
        "Tabular or structured datasets whose identity and methodology require distinct indexing.";
    version_one.applicability.description = classification_description.to_owned();
    version_one.display_name = "Dataset pipeline".to_owned();
    fs::write(
        directory.join("dataset-v1.pipeline.json"),
        serde_json::to_vec_pretty(&version_one).expect("version one JSON"),
    )
    .expect("write version one");

    let first_load = load_resource_index_pipeline_registry(&root).expect("first registry load");
    assert!(first_load.rejected.is_empty());
    let first_snapshot = resource_index_pipeline_batch_snapshot_from_catalog(
        &first_load.catalog,
        RESOURCE_INDEX_PIPELINE_PROFILE_STUDY,
    )
    .expect("first frozen snapshot");
    let first_plan = first_snapshot
        .item_plans
        .iter()
        .find(|plan| plan.classification_id == "resource.dataset")
        .expect("registered custom classification");
    assert_eq!(first_plan.pipeline_version, 1);
    assert_eq!(
        first_plan.classification_description,
        classification_description
    );
    let first_plan_hash = first_plan.plan_hash.clone();

    let source_root = root.join("source");
    fs::create_dir_all(&source_root).expect("source directory");
    fs::write(source_root.join("observations.csv"), b"sample,value\na,1\n")
        .expect("dataset candidate");
    let credential = source_root.join("resource.ycr");
    fs::write(&credential, b"credential").expect("credential");
    let resource =
        discover_resource_item_candidates(&empty_resource(&source_root, &credential), 10)
            .expect("dataset discovery");
    let request = build_resource_classification_request_from_snapshot(
        &resource,
        &first_snapshot,
        "registry-classification-job",
        "registry-classification-step",
    )
    .expect("classification request from frozen registry snapshot");
    let user_payload = request
        .input
        .pointer("/messages/1/content")
        .and_then(Value::as_str)
        .and_then(|value| serde_json::from_str::<Value>(value).ok())
        .expect("structured classification input");
    let dataset_candidate = user_payload["allowed_pipelines"]
        .as_array()
        .expect("allowed pipelines")
        .iter()
        .find(|candidate| candidate["classification_id"] == "resource.dataset")
        .expect("custom classification candidate");
    assert_eq!(
        dataset_candidate["classification_explanation"],
        classification_description
    );

    let mut version_two = version_one;
    version_two.package_version = 2;
    version_two.pipeline_version = 2;
    version_two.display_name = "Dataset pipeline v2".to_owned();
    fs::write(
        directory.join("dataset-v2.pipeline.json"),
        serde_json::to_vec_pretty(&version_two).expect("version two JSON"),
    )
    .expect("write version two");

    let second_load = load_resource_index_pipeline_registry(&root).expect("second registry load");
    assert!(second_load.rejected.is_empty());
    let second_snapshot = resource_index_pipeline_batch_snapshot_from_catalog(
        &second_load.catalog,
        RESOURCE_INDEX_PIPELINE_PROFILE_STUDY,
    )
    .expect("second frozen snapshot");
    let active_plans = second_snapshot
        .item_plans
        .iter()
        .filter(|plan| plan.classification_id == "resource.dataset")
        .collect::<Vec<_>>();
    assert_eq!(active_plans.len(), 1);
    assert_eq!(active_plans[0].pipeline_version, 2);
    assert_eq!(active_plans[0].package_version, 2);
    assert_ne!(active_plans[0].plan_hash, first_plan_hash);
    assert_eq!(
        first_snapshot
            .item_plans
            .iter()
            .find(|plan| plan.classification_id == "resource.dataset")
            .expect("old frozen custom plan")
            .pipeline_version,
        1
    );

    fs::remove_dir_all(root).expect("fixture cleanup");
}

#[test]
fn progress_and_operator_controls_are_bounded_and_revision_fenced() {
    for action in [
        ResourceManagerIndexControlAction::Pause,
        ResourceManagerIndexControlAction::Resume,
        ResourceManagerIndexControlAction::Cancel,
    ] {
        ResourceManagerIndexControlRequest {
            batch_id: "resource-batch-acceptance".to_owned(),
            expected_control_revision: 4,
            action,
        }
        .validate()
        .expect("valid CAS-fenced operator action");
    }
    let mut invalid_control = ResourceManagerIndexControlRequest {
        batch_id: "resource-batch-acceptance".to_owned(),
        expected_control_revision: 0,
        action: ResourceManagerIndexControlAction::Pause,
    };
    assert!(invalid_control.validate().is_err());
    invalid_control.expected_control_revision = 1;
    assert!(invalid_control.validate().is_ok());

    let mut progress = ResourceManagerIndexRunProgress {
        run_id: "resource-run-acceptance".to_owned(),
        batch_id: "resource-batch-acceptance".to_owned(),
        entry_id: "resource-entry-acceptance".to_owned(),
        status: ResourceManagerIndexRunStatus::Running,
        current_stage_id: "search_identity".to_owned(),
        current_stage_label: "Search identity".to_owned(),
        total_steps: 8,
        completed_steps: 3,
        progress_basis_points: 3_750,
        attempt_count: 1,
        max_attempts: RESOURCE_MANAGER_INDEX_MAX_ATTEMPTS,
        waiting_reason: None,
        last_feedback_code: None,
        next_retry_at_unix_ms: None,
        exact_error_path: None,
        revision: 5,
        updated_at_unix_ms: 100,
    };
    progress.validate().expect("exact progress projection");
    progress.progress_basis_points = 3_749;
    assert!(progress.validate().is_err());

    let update = ResourceManagerIndexProgressUpdateRequest {
        batch_id: "resource-batch-acceptance".to_owned(),
        run_id: "resource-run-acceptance".to_owned(),
        expected_progress_revision: 5,
        current_stage_id: "search_identity".to_owned(),
        current_stage_label: "Search identity".to_owned(),
        total_steps: 8,
        completed_steps: 3,
        waiting_reason: Some("Waiting for the selected channel".to_owned()),
        last_feedback_code: Some("resource.index_waiting_for_channel".to_owned()),
        exact_error_path: None,
    };
    update.validate().expect("bounded progress update");

    let cursor_request = ResourceManagerIndexActivityLoadRequest {
        terminal_limit: 4,
        after_revision: Some(42),
    };
    cursor_request
        .validate()
        .expect("bounded incremental activity request");
    let unchanged = ResourceManagerIndexActivityLoadResult {
        activities: Vec::new(),
        snapshot_revision: 42,
        unchanged: true,
        has_active_work: true,
        recommended_poll_after_ms: 750,
        loaded_at_unix_ms: 100,
    };
    unchanged
        .validate()
        .expect("lightweight unchanged activity response");

    ResourceManagerIndexControlSnapshot {
        batch_id: "resource-batch-acceptance".to_owned(),
        state: ResourceManagerIndexControlState::PauseRequested,
        revision: 6,
        last_feedback_code: Some("resource.index_pause_requested".to_owned()),
        updated_at_unix_ms: 101,
    }
    .validate()
    .expect("pause checkpoint remains visible");
}

fn item_plan<'a>(
    catalog: &'a yichen_contracts::ResourceIndexPipelineCatalog,
    classification_id: &str,
    profile_id: &str,
) -> &'a yichen_contracts::ResourceIndexPipelineCompiledPlan {
    catalog
        .compiled_plans
        .iter()
        .find(|plan| {
            plan.role == ResourceIndexPipelineRole::ResourceItem
                && plan.classification_id == classification_id
                && plan.profile_id == profile_id
        })
        .expect("item plan")
}

fn capabilities(plan: &yichen_contracts::ResourceIndexPipelineCompiledPlan) -> BTreeSet<&str> {
    plan.steps
        .iter()
        .flat_map(|step| &step.capability_hints)
        .map(String::as_str)
        .collect()
}

fn field_ids(plan: &yichen_contracts::ResourceIndexPipelineCompiledPlan) -> BTreeSet<&str> {
    plan.steps
        .iter()
        .flat_map(|step| &step.fields)
        .map(|field| field.field.field_id.as_str())
        .collect()
}

fn local_field(
    plan: &yichen_contracts::ResourceIndexPipelineCompiledPlan,
    item: &ResourceManagerResourceItem,
    field_id: &str,
) -> ResourceIndexFieldValue {
    let (step, field) = plan
        .steps
        .iter()
        .find_map(|step| {
            step.fields
                .iter()
                .find(|field| field.field.field_id == field_id)
                .map(|field| (step, field))
        })
        .expect("compiled local field");
    project_local_pipeline_field_value(step, field, item)
}

fn item_with_facts(
    item_id: &str,
    relative_ref: &str,
    total_size_bytes: u64,
    formats: Vec<&str>,
    facets: Vec<ResourceManagerTechnicalFacet>,
) -> ResourceManagerResourceItem {
    let item = ResourceManagerResourceItem {
        item_id: item_id.to_owned(),
        source_labels: vec![relative_ref.to_owned()],
        boundary_kind: None,
        containing_group: None,
        indexing_note: String::new(),
        source_refs: vec![ResourceManagerSourceRef {
            relative_ref: relative_ref.to_owned(),
            role: "candidate_source".to_owned(),
        }],
        script_facts: ResourceManagerItemScriptFacts {
            total_size_bytes,
            modified_at_unix_ms: Some(12_345),
            inspected_at_unix_ms: 20_000,
            detected_formats: formats.into_iter().map(str::to_owned).collect(),
            facets,
            completeness: ResourceManagerFactCompleteness::Complete,
            lightweight_technical: None,
        },
        llm_semantics: ResourceManagerItemLlmSemantics::default(),
        knowledge_indexed: false,
        information_indexed: false,
    };
    item.validate().expect("valid local-fact item");
    item
}

fn item_id_for_format(resource: &ResourceManagerResourceInfo, format: &str) -> String {
    resource
        .items
        .iter()
        .find(|item| {
            item.script_facts
                .detected_formats
                .iter()
                .any(|candidate| candidate == format)
        })
        .map(|item| item.item_id.clone())
        .expect("format item")
}

fn toolbox_output(payload: Value) -> Value {
    json!({"data": {"text": payload.to_string()}})
}

fn fixture_root(label: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "yichen-resource-framework-acceptance-{label}-{}-{}",
        std::process::id(),
        FIXTURE_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ))
}

fn empty_resource(root: &Path, credential: &Path) -> ResourceManagerResourceInfo {
    ResourceManagerResourceInfo {
        entry_id: "resource-entry-acceptance".to_owned(),
        resource_id: 1,
        record_revision: 1,
        package_name: "Acceptance package".to_owned(),
        absolute_folder_path: root.to_string_lossy().into_owned(),
        credential_absolute_path: credential.to_string_lossy().into_owned(),
        credential_file_name: "resource.ycr".to_owned(),
        credential_revision: 1,
        credential_updated_at_unix_ms: 1,
        credential_modified_at_unix_ms: Some(1),
        credential_size_bytes: Some(10),
        status: ResourceManagerIndexStatus::Unindexed,
        source_issue: None,
        index_execution: Default::default(),
        total_size_bytes: Some(100),
        is_latest: None,
        category: None,
        keywords: Vec::new(),
        item_count: 0,
        item_summary: Vec::new(),
        artifact_refs: Vec::new(),
        orphaned_artifacts: Vec::new(),
        index_document_revision: None,
        index_stage: Default::default(),
        script_facts: ResourceManagerPackageScriptFacts {
            boundary_kind: ResourceBoundaryKind::Directory,
            primary_entry_ref: ".".to_owned(),
            folder_modified_at_unix_ms: Some(1),
            indexed_folder_modified_at_unix_ms: None,
            total_size_bytes: Some(100),
            observed_at_unix_ms: 1,
            extractor_id: "resource.framework.acceptance".to_owned(),
            extractor_version: "1".to_owned(),
            completeness: ResourceManagerFactCompleteness::Complete,
        },
        llm_semantics: ResourceManagerPackageLlmSemantics::default(),
        items: Vec::new(),
        user_metadata_by_item_id: Default::default(),
        icon_descriptors_by_item_id: Default::default(),
        information_preview_by_item_id: Default::default(),
        stage2_admissions: Vec::new(),
        indexed_at_unix_ms: None,
        update_detected: None,
        knowledge_indexed: false,
        information_indexed: false,
    }
}
