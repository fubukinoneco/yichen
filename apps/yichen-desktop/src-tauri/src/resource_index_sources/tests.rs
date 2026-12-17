use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fs};
use yichen_resource::{
    ResourceManagerCredentialAcquirer, Stage1StructureCommitRequest,
    claim_manager_credential_template, commit_stage1_structure_selection,
};

struct Rows(ResourceManagerResourceInfo);
impl OwnerCatalog for Rows {
    fn rows_for(&self, owner: &str) -> Result<Vec<ResourceManagerResourceInfo>> {
        Ok(if owner == "owner" {
            vec![self.0.clone()]
        } else {
            vec![]
        })
    }
}

#[test]
fn committed_slice_reads_its_actual_image_without_workspace_or_foreign_access() {
    let tmp = tempfile::tempdir().unwrap();
    let scratch = tmp.path().join("worker");
    let package = tmp.path().join("book");
    let templates = tmp.path().join("templates");
    for dir in [&scratch, &package, &templates] {
        fs::create_dir(dir).unwrap();
    }
    let template = ResourceManagerCredentialAcquirer::new()
        .acquire_managed(&templates)
        .unwrap();
    let blank = package.join(&template);
    fs::copy(templates.join(&template), &blank).unwrap();
    let source_bytes = b"The chart shows the distribution.";
    fs::write(package.join("article.txt"), source_bytes).unwrap();
    let source = read_manager_resource_at_credential_path(&blank, 1).unwrap();
    let claimed = claim_manager_credential_template(&source, 17, 2).unwrap();
    let row = commit_stage1_structure_selection(Stage1StructureCommitRequest {
        credential_path: Path::new(&claimed.credential_absolute_path),
        source_resource: &claimed,
        selected_paths: &["article.txt".into()],
        icon_source_paths_by_relative_path: &BTreeMap::new(),
        now_unix_ms: 3,
    })
    .unwrap()
    .resource;
    let item = &row.items[0];
    let id = json!({"entry_id":row.entry_id,"resource_id":row.resource_id,"item_id":item.item_id});
    let mut source = id.clone();
    source["relative_ref"] = json!("article.txt");
    source["credential_revision"] = json!(row.credential_revision);
    let key = format!(
        "{:x}",
        Sha256::digest(
            serde_json::to_vec(&(&row.entry_id, row.resource_id, &item.item_id)).unwrap()
        )
    );
    let rows = Rows(row);
    let catalog = Catalog {
        identities: &rows,
        owner: "owner",
    };
    let inspected = files::inspect(&catalog, decode(source.clone()).unwrap()).unwrap();
    let hash = format!("{:x}", Sha256::digest(source_bytes));
    let rel = format!("work/{hash}/txt/{key}/material");
    let material = scratch.join(&rel);
    fs::create_dir_all(material.join("assets")).unwrap();
    let png=STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAusB9Y9Zl1sAAAAASUVORK5CYII=").unwrap();
    let digest = format!("{:x}", Sha256::digest(&png));
    let image = format!("assets/{digest}.png");
    fs::write(material.join(&image), &png).unwrap();
    fs::write(
        material.join("material.md"),
        format!("Chart\n\n![]({image})"),
    )
    .unwrap();
    let ingest = format!("database_slice_{}", "f".repeat(32));
    fs::create_dir(scratch.join("handoff")).unwrap();
    let handoff = format!("handoff/{ingest}.json");
    fs::write(scratch.join(&handoff),json!({"material_ref":rel,"entries":[{
        "node_key":"s1","parent_node_key":null,"ordinal":0,"node_type":"database_slice","title":"Chart",
        "content_text":"Chart","summary":"Results","tags":[],"source_locator":{},
        "attributes":{"yichen_database_slice":{"images":[{"path":image,"sha256":digest,"mime_type":"image/png","text_char_offset":5}]}}
    }]}).to_string()).unwrap();
    let mut publish = source;
    for (k,v) in json!({"source_sha256":hash,"stamp":inspected["stamp"],"item_projection_sha256":inspected["item_projection_sha256"],
        "method":"structured","payload_ref":handoff,"ingest_id":ingest,"expected_previous_section_sha256":null}).as_object().unwrap() {
        publish[k]=v.clone();
    }
    assert_eq!(
        publication::publish(
            &catalog,
            &scratch,
            decode(publish.clone()).unwrap(),
            &|| Ok(()),
            || Err::<(), _>("expired")
        )
        .err(), Some("resource.database_index.commit_admission_denied")
    );
    assert!(
        read_resource_database_publication_head(
            Path::new(&rows.0.credential_absolute_path),
            17,
            &rows.0.items[0].item_id
        )
        .unwrap()
        .is_none()
    );
    // The first attempt may have staged immutable files, but never changed the credential.
    let fresh = format!("database_slice_{}", "a".repeat(32));
    let fresh_handoff = format!("handoff/{fresh}.json");
    fs::copy(scratch.join(handoff), scratch.join(&fresh_handoff)).unwrap();
    publish["ingest_id"] = json!(fresh);
    publish["payload_ref"] = json!(fresh_handoff);
    let published = publication::publish(
        &catalog,
        &scratch,
        decode(publish).unwrap(),
        &|| Ok(()),
        || Ok(()),
    )
    .unwrap();
    // The viewer must not need an extraction worker, its original staged image or a local file URL.
    fs::remove_file(material.join(&image)).unwrap();
    let mut selector = id;
    selector["publication_ref"] = published["section"]["section_sha256"].clone();
    selector["slice_id"] = json!("s1");
    selector["image_index"] = json!(0);
    let cache = publication::ImageCache::default();
    let page = cache
        .read(&catalog, decode(selector.clone()).unwrap())
        .unwrap();
    assert_eq!(
        STANDARD
            .decode(page["data_base64"].as_str().unwrap())
            .unwrap(),
        png
    );
    assert_eq!(page["sha256"], digest);
    assert_eq!(page["next_offset"], Value::Null);
    assert!(
        cache
            .read(
                &Catalog {
                    identities: &rows,
                    owner: "other"
                },
                decode(selector.clone()).unwrap()
            )
            .is_err()
    );
    selector["image_index"] = json!(1);
    assert!(
        cache
            .read(&catalog, decode(selector.clone()).unwrap())
            .is_err()
    );
    selector["publication_ref"] = json!("0".repeat(64));
    assert_eq!(
        cache.read(&catalog, decode(selector).unwrap()).unwrap()["status"],
        "publication_changed"
    );
}
