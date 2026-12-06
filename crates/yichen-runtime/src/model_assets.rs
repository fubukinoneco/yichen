/// Stable model directory, relative to the installation root rather than a program slot.
pub const BUILTIN_MODEL_DIRECTORY: &str = "model-assets";

/// Convert a signed legacy model path to the corresponding path inside the stable model directory.
/// Callers must still verify that the transport path is an exact member of the model catalog.
pub fn builtin_model_storage_relpath(logical_path: &str) -> Option<&str> {
    let relative = logical_path
        .strip_prefix("runtime/model-assets/")
        .or_else(|| {
            logical_path
                .strip_prefix("runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/")
        })?;
    let leaf = relative.strip_prefix("models/")?;
    if !leaf.is_empty()
        && leaf.split('/').all(|part| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && part == part.trim()
                && !part.ends_with('.')
                && !part.contains(['\\', ':'])
        })
    {
        return Some(relative);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_transport_paths_map_outside_the_program_slot() {
        assert_eq!(BUILTIN_MODEL_DIRECTORY, "model-assets");
        for (prefix, leaf) in [
            ("runtime/model-assets/", "models/ocr/det/inference.pdiparams"),
            (
                "runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/",
                "models/vits-aishell3-zh-int8/model.onnx",
            ),
        ] {
            assert_eq!(
                builtin_model_storage_relpath(&format!("{prefix}{leaf}")),
                Some(leaf)
            );
        }
        for unknown in [
            "runtime/ocr-runtime/python.exe",
            "model-assets/models/foo",
            "runtime/model-assets/models/",
            "runtime/model-assets/models/x/../foo",
            "runtime/model-assets/models/x\\foo",
            "runtime/model-assets/models/x:foo",
            "runtime/model-assets/models/dir./foo",
        ] {
            assert_eq!(builtin_model_storage_relpath(unknown), None);
        }
    }
}
