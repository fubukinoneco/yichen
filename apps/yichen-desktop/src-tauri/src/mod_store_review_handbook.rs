pub(crate) const COMPONENT_ENTRY: &str = "handbooks/component_install.md";
pub(crate) const COMPONENT_RESOURCE: &str = "review.handbook";

// The captured subject chooses one resource. The worker cannot choose a handbook by path.
pub(crate) fn resource_for(entry_ref: &str) -> Option<&'static str> {
    match entry_ref {
        COMPONENT_ENTRY => Some(COMPONENT_RESOURCE),
        "handbooks/conversation_plugin_install.md" => Some("review.handbook.conversation_plugin"),
        "handbooks/beichen_capability_protocol_install.md" => {
            Some("review.handbook.beichen_capability_protocol")
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_frozen_handbook_maps_to_its_own_resource() {
        for (entry, resource) in [
            ("handbooks/component_install.md", "review.handbook"),
            ("handbooks/conversation_plugin_install.md", "review.handbook.conversation_plugin"),
            ("handbooks/beichen_capability_protocol_install.md", "review.handbook.beichen_capability_protocol"),
        ] {
            assert_eq!(resource_for(entry), Some(resource));
        }
        for entry in ["", "review.handbook", "handbooks/other.md", "../handbooks/conversation_plugin_install.md"] {
            assert_eq!(resource_for(entry), None);
        }
    }
}
