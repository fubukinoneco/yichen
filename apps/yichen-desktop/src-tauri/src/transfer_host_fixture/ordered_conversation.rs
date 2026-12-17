use super::*;
use crate::file_picker::{DesktopFilePickerState, SYSTEM_FILE_PICKER_REGISTER_COMMAND};
use crate::interconnect_runtime::{conversation_files_native, conversation_media_native};
use crate::remote_capability_adapter::SERVER_CONVERSATION_CONTENT_ID;
use crate::remote_capability_commands::WORKSPACE_REMOTE_CAPABILITY_INVOKE_COMMAND;
use crate::workspace_directory::DesktopWorkspaceState;
use serde::de::DeserializeOwned;
use yichen_contracts::{
    CONVERSATION_CONTENT_MESSAGES_ACTION, CONVERSATION_CONTENT_RECEIPT_ACTION,
    CONVERSATION_CONTENT_SEND_ACTION, CONVERSATION_FILE_METADATA_ACTION,
    CONVERSATION_FILE_RECEIPT_ACTION, CONVERSATION_FILE_SEND_ACTION, CommandResponseEnvelope,
    ConversationContentPartV1, ConversationContentV1, ConversationDownloadReferenceV1, ConversationFileMetadataPageV1,
    ConversationFileScopeV1, NativeConversationFileDownloadRequestV1,
    NativeConversationFilePrepareRequestV1, ServerConversationContentMessagePageV1,
    ServerConversationContentMessageReceiptV1, ServerConversationContentMessageSendResultV1,
    ServerConversationFileMessageReceiptV1, ServerConversationFileMessageSendResultV1,
    ServerConversationFileSendArgumentsV1, ServerConversationMessageTarget, SystemFilePickerMode,
    SystemFilePickerRegisterRequest, SystemFilePickerRequest,
};
use yichen_transfer::ConversationAttachmentStore;

fn connect_client(
    client: &NativeApp,
    data_root: &Path,
    known: KnownWorkspaceConnection,
) -> KnownWorkspaceConnection {
    let layout = DataRootLayout::initialize(&std::env::current_exe().unwrap(), Some(data_root))
        .expect("owned client layout");
    let picker = DesktopFilePickerState::default();
    assert!(client.app.manage(
        ConversationAttachmentStore::new(
            layout.directory(yichen_runtime::DataDirectory::BeichenSidecar),
            picker.registry(),
        )
        .expect("owned client attachment store")
    ));
    assert!(client.app.manage(picker));
    assert!(client.app.manage(DesktopWorkspaceState::default()));
    assert!(client.app.manage(crate::mode::DesktopModeState::new(&layout).unwrap()));

    let (entry, page, current) = authenticate_known_workspace_scoped(
        &client.app.state::<DesktopIdentityState>(),
        &client.app.state::<DesktopInterconnectState>(),
        &known,
        &client.scope,
    )
    .expect("authenticated client projection");
    if current != known {
        WorkspaceConnectionStore::replace_if_current(&client.scope.profile, &known, current.clone())
            .expect("authenticated connection binding");
    }
    let workspaces = client.app.state::<DesktopWorkspaceState>();
    let local = &client.scope.native.personal_workspace_id;
    workspaces.install_remote_projection(local, entry, page).unwrap();
    workspaces.switch(local, &current.workspace_id).unwrap();
    current
}

fn succeeded<T>(response: CommandResponseEnvelope<T>, step: &str) -> T {
    match response.outcome {
        CommandOutcome::Succeeded { data } => data,
        CommandOutcome::Failed { error } => panic!("{step}: {}", error.code),
    }
}

fn select(client: &NativeApp, path: &Path, purpose: &str) -> String {
    let picker = client.app.state::<DesktopFilePickerState>();
    let selection = succeeded(
        picker.handle_register(
            test_command(
                SYSTEM_FILE_PICKER_REGISTER_COMMAND,
                "owned conversation selection",
                SystemFilePickerRegisterRequest {
                    component_scope: None,
                    request: SystemFilePickerRequest {
                        request_id: ipc::random_hex(16).unwrap(),
                        mode: SystemFilePickerMode::Files,
                        multiple: true,
                        recursive: false,
                        title: None,
                        filters: vec![],
                        purpose: purpose.into(),
                    },
                    selected_paths: vec![path.to_str().unwrap().into()],
                },
            ),
            Some(&client.scope.native.owner_person_id),
        )
        .unwrap(),
        "owned picker registry",
    );
    picker.bind_native_selection_epoch(
        &selection,
        &client.scope.native.owner_person_id,
        &client.scope.epoch,
    )
    .unwrap();
    assert_eq!(selection.items.len(), 1);
    selection.items.into_iter().next().unwrap().item_ref
}

fn request(
    workspace: &str,
    action: &str,
    mutation_id: Option<&str>,
    arguments: Value,
) -> WorkspaceRemoteCapabilityInvokeRequest {
    WorkspaceRemoteCapabilityInvokeRequest {
        workspace_id: workspace.into(),
        content_id: SERVER_CONVERSATION_CONTENT_ID.into(),
        action: action.into(),
        effect: if mutation_id.is_some() {
            RemoteRequestEffect::Mutation
        } else {
            RemoteRequestEffect::ReadOnly
        },
        idempotency_key: mutation_id.map(str::to_owned),
        arguments,
    }
}

fn invoke<T: DeserializeOwned>(
    client: &NativeApp,
    payload: WorkspaceRemoteCapabilityInvokeRequest,
    field: &str,
) -> T {
    let action = payload.action.clone();
    let command = test_command(WORKSPACE_REMOTE_CAPABILITY_INVOKE_COMMAND, &action, payload);
    let response = tauri::async_runtime::block_on(crate::workspace_remote_capability_invoke(
        client.app.handle().clone(), command,
    ))
    .unwrap_or_else(|code| panic!("{action}: {code}"));
    let data = succeeded(response, &action);
    assert_eq!(data.content_id, SERVER_CONVERSATION_CONTENT_ID);
    assert_eq!(data.action, action);
    serde_json::from_value(data.data[field].clone())
        .unwrap_or_else(|error| panic!("{action} omitted or changed {field}: {error}"))
}

fn png_bytes() -> Vec<u8> {
    let mut state = 0x72e53a91_u32;
    let pixels: Vec<u8> = (0..192 * 128 * 3)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as u8
        })
        .collect();
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, 192, 128);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.write_header().unwrap().write_image_data(&pixels).unwrap();
    }
    assert!(bytes.len() > 65_536, "exercise more than one binary range");
    bytes
}

#[test]
#[ignore = "isolated Windows Wry, prepared PostgreSQL, synthetic in-memory accounts and pinned loopback TLS; no renderer or OS picker"]
fn real_account_tls_ordered_conversation_image_and_file() {
    let started = Instant::now();
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .canonicalize()
        .unwrap();
    // NativeApp's in-process file fixture admits only roots below .validation.
    let output = workspace.join(".validation/transfer-host-20261007");
    fs::create_dir_all(&output).unwrap();
    let output = output.canonicalize().expect("owned output directory");
    assert!(output.starts_with(workspace.join(".validation")));
    let root = output.join(format!("ordered-chat-{}", ipc::random_hex(8).unwrap()));
    fs::create_dir(&root).unwrap();
    assert_eq!(root.canonicalize().unwrap().parent(), Some(output.as_path()));
    println!("ordered chat fixture retained: {}", root.display());
    let runtime = workspace.join("var/vendor/postgresql-17.10-windows-x86_64")
        .canonicalize().expect("prepared fixture PostgreSQL");
    let sender_root = root.join("sender-data");
    let receiver_root = root.join("receiver-data");
    let mut host = NativeApp::new(&root.join("host-data"), &runtime, "ordered-host", "a");
    let mut sender = NativeApp::new(&sender_root, &runtime, "ordered-sender", "b");
    let mut receiver = NativeApp::new(&receiver_root, &runtime, "ordered-receiver", "c");
    let (initialized, context) = start_host(&host, &root);
    // Use the normal registration/account flow without the unrelated session-time probe in join().
    let (sender_connection, _, _) = bootstrap::join_with_page(
        &host, &sender, &initialized, &context, &RegistrationInputs::with_account("ordered_sender"),
    );
    let (receiver_connection, _, _) = bootstrap::join_with_page(
        &host, &receiver, &initialized, &context, &RegistrationInputs::with_account("ordered_receiver"),
    );
    let sender_connection = connect_client(&sender, &sender_root, sender_connection);
    let receiver_connection = connect_client(&receiver, &receiver_root, receiver_connection);
    let workspace = &sender_connection.workspace_id;
    let sender_id = &sender_connection.member_card.as_ref().unwrap().claims.member_id;
    let receiver_id = &receiver_connection.member_card.as_ref().unwrap().claims.member_id;
    assert_eq!(workspace, &receiver_connection.workspace_id);
    assert_ne!(sender_id, receiver_id);
    assert_ne!(sender.scope.native.owner_person_id, receiver.scope.native.owner_person_id);
    println!("ordered chat stage=authenticated_independent_clients");

    let bytes = png_bytes();
    let image_path = root.join("ordered.png");
    fs::write(&image_path, &bytes).unwrap();
    let image = {
        let person = &sender.scope.native.owner_person_id;
        let selected_ref = select(&sender, &image_path, "conversation.image_prepare");
        let store = sender.app.state::<ConversationAttachmentStore>();
        let now = ipc::unix_time_ms().unwrap();
        let selected = store.stage_user_files(person, &[selected_ref], now).expect("stage original PNG");
        store.prepare_selected_image(person, &selected[0], now).expect("prepare original PNG")
    };
    assert_eq!(image.media_ref.byte_length, bytes.len() as u64);
    let content = ConversationContentV1 {
        version: 1,
        parts: vec![
            ConversationContentPartV1::Text { part_id: "lead".into(), text: "Caption before the image\n".into() },
            ConversationContentPartV1::Attachment { part_id: "image".into(), attachment: image },
            ConversationContentPartV1::Text { part_id: "tail".into(), text: "\nCaption after the image".into() },
        ],
    };
    let image_key = ipc::random_hex(16).unwrap();
    let image_send = request(workspace, CONVERSATION_CONTENT_SEND_ACTION, Some(&image_key), json!({
        "mutation_id": image_key, "target": ServerConversationMessageTarget::PublicRoom,
        "reply_to_message_id": null, "body_text": content.legacy_body(), "content": content,
    }));
    let image_fingerprint = capability_fingerprint_for_test(&serde_json::to_value(&image_send).unwrap());
    let mixed: ServerConversationContentMessageSendResultV1 = invoke(&sender, image_send, "result");
    assert_eq!(mixed.version, 1);
    assert_eq!(&mixed.message.message.author_member_id, sender_id);
    assert_eq!(mixed.message.content, content);
    let thread = &mixed.thread.thread_id;
    let image_message = &mixed.message.message;
    println!("ordered chat stage=image_published message={} sequence={}", image_message.message_id, image_message.thread_sequence);

    const FILE_BYTES: &[u8] = b"Independent conversation file\r\nfirst\0last\xff";
    let file_path = root.join("ordered.bin");
    fs::write(&file_path, FILE_BYTES).unwrap();
    let prepared = succeeded(crate::beichen_conversation_file_prepare(sender.app.handle().clone(),
        test_command(conversation_files_native::PREPARE_COMMAND, "owned conversation file", NativeConversationFilePrepareRequestV1 {
            item_refs: vec![select(&sender, &file_path, "conversation.file_prepare")],
        })).expect("prepare plain file from original picker reference"), "prepare plain file");
    assert_eq!(prepared.files.len(), 1);
    assert_eq!(prepared.files[0].file_ref.byte_length, FILE_BYTES.len() as u64);
    let file_key = ipc::random_hex(16).unwrap();
    let file_send = request(workspace, CONVERSATION_FILE_SEND_ACTION, Some(&file_key),
        serde_json::to_value(ServerConversationFileSendArgumentsV1 {
            mutation_id: file_key.clone(), target: ServerConversationMessageTarget::PublicRoom,
            reply_to_message_id: Some(image_message.message_id.clone()),
            text: "Independent attachment".into(), files: prepared.files.clone(),
        }).unwrap());
    let file_fingerprint = capability_fingerprint_for_test(&serde_json::to_value(&file_send).unwrap());
    let file: ServerConversationFileMessageSendResultV1 = invoke(&sender, file_send, "result");
    assert_eq!(file.files, prepared.files);
    assert_eq!(&file.message.author_member_id, sender_id);
    assert_eq!(&file.message.thread_id, thread);
    assert_eq!(file.message.reply_to_message_id.as_ref(), Some(&image_message.message_id));
    assert_eq!(file.message.thread_sequence, image_message.thread_sequence + 1);

    // Reconcile by the original mutation and fingerprint, after a later send; don't resend.
    let image_receipt: ServerConversationContentMessageReceiptV1 = invoke(&sender, request(workspace,
        CONVERSATION_CONTENT_RECEIPT_ACTION, None, json!({"mutation_id": image_key, "request_fingerprint": image_fingerprint})), "receipt");
    assert_eq!(image_receipt.mutation_id, image_key);
    assert_eq!(image_receipt.request_fingerprint, image_fingerprint);
    assert_eq!(image_receipt.result.as_ref(), Some(&mixed));
    let file_receipt: ServerConversationFileMessageReceiptV1 = invoke(&sender, request(workspace,
        CONVERSATION_FILE_RECEIPT_ACTION, None, json!({"mutation_id": file_key, "request_fingerprint": file_fingerprint})), "receipt");
    assert_eq!(file_receipt.mutation_id, file_key);
    assert_eq!(file_receipt.request_fingerprint, file_fingerprint);
    assert_eq!(file_receipt.result.as_ref(), Some(&file));
    println!("ordered chat stage=exact_original_receipts file_message={} sequence={}", file.message.message_id, file.message.thread_sequence);

    let page = |before: Option<u64>| -> ServerConversationContentMessagePageV1 {
        invoke(&receiver, request(workspace, CONVERSATION_CONTENT_MESSAGES_ACTION, None, json!({
            "thread_id": thread, "before_thread_sequence": before, "limit": 1,
        })), "content_message_page")
    };
    let latest = page(None);
    assert_eq!(&latest.thread_id, thread);
    assert_eq!(latest.messages.len(), 1);
    assert_eq!(latest.messages[0].message, file.message);
    assert_eq!(latest.next_before_thread_sequence, Some(file.message.thread_sequence));
    let previous = page(latest.next_before_thread_sequence);
    assert_eq!(&previous.thread_id, thread);
    assert_eq!(previous.messages.as_slice(), std::slice::from_ref(&mixed.message));
    assert_eq!(previous.next_before_thread_sequence, None);
    let received = &previous.messages[0];
    let ConversationContentPartV1::Attachment { attachment, .. } = &received.content.parts[1] else {
        panic!("the receiver did not see the image between both text parts");
    };
    let received_png = conversation_media_native::read_explicit_human_image(receiver.app.handle(),
        &receiver.scope, &NativeConversationFileDownloadRequestV1 {
            workspace_id: workspace.clone(), scope: ConversationFileScopeV1::Server, conversation_id: thread.clone(),
            message_id: received.message.message_id.clone(),
            reference: ConversationDownloadReferenceV1::Image { media_ref: attachment.media_ref.clone() },
        }, &attachment.media_ref).expect("receiver download/preview using its actual history binding");
    assert!(received_png == bytes, "receiver PNG bytes changed");

    let metadata: ConversationFileMetadataPageV1 = invoke(&receiver, request(workspace,
        CONVERSATION_FILE_METADATA_ACTION, None, json!({
            "conversation_id": thread, "message_ids": [&received.message.message_id, &latest.messages[0].message.message_id],
        })), "metadata");
    assert_eq!(&metadata.conversation_id, thread);
    assert_eq!(metadata.messages.len(), 1, "image lane is not an ordinary file attachment");
    let received_file = &metadata.messages[0];
    assert_eq!(received_file.message_id, latest.messages[0].message.message_id);
    assert_eq!(received_file.files, file.files);
    let snapshot = conversation_files_native::file_snapshot(receiver.app.handle(), &receiver.scope,
        &NativeConversationFileDownloadRequestV1 {
            workspace_id: workspace.clone(), scope: ConversationFileScopeV1::Server, conversation_id: thread.clone(),
            message_id: received_file.message_id.clone(),
            reference: ConversationDownloadReferenceV1::File { file_ref: received_file.files[0].file_ref.clone() },
        }).expect("receiver file preview/save snapshot using the authorized message");
    let readback = snapshot.read(0, FILE_BYTES.len() as u32).expect("read exact file bytes");
    assert!(readback == FILE_BYTES, "receiver ordinary file bytes changed");

    drop(context);
    receiver.finish();
    sender.finish();
    host.finish();
    println!("ordered chat fixture passed: exact receipts=2 pages=2 parts=3 image_bytes={} file_bytes={} elapsed_ms={}",
        bytes.len(), FILE_BYTES.len(), started.elapsed().as_millis());
}
