pub(crate) fn capacity_lock_identity(
    workspace_id: &str,
    member_id: &str,
    operation: &str,
) -> String {
    format!("remote-replay-capacity:{workspace_id}:{member_id}:{operation}")
}

#[cfg(test)]
mod tests {
    use super::capacity_lock_identity;

    #[test]
    fn capacity_lock_is_shared_by_all_server_business_adapters() {
        assert_eq!(
            capacity_lock_identity("workspace", "member", "workspace.capability.invoke"),
            "remote-replay-capacity:workspace:member:workspace.capability.invoke"
        );
    }
}
