fn main() {
    if std::env::var_os("CARGO_FEATURE_SHELL").is_some() {
        tauri_build::try_build(tauri_build::Attributes::new().app_manifest(
            tauri_build::AppManifest::new().commands(&[
                "client_snapshot", "client_identity_import", "client_identity_unlock", "client_identity_lock",
                "client_source_add", "client_source_connect", "client_source_login", "client_source_disconnect",
                "client_source_forget", "client_account_logout", "client_forum_read", "client_feedback_save",
                "client_conversation_read", "client_conversation_mutate", "client_forum_mutate",
                "client_pixel_room_read", "client_pixel_room_mutate", "client_source_page_refresh",
                "client_server_authorization_manage",
                "client_local_files_read", "client_transfer_queue", "client_transfer_query",
                "client_transfer_cancel_download", "client_file_pick", "client_file_discard_unused_choices",
                "client_component_open", "client_component_layout", "client_component_detach",
            ]),
        )).expect("remote client command manifest");
    }
}
