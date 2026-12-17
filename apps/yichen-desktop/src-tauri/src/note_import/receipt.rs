use serde_json::{Value, json};
use std::path::Path;

// The worker's diagnostics are not UI text. Forward only these stable codes.
const WARNING_CODES: [&str; 3] = [
    "native_approximation",
    "onenote_layout_approximate",
    "image_reencoded_for_docx",
];

pub(super) fn saved(target: &Path, worker: &Value) -> Value {
    let warnings = worker.get("warnings").and_then(Value::as_array);
    let supported = WARNING_CODES
        .into_iter()
        .filter(|code| {
            warnings.is_some_and(|items| items.iter().any(|item| item.as_str() == Some(*code)))
        })
        .collect::<Vec<_>>();
    json!({
        "cancelled": false,
        "display_name": target.file_name().and_then(|name| name.to_str()),
        "warnings": supported,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn success_only_projects_the_name_and_known_warnings_once() {
        let target = Path::new("private").join("export.docx");
        let worker = json!({
            "output_path": "private/worker-output.docx",
            "warnings": ["arbitrary/path", "native_approximation", "native_approximation",
                "onenote_layout_approximate", {"message":"internal details"}, true,
                "image_reencoded_for_docx", "__proto__", " native_approximation"],
        });
        assert_eq!(
            saved(&target, &worker),
            json!({
                "cancelled": false, "display_name": "export.docx", "warnings": WARNING_CODES,
            })
        );
    }

    #[test]
    fn missing_invalid_or_unknown_warnings_do_not_invalidate_success() {
        let target = Path::new("export.docx");
        for worker in [
            json!({}),
            json!({"warnings":"native_approximation"}),
            json!({"warnings":["next_revision_warning"]}),
        ] {
            assert_eq!(
                saved(target, &worker),
                json!({
                    "cancelled": false, "display_name": "export.docx", "warnings": [],
                })
            );
        }
    }
}
