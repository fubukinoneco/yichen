use yichen_contracts::ComponentAuthorManifest;

use crate::authoring::EmbeddedAuthorSchemas;

pub(crate) fn journal_author_manifest() -> ComponentAuthorManifest {
    serde_json::from_str(include_str!(
        "../tests/fixtures/retired-journal/component.json"
    ))
    .expect("the minimal retired manifest is a test fixture, not a production registration")
}

pub(crate) fn journal_schema_values() -> EmbeddedAuthorSchemas {
    [
        (
            "schemas/document-inspect.input.schema.json",
            include_str!(
                "../tests/fixtures/retired-journal/schemas/document-inspect.input.schema.json"
            ),
        ),
        (
            "schemas/document-inspect.output.schema.json",
            include_str!(
                "../tests/fixtures/retired-journal/schemas/document-inspect.output.schema.json"
            ),
        ),
        (
            "schemas/document-patch.input.schema.json",
            include_str!(
                "../tests/fixtures/retired-journal/schemas/document-patch.input.schema.json"
            ),
        ),
        (
            "schemas/document-patch.output.schema.json",
            include_str!(
                "../tests/fixtures/retired-journal/schemas/document-patch.output.schema.json"
            ),
        ),
        (
            "schemas/instance-status.schema.json",
            include_str!("../tests/fixtures/retired-journal/schemas/instance-status.schema.json"),
        ),
    ]
    .into_iter()
    .map(|(path, source)| {
        (
            ("yichen.journal".to_owned(), path.to_owned()),
            serde_json::from_str(source).expect("valid minimal test schema"),
        )
    })
    .collect()
}
