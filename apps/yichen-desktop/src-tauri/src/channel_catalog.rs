use std::path::PathBuf;

use yichen_runtime::{DataDirectory, DataRootLayout};

pub(crate) struct ChannelCatalogPaths {
    pub models: PathBuf,
    pub search: PathBuf,
    pub permits: PathBuf,
}

/// The registered data stays in Beichen's canonical profile. Only permits
/// survive independently of profile replacement.
pub(crate) fn paths(
    layout: &DataRootLayout,
    person_id: &str,
) -> Result<ChannelCatalogPaths, &'static str> {
    if person_id.is_empty()
        || person_id.len() > 128
        || matches!(person_id, "." | "..")
        || !person_id.bytes().all(|value| value.is_ascii_alphanumeric() || matches!(value, b'.' | b'_' | b'-'))
    {
        return Err("channels.owner_invalid");
    }
    let root = layout.directory(DataDirectory::BeichenSidecar).join(person_id);
    Ok(ChannelCatalogPaths {
        models: root.join("config").join("llm_core"),
        search: root.join("runtime_state").join("beichen_hub").join("search_channels.json"),
        permits: layout.directory(DataDirectory::System).join("beichen-channel-permits").join(person_id),
    })
}
