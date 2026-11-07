#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::fmt;

use serde_json::{Value, json};
use yichen_contracts::{
    COLLECTION_CONTRACT_VERSION, COLLECTION_QUERY_MAX_PAGE_SIZE, CURRENT_PROTOCOL_VERSION,
    CollectionViewKind, ComponentDependency, ComponentDependencyAvailability,
    ComponentDependencyKind, ComponentToolRequirement, ConfirmationRisk, LLM_TOOLBOX_MAX_ROUTE_CATALOG_ENTRIES,
    SYSTEM_FILE_PICKER_MAX_ENUMERATED_ITEMS, SYSTEM_FILE_PICKER_MAX_ITEMS,
    SYSTEM_SAVE_FILE_MAX_BYTES, TEXT_EDITOR_CONTRACT_VERSION, TEXT_EDITOR_MAX_CONTENT_BYTES,
    TextEditorConfiguration, TextEditorFeature, TextEditorFormat, YICHEN_TOOL_RESULT_MAX_BYTES,
    YichenToolConfirmationPolicy, YichenToolDefinition, YichenToolExecutionLimits,
    YichenToolExecutionMode, YichenToolIdentityKind, YichenToolPackage, YichenToolSideEffect,
    YichenToolWorkspaceScope,
};

pub const TEXT_EDITOR_PACKAGE_ID: &str = "yichen.text_editor";
pub const TEXT_EDITOR_TOOL_ID: &str = "yichen.text_editor.compose";
pub const TEXT_EDITOR_VERSION: &str = "0.3.0";
pub const DOCUMENT_IO_PACKAGE_ID: &str = "yichen.document_io";
pub const DOCUMENT_IO_TOOL_ID: &str = "yichen.document_io.convert";
pub const DOCUMENT_IO_VERSION: &str = "0.2.0";
pub const DOCUMENT_READER_PACKAGE_ID: &str = "yichen.document_reader";
pub const DOCUMENT_READER_TOOL_ID: &str = "yichen.document_reader.session";
pub const DOCUMENT_READER_VERSION: &str = "0.1.0";
pub const DOCUMENT_READER_MAX_SOURCE_BYTES: usize = 33_554_432;
pub const DOCUMENT_READER_MAX_PAGES: u16 = 5_000;
pub const DOCUMENT_READER_MAX_SEARCH_RESULTS: u16 = 200;
pub const DOCUMENT_READER_MAX_CONCURRENT_OPERATIONS: u8 = 4;
pub const DOCUMENT_READER_MAX_CONCURRENT_RENDERS: u8 = 2;
pub const DOCUMENT_READER_MAX_PENDING_RENDERS: u8 = 4;
pub const TIMED_TEXT_PACKAGE_ID: &str = "yichen.timed_text";
pub const TIMED_TEXT_TOOL_ID: &str = "yichen.timed_text.parse";
pub const TIMED_TEXT_VERSION: &str = "0.1.0";
pub const TIMED_TEXT_MAX_SOURCE_BYTES: usize = 1_048_576;
pub const TIMED_TEXT_MAX_CUES: u16 = 10_000;
pub const ANNOTATION_STORE_PACKAGE_ID: &str = "yichen.annotation_store";
pub const ANNOTATION_STORE_LIST_TOOL_ID: &str = "yichen.annotation_store.list";
pub const ANNOTATION_STORE_UPSERT_TOOL_ID: &str = "yichen.annotation_store.upsert";
pub const ANNOTATION_STORE_DELETE_TOOL_ID: &str = "yichen.annotation_store.delete";
pub const ANNOTATION_STORE_VERSION: &str = "0.1.0";
pub const ANNOTATION_STORE_MAX_PAGE_SIZE: u16 = 50;
pub const ANNOTATION_STORE_MAX_BODY_CHARS: u16 = 8_192;
pub const COMPONENT_USER_DATA_PACKAGE_ID: &str = "yichen.component_user_data";
pub const COMPONENT_USER_DATA_ATOMIC_REPLACE_TOOL_ID: &str =
    "yichen.component_user_data.atomic_replace";
pub const COMPONENT_USER_DATA_DELETE_TOOL_ID: &str = "yichen.component_user_data.delete";
pub const COMPONENT_USER_DATA_LIST_TOOL_ID: &str = "yichen.component_user_data.list";
pub const COMPONENT_USER_DATA_READ_TOOL_ID: &str = "yichen.component_user_data.read";
pub const COMPONENT_USER_DATA_VERSION: &str = "0.1.0";
pub const LLM_WORKBENCH_PACKAGE_ID: &str = "yichen.workbench";
pub const LLM_WORKBENCH_LEGACY_PACKAGE_ID: &str = "yichen.llm_workbench";
pub const LLM_WORKBENCH_CANCEL_TOOL_ID: &str = "yichen.workbench.cancel";
pub const LLM_WORKBENCH_POLL_TOOL_ID: &str = "yichen.workbench.poll";
pub const LLM_WORKBENCH_RESOLVE_ROUTE_TOOL_ID: &str = "yichen.workbench.resolve_route";
pub const LLM_WORKBENCH_ROUTE_CATALOG_TOOL_ID: &str = "yichen.workbench.route_catalog";
pub const LLM_WORKBENCH_RUN_CANCEL_TOOL_ID: &str = "yichen.workbench.run_cancel";
pub const LLM_WORKBENCH_RUN_GET_TOOL_ID: &str = "yichen.workbench.run_get";
pub const LLM_WORKBENCH_RUN_SUBMIT_TOOL_ID: &str = "yichen.workbench.run_submit";
pub const LLM_WORKBENCH_SUBMIT_TOOL_ID: &str = "yichen.workbench.submit";
pub const LLM_WORKBENCH_TASK_SUBMIT_TOOL_ID: &str = "yichen.workbench.task_submit";
pub const LLM_WORKBENCH_TASK_GET_TOOL_ID: &str = "yichen.workbench.task_get";
pub const LLM_WORKBENCH_TASK_LIST_TOOL_ID: &str = "yichen.workbench.task_list";
pub const LLM_WORKBENCH_TASK_CANCEL_TOOL_ID: &str = "yichen.workbench.task_cancel";
pub const LLM_WORKBENCH_TASK_TERMINAL_REPORT_PULL_TOOL_ID: &str =
    "yichen.workbench.task_terminal_report_pull";
pub const LLM_WORKBENCH_TASK_TERMINAL_REPORT_ACK_TOOL_ID: &str =
    "yichen.workbench.task_terminal_report_ack";
pub const LLM_WORKBENCH_VERSION: &str = "0.2.0";
pub const LLM_WORKBENCH_LEGACY_VERSION: &str = "0.1.0";
pub const SPREADSHEET_IO_PACKAGE_ID: &str = "yichen.spreadsheet_io";
pub const SPREADSHEET_IO_EXPORT_XLSX_TOOL_ID: &str = "yichen.spreadsheet_io.export_xlsx";
pub const SPREADSHEET_IO_VERSION: &str = "0.1.0";
pub const JSON_SAFE_INTEGER_MAX: u64 = 9_007_199_254_740_991;
pub const MEDIA_PLAYER_PACKAGE_ID: &str = "yichen.media_player";
pub const MEDIA_PLAYER_OPEN_REFERENCE_TOOL_ID: &str = "yichen.media_player.open_reference";
pub const MEDIA_PLAYER_OPEN_NETWORK_REFERENCE_TOOL_ID: &str =
    "yichen.media_player.open_network_reference";
pub const MEDIA_PLAYER_TOOL_ID: &str = "yichen.media_player.playback";
pub const MEDIA_PLAYER_RELEASE_REFERENCE_TOOL_ID: &str = "yichen.media_player.release_reference";
pub const MEDIA_PLAYER_VERSION: &str = "0.3.0";
pub const MEDIA_PLAYER_MAX_SOURCE_BYTES: usize = 33_554_432;
pub const MEDIA_PLAYER_MAX_LOAD_TIMEOUT_MS: u32 = 120_000;
pub const MEDIA_PLAYER_MAX_CONCURRENT_LOADS: u8 = 1;
pub const MEDIA_PLAYER_MAX_TIME_SECONDS: u32 = u32::MAX;

pub const VIDEO_PACKAGE_ID: &str = "yichen.video";
pub const VIDEO_VERSION: &str = "0.1.0";
pub const VIDEO_CONTROL_TOOL_ID: &str = "yichen.video.control_playback";
pub const VIDEO_DANMAKU_FETCH_TOOL_ID: &str = "yichen.video.danmaku_fetch";
pub const VIDEO_OPEN_LOCAL_TOOL_ID: &str = "yichen.video.open_local_source";
pub const VIDEO_OPEN_NETWORK_TOOL_ID: &str = "yichen.video.open_network_source";
pub const VIDEO_PARSE_TIMED_TEXT_TOOL_ID: &str = "yichen.video.parse_timed_text";
pub const VIDEO_RELEASE_SOURCE_TOOL_ID: &str = "yichen.video.release_source";
pub const VIDEO_SET_OVERLAY_TOOL_ID: &str = "yichen.video.set_overlay";

pub const VIDEO_SLICE_PLAYBACK: &str = "video.playback";
pub const VIDEO_SLICE_SOURCE_LOCAL: &str = "video.source.local";
pub const VIDEO_SLICE_SOURCE_NETWORK: &str = "video.source.network";
pub const VIDEO_SLICE_FILE_PICKER: &str = "video.file_picker";
pub const VIDEO_SLICE_SUBTITLE_PARSE: &str = "video.subtitle.parse";
pub const VIDEO_SLICE_SUBTITLE_OVERLAY: &str = "video.subtitle.overlay";
pub const VIDEO_SLICE_DANMAKU_PARSE: &str = "video.danmaku.parse";
pub const VIDEO_SLICE_DANMAKU_OVERLAY: &str = "video.danmaku.overlay";
pub const VIDEO_SLICE_DANMAKU_FETCH: &str = "video.danmaku.fetch";

const VIDEO_SLICES: [&str; 9] = [
    VIDEO_SLICE_DANMAKU_FETCH,
    VIDEO_SLICE_DANMAKU_OVERLAY,
    VIDEO_SLICE_DANMAKU_PARSE,
    VIDEO_SLICE_FILE_PICKER,
    VIDEO_SLICE_PLAYBACK,
    VIDEO_SLICE_SOURCE_LOCAL,
    VIDEO_SLICE_SOURCE_NETWORK,
    VIDEO_SLICE_SUBTITLE_OVERLAY,
    VIDEO_SLICE_SUBTITLE_PARSE,
];

pub const MUSIC_PACKAGE_ID: &str = "yichen.music";
pub const MUSIC_VERSION: &str = "0.1.0";
pub const MUSIC_CONTROL_TOOL_ID: &str = "yichen.music.control_playback";
pub const MUSIC_OPEN_LOCAL_TOOL_ID: &str = "yichen.music.open_local_source";
pub const MUSIC_OPEN_NETWORK_TOOL_ID: &str = "yichen.music.open_network_source";
pub const MUSIC_PARSE_LYRICS_TOOL_ID: &str = "yichen.music.parse_lyrics";
pub const MUSIC_RELEASE_SOURCE_TOOL_ID: &str = "yichen.music.release_source";
pub const MUSIC_SYNC_LYRICS_TOOL_ID: &str = "yichen.music.sync_lyrics";

pub const MUSIC_SLICE_PLAYBACK: &str = "music.playback";
pub const MUSIC_SLICE_SOURCE_LOCAL: &str = "music.source.local";
pub const MUSIC_SLICE_SOURCE_NETWORK: &str = "music.source.network";
pub const MUSIC_SLICE_FILE_PICKER: &str = "music.file_picker";
pub const MUSIC_SLICE_LYRICS_PARSE: &str = "music.lyrics.parse";
pub const MUSIC_SLICE_LYRICS_SYNC: &str = "music.lyrics.sync";

const MUSIC_SLICES: [&str; 6] = [
    MUSIC_SLICE_FILE_PICKER,
    MUSIC_SLICE_LYRICS_PARSE,
    MUSIC_SLICE_LYRICS_SYNC,
    MUSIC_SLICE_PLAYBACK,
    MUSIC_SLICE_SOURCE_LOCAL,
    MUSIC_SLICE_SOURCE_NETWORK,
];

pub const SYSTEM_FILE_PICKER_PACKAGE_ID: &str = "yichen.system_file_picker";
pub const SYSTEM_FILE_PICKER_TOOL_ID: &str = "yichen.system_file_picker.select";
pub const SYSTEM_FILE_PICKER_READ_TOOL_ID: &str = "yichen.system_file_picker.read";
pub const SYSTEM_FILE_PICKER_ENUMERATE_TOOL_ID: &str = "yichen.system_file_picker.enumerate";
pub const SYSTEM_FILE_PICKER_RELEASE_TOOL_ID: &str = "yichen.system_file_picker.release";
pub const SYSTEM_FILE_PICKER_RENEW_TOOL_ID: &str = "yichen.system_file_picker.renew";
pub const SYSTEM_FILE_PICKER_PREPARE_ASSET_TOOL_ID: &str =
    "yichen.system_file_picker.prepare_asset_reference";
pub const SYSTEM_FILE_PICKER_SAVE_TOOL_ID: &str = "yichen.system_file_picker.save_destination";
pub const SYSTEM_FILE_PICKER_RESOURCE_SAVE_TOOL_ID: &str = "yichen.system_file_picker.save_resource_data";

/// The closed native client file callbacks, excluding Host asset preparation.
pub fn component_local_file_tool_ids() -> &'static [&'static str] {
    &[
        SYSTEM_FILE_PICKER_TOOL_ID, SYSTEM_FILE_PICKER_ENUMERATE_TOOL_ID,
        SYSTEM_FILE_PICKER_READ_TOOL_ID, SYSTEM_FILE_PICKER_RELEASE_TOOL_ID,
        SYSTEM_FILE_PICKER_RENEW_TOOL_ID, SYSTEM_FILE_PICKER_SAVE_TOOL_ID,
    ]
}
/// The original managed client media callbacks, never a provider-source grant.
pub fn component_local_media_tool_ids() -> &'static [&'static str] {
    &[
        MEDIA_PLAYER_OPEN_REFERENCE_TOOL_ID,
        MEDIA_PLAYER_RELEASE_REFERENCE_TOOL_ID,
        MUSIC_OPEN_LOCAL_TOOL_ID,
        MUSIC_RELEASE_SOURCE_TOOL_ID,
        VIDEO_OPEN_LOCAL_TOOL_ID,
        VIDEO_RELEASE_SOURCE_TOOL_ID,
    ]
}
pub const SYSTEM_FILE_PICKER_VERSION: &str = "0.3.3";
pub const COLLECTION_PACKAGE_ID: &str = "yichen.collection";
pub const COLLECTION_TOOL_ID: &str = "yichen.collection.render";
pub const COLLECTION_VERSION: &str = "0.1.0";
pub const OPERATION_FEEDBACK_PACKAGE_ID: &str = "yichen.operation_feedback";
pub const OPERATION_FEEDBACK_CONFIRMATION_TOOL_ID: &str = "yichen.operation_feedback.confirmation";
pub const OPERATION_FEEDBACK_FORM_TOOL_ID: &str = "yichen.operation_feedback.form_validation";
pub const OPERATION_FEEDBACK_TASK_TOOL_ID: &str = "yichen.operation_feedback.task_progress";
pub const OPERATION_FEEDBACK_VERSION: &str = "0.1.0";
pub const STANDARD_TOOL_CATALOG_VERSION: u16 = 1;

pub const TEXT_SLICE_MARKDOWN: &str = "text.markdown";
pub const TEXT_SLICE_PLAIN: &str = "text.plain";
pub const TEXT_SLICE_READ_ONLY: &str = "text.read_only";
pub const TEXT_SLICE_RICH: &str = "text.rich";
pub const TEXT_SLICE_SELECTION: &str = "text.selection";
pub const TEXT_SLICE_UNDO_REDO: &str = "text.undo_redo";
pub const TEXT_SLICE_CODE_BLOCK: &str = "text.code_block";
pub const TEXT_SLICE_INLINE_CODE: &str = "text.inline_code";
pub const TEXT_SLICE_LINK: &str = "text.link";
pub const TEXT_SLICE_LIST: &str = "text.list";
pub const TEXT_SLICE_MEDIA_AUDIO: &str = "text.media.audio";
pub const TEXT_SLICE_MEDIA_GIF: &str = "text.media.gif";
pub const TEXT_SLICE_MEDIA_IMAGE: &str = "text.media.image";
pub const TEXT_SLICE_MEDIA_VIDEO: &str = "text.media.video";
pub const TEXT_SLICE_TABLE: &str = "text.table";
pub const TEXT_SLICE_DOCUMENT: &str = "text.document";
pub const TEXT_SLICE_DOCUMENT_PAGINATION: &str = "text.document.pagination";
pub const TEXT_SLICE_DOCUMENT_OBJECTS: &str = "text.document.objects";
pub const TEXT_SLICE_DOCUMENT_CANVAS: &str = "text.document.canvas";
pub const TEXT_SLICE_DOCUMENT_WORKBOOK: &str = "text.document.workbook";
pub const TEXT_SLICE_DOCUMENT_DECK: &str = "text.document.deck";
pub const TEXT_SLICE_DOCUMENT_EXCHANGE: &str = "text.document.exchange";
pub const TEXT_SLICE_PRESENTATION: &str = "text.presentation";

const TEXT_EDITOR_SLICES: [&str; 23] = [
    TEXT_SLICE_CODE_BLOCK,
    TEXT_SLICE_DOCUMENT,
    TEXT_SLICE_DOCUMENT_CANVAS,
    TEXT_SLICE_DOCUMENT_DECK,
    TEXT_SLICE_DOCUMENT_EXCHANGE,
    TEXT_SLICE_DOCUMENT_OBJECTS,
    TEXT_SLICE_DOCUMENT_PAGINATION,
    TEXT_SLICE_DOCUMENT_WORKBOOK,
    TEXT_SLICE_INLINE_CODE,
    TEXT_SLICE_LINK,
    TEXT_SLICE_LIST,
    TEXT_SLICE_MARKDOWN,
    TEXT_SLICE_MEDIA_AUDIO,
    TEXT_SLICE_MEDIA_GIF,
    TEXT_SLICE_MEDIA_IMAGE,
    TEXT_SLICE_MEDIA_VIDEO,
    TEXT_SLICE_PLAIN,
    TEXT_SLICE_PRESENTATION,
    TEXT_SLICE_READ_ONLY,
    TEXT_SLICE_RICH,
    TEXT_SLICE_SELECTION,
    TEXT_SLICE_TABLE,
    TEXT_SLICE_UNDO_REDO,
];

pub const DOCUMENT_SLICE_EXPORT: &str = "document.export";
pub const DOCUMENT_SLICE_IMPORT: &str = "document.import";
const DOCUMENT_IO_SLICES: [&str; 2] = [DOCUMENT_SLICE_EXPORT, DOCUMENT_SLICE_IMPORT];

pub const DOCUMENT_READER_SLICE_LIFECYCLE: &str = "reader.lifecycle";
pub const DOCUMENT_READER_SLICE_OPEN: &str = "reader.open";
pub const DOCUMENT_READER_SLICE_RENDER: &str = "reader.render";
pub const DOCUMENT_READER_SLICE_SEARCH: &str = "reader.search";
const DOCUMENT_READER_SLICES: [&str; 4] = [
    DOCUMENT_READER_SLICE_LIFECYCLE,
    DOCUMENT_READER_SLICE_OPEN,
    DOCUMENT_READER_SLICE_RENDER,
    DOCUMENT_READER_SLICE_SEARCH,
];

pub const TIMED_TEXT_SLICE_PARSE: &str = "timed_text.parse";
const TIMED_TEXT_SLICES: [&str; 1] = [TIMED_TEXT_SLICE_PARSE];

pub const ANNOTATION_STORE_SLICE_CAS: &str = "annotation.cas";
pub const ANNOTATION_STORE_SLICE_RECORDS: &str = "annotation.records";
const ANNOTATION_STORE_SLICES: [&str; 2] =
    [ANNOTATION_STORE_SLICE_CAS, ANNOTATION_STORE_SLICE_RECORDS];

const COMPONENT_USER_DATA_SLICES: [&str; 4] = [
    "user_data.atomic_replace",
    "user_data.delete",
    "user_data.list",
    "user_data.read",
];

pub const LLM_WORKBENCH_SLICE_CANCEL: &str = "llm.cancel";
pub const LLM_WORKBENCH_SLICE_POLL: &str = "llm.poll";
pub const LLM_WORKBENCH_SLICE_RESOLVE_ROUTE: &str = "llm.resolve_route";
pub const LLM_WORKBENCH_SLICE_ROUTE_CATALOG: &str = "llm.route_catalog";
pub const LLM_WORKBENCH_SLICE_RUN_CANCEL: &str = "llm.run.cancel";
pub const LLM_WORKBENCH_SLICE_RUN_GET: &str = "llm.run.get";
pub const LLM_WORKBENCH_SLICE_RUN_SUBMIT: &str = "llm.run.submit";
pub const LLM_WORKBENCH_SLICE_SUBMIT: &str = "llm.submit";
pub const LLM_WORKBENCH_SLICE_TASK_SUBMIT: &str = "llm.task.submit";
pub const LLM_WORKBENCH_SLICE_TASK_GET: &str = "llm.task.get";
pub const LLM_WORKBENCH_SLICE_TASK_LIST: &str = "llm.task.list";
pub const LLM_WORKBENCH_SLICE_TASK_CANCEL: &str = "llm.task.cancel";
pub const LLM_WORKBENCH_SLICE_TASK_TERMINAL_REPORT_PULL: &str = "llm.task.terminal_report.pull";
pub const LLM_WORKBENCH_SLICE_TASK_TERMINAL_REPORT_ACK: &str = "llm.task.terminal_report.ack";
const LLM_WORKBENCH_SLICES: [&str; 6] = [
    LLM_WORKBENCH_SLICE_TASK_SUBMIT,
    LLM_WORKBENCH_SLICE_TASK_GET,
    LLM_WORKBENCH_SLICE_TASK_LIST,
    LLM_WORKBENCH_SLICE_TASK_CANCEL,
    LLM_WORKBENCH_SLICE_TASK_TERMINAL_REPORT_PULL,
    LLM_WORKBENCH_SLICE_TASK_TERMINAL_REPORT_ACK,
];

pub const SPREADSHEET_IO_SLICE_EXPORT_XLSX: &str = "spreadsheet.export.xlsx";
const SPREADSHEET_IO_SLICES: [&str; 1] = [SPREADSHEET_IO_SLICE_EXPORT_XLSX];

pub const MEDIA_PLAYER_SLICE_AUDIO: &str = "media.audio";
pub const MEDIA_PLAYER_SLICE_EVENTS: &str = "media.events";
pub const MEDIA_PLAYER_SLICE_LIFECYCLE: &str = "media.lifecycle";
pub const MEDIA_PLAYER_SLICE_PLAYBACK: &str = "media.playback";
pub const MEDIA_PLAYER_SLICE_SEEK: &str = "media.seek";
pub const MEDIA_PLAYER_SLICE_SOURCE_BYTES: &str = "media.source.bytes";
pub const MEDIA_PLAYER_SLICE_SOURCE_REFERENCE: &str = "media.source.reference";
pub const MEDIA_PLAYER_SLICE_SOURCE_NETWORK: &str = "media.source.network";
pub const MEDIA_PLAYER_SLICE_VIDEO: &str = "media.video";
pub const MEDIA_PLAYER_SLICE_VOLUME: &str = "media.volume";

const MEDIA_PLAYER_SLICES: [&str; 10] = [
    MEDIA_PLAYER_SLICE_AUDIO,
    MEDIA_PLAYER_SLICE_EVENTS,
    MEDIA_PLAYER_SLICE_LIFECYCLE,
    MEDIA_PLAYER_SLICE_PLAYBACK,
    MEDIA_PLAYER_SLICE_SEEK,
    MEDIA_PLAYER_SLICE_SOURCE_BYTES,
    MEDIA_PLAYER_SLICE_SOURCE_NETWORK,
    MEDIA_PLAYER_SLICE_SOURCE_REFERENCE,
    MEDIA_PLAYER_SLICE_VIDEO,
    MEDIA_PLAYER_SLICE_VOLUME,
];

pub const FILE_PICKER_SLICE_DIRECTORIES: &str = "file_picker.directories";
pub const FILE_PICKER_SLICE_ENUMERATE: &str = "file_picker.enumerate";
pub const FILE_PICKER_SLICE_FILES: &str = "file_picker.files";
pub const FILE_PICKER_SLICE_FILES_AND_DIRECTORIES: &str = "file_picker.files_and_directories";
pub const FILE_PICKER_SLICE_MULTIPLE: &str = "file_picker.multiple";
pub const FILE_PICKER_SLICE_PREPARE_ASSET_REFERENCE: &str = "file_picker.prepare_asset_reference";
pub const FILE_PICKER_SLICE_RECURSIVE: &str = "file_picker.recursive";
pub const FILE_PICKER_SLICE_READ_BYTES: &str = "file_picker.read_bytes";
pub const FILE_PICKER_SLICE_RELEASE: &str = "file_picker.release";
pub const FILE_PICKER_SLICE_RENEW: &str = "file_picker.renew";
pub const FILE_PICKER_SLICE_SAVE_DESTINATION: &str = "file_picker.save_destination";
pub const FILE_PICKER_SLICE_SAVE_RESOURCE_DATA: &str = "file_picker.save_resource_data";

const SYSTEM_FILE_PICKER_SLICES: [&str; 12] = [
    FILE_PICKER_SLICE_DIRECTORIES,
    FILE_PICKER_SLICE_ENUMERATE,
    FILE_PICKER_SLICE_FILES,
    FILE_PICKER_SLICE_FILES_AND_DIRECTORIES,
    FILE_PICKER_SLICE_MULTIPLE,
    FILE_PICKER_SLICE_PREPARE_ASSET_REFERENCE,
    FILE_PICKER_SLICE_RECURSIVE,
    FILE_PICKER_SLICE_READ_BYTES,
    FILE_PICKER_SLICE_RELEASE,
    FILE_PICKER_SLICE_RENEW,
    FILE_PICKER_SLICE_SAVE_DESTINATION,
    FILE_PICKER_SLICE_SAVE_RESOURCE_DATA,
];

pub const COLLECTION_SLICE_LIST: &str = "collection.list";
pub const COLLECTION_SLICE_TABLE: &str = "collection.table";
pub const COLLECTION_SLICE_TREE: &str = "collection.tree";
pub const COLLECTION_SLICE_SEARCH: &str = "query.search";
pub const COLLECTION_SLICE_FILTER: &str = "query.filter";
pub const COLLECTION_SLICE_SORT: &str = "query.sort";
pub const COLLECTION_SLICE_MULTI_SELECT: &str = "query.multi_select";

const COLLECTION_SLICES: [&str; 7] = [
    COLLECTION_SLICE_LIST,
    COLLECTION_SLICE_TABLE,
    COLLECTION_SLICE_TREE,
    COLLECTION_SLICE_SEARCH,
    COLLECTION_SLICE_FILTER,
    COLLECTION_SLICE_SORT,
    COLLECTION_SLICE_MULTI_SELECT,
];

pub const FEEDBACK_SLICE_CONFIRMATION: &str = "feedback.confirmation";
pub const FEEDBACK_SLICE_EMPTY: &str = "feedback.empty";
pub const FEEDBACK_SLICE_ERROR: &str = "feedback.error";
pub const FEEDBACK_SLICE_FORM_VALIDATION: &str = "feedback.form_validation";
pub const FEEDBACK_SLICE_TASK_PROGRESS: &str = "feedback.task_progress";

const OPERATION_FEEDBACK_SLICES: [&str; 5] = [
    FEEDBACK_SLICE_CONFIRMATION,
    FEEDBACK_SLICE_EMPTY,
    FEEDBACK_SLICE_ERROR,
    FEEDBACK_SLICE_FORM_VALIDATION,
    FEEDBACK_SLICE_TASK_PROGRESS,
];

#[must_use]
pub fn standard_tool_packages() -> Vec<YichenToolPackage> {
    let mut packages = vec![
        annotation_store_package(),
        component_user_data_package(),
        operation_feedback_package(),
        collection_package(),
        document_io_package(),
        document_reader_package(),
        llm_workbench_package(),
        media_player_package(),
        music_package(),
        spreadsheet_io_package(),
        text_editor_package(),
        timed_text_package(),
        system_file_picker_package(),
        video_package(),
    ];
    for package in &mut packages {
        package
            .tools
            .sort_by(|left, right| left.tool_id.cmp(&right.tool_id));
    }
    packages.sort_by(|left, right| left.package_id.cmp(&right.package_id));
    packages
}

#[must_use]
pub fn standard_component_dependencies() -> Vec<ComponentDependencyAvailability> {
    let mut dependencies = vec![
        standard_dependency(
            ANNOTATION_STORE_PACKAGE_ID,
            ANNOTATION_STORE_VERSION,
            &ANNOTATION_STORE_SLICES,
        ),
        standard_dependency(
            COMPONENT_USER_DATA_PACKAGE_ID,
            COMPONENT_USER_DATA_VERSION,
            &COMPONENT_USER_DATA_SLICES,
        ),
        standard_dependency(
            OPERATION_FEEDBACK_PACKAGE_ID,
            OPERATION_FEEDBACK_VERSION,
            &OPERATION_FEEDBACK_SLICES,
        ),
        standard_dependency(
            COLLECTION_PACKAGE_ID,
            COLLECTION_VERSION,
            &COLLECTION_SLICES,
        ),
        standard_dependency(
            DOCUMENT_IO_PACKAGE_ID,
            DOCUMENT_IO_VERSION,
            &DOCUMENT_IO_SLICES,
        ),
        standard_dependency(
            DOCUMENT_READER_PACKAGE_ID,
            DOCUMENT_READER_VERSION,
            &DOCUMENT_READER_SLICES,
        ),
        standard_dependency(
            LLM_WORKBENCH_PACKAGE_ID,
            LLM_WORKBENCH_VERSION,
            &LLM_WORKBENCH_SLICES,
        ),
        standard_dependency(
            MEDIA_PLAYER_PACKAGE_ID,
            MEDIA_PLAYER_VERSION,
            &MEDIA_PLAYER_SLICES,
        ),
        standard_dependency(MUSIC_PACKAGE_ID, MUSIC_VERSION, &MUSIC_SLICES),
        standard_dependency(
            SPREADSHEET_IO_PACKAGE_ID,
            SPREADSHEET_IO_VERSION,
            &SPREADSHEET_IO_SLICES,
        ),
        standard_dependency(
            TEXT_EDITOR_PACKAGE_ID,
            TEXT_EDITOR_VERSION,
            &TEXT_EDITOR_SLICES,
        ),
        standard_dependency(
            TIMED_TEXT_PACKAGE_ID,
            TIMED_TEXT_VERSION,
            &TIMED_TEXT_SLICES,
        ),
        standard_dependency(
            SYSTEM_FILE_PICKER_PACKAGE_ID,
            SYSTEM_FILE_PICKER_VERSION,
            &SYSTEM_FILE_PICKER_SLICES,
        ),
        standard_dependency(VIDEO_PACKAGE_ID, VIDEO_VERSION, &VIDEO_SLICES),
    ];
    dependencies.sort_by(|left, right| {
        (left.kind, left.dependency_id.as_str()).cmp(&(right.kind, right.dependency_id.as_str()))
    });
    dependencies
}

/// Validate declarations against the original standard definitions, not a
/// platform's bound availability. Absent packages remain inventory issues.
pub fn validate_standard_tool_feature_declarations(
    requirements: &[ComponentToolRequirement],
) -> Result<(), &'static str> {
    let definitions = standard_component_dependencies();
    for requirement in requirements {
        let package_id = canonical_standard_tool_package_id(&requirement.package_id);
        let Some(definition) = definitions
            .iter()
            .find(|definition| definition.dependency_id == package_id)
        else {
            continue;
        };
        if requirement.declared_feature_slices().any(|declared| {
            !definition.feature_slices.iter().any(|known| known == declared)
        }) {
            return Err("standard_tool.feature_slice_unknown");
        }
    }
    Ok(())
}

/// Returns the complete, deterministic and LLM-readable standard tool registry.
///
/// `packages` contains every executable definition, including its schemas and
/// limits. `availability` is the component dependency view and declares the
/// feature slices authors may request from each package.
#[must_use]
pub fn standard_tool_catalog_value() -> Value {
    json!({
        "catalog_version": STANDARD_TOOL_CATALOG_VERSION,
        "packages": standard_tool_packages(),
        "availability": standard_component_dependencies(),
    })
}

pub fn standard_tool_catalog_json() -> Result<String, serde_json::Error> {
    serde_json::to_string_pretty(&standard_tool_catalog_value()).map(|mut catalog| {
        catalog.push('\n');
        catalog
    })
}

fn standard_dependency(
    dependency_id: &str,
    version: &str,
    feature_slices: &[&str],
) -> ComponentDependencyAvailability {
    let mut feature_slices = feature_slices
        .iter()
        .map(|slice| (*slice).to_owned())
        .collect::<Vec<_>>();
    feature_slices.sort();
    ComponentDependencyAvailability {
        kind: ComponentDependencyKind::StandardTool,
        dependency_id: dependency_id.to_owned(),
        version: version.to_owned(),
        enabled: true,
        feature_slices,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CollectionCapability {
    pub view_kind: CollectionViewKind,
    pub search: bool,
    pub filter: bool,
    pub sort: bool,
    pub multi_select: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OperationFeedbackCapability {
    pub confirmation: bool,
    pub empty: bool,
    pub error: bool,
    pub form_validation: bool,
    pub task_progress: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SystemFilePickerCapabilityMode {
    Files,
    Directories,
    FilesAndDirectories,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SystemFilePickerCapability {
    pub mode: SystemFilePickerCapabilityMode,
    pub multiple: bool,
    pub recursive: bool,
    pub enumerate: bool,
    pub read_bytes: bool,
    pub release: bool,
    pub renew: bool,
    pub save_destination: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StandardToolConfigurationErrorKind {
    WrongDependency,
    UnknownFeatureSlice,
    MissingFormatSlice,
    MultipleFormatSlices,
    InvalidConfiguration,
}

pub struct StandardToolConfigurationError {
    kind: StandardToolConfigurationErrorKind,
}

impl StandardToolConfigurationError {
    const fn new(kind: StandardToolConfigurationErrorKind) -> Self {
        Self { kind }
    }

    #[must_use]
    pub const fn kind(&self) -> StandardToolConfigurationErrorKind {
        self.kind
    }
}

impl fmt::Debug for StandardToolConfigurationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StandardToolConfigurationError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for StandardToolConfigurationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "YiChen standard text tool error: {:?}",
            self.kind
        )
    }
}

impl std::error::Error for StandardToolConfigurationError {}

fn identifier_schema() -> Value {
    json!({
        "type": "string",
        "minLength": 1,
        "maxLength": 128,
        "pattern": "^[!-~]{1,128}$"
    })
}

fn annotation_identifier_schema() -> Value {
    json!({
        "type": "string",
        "minLength": 1,
        "maxLength": 128,
        "pattern": "^[A-Za-z0-9._:-]{1,128}$"
    })
}

fn namespace_schema() -> Value {
    json!({
        "type": "string",
        "minLength": 3,
        "maxLength": 128,
        "pattern": "^[a-z0-9_]+(?:\\.[a-z0-9_]+)+$"
    })
}

fn nullable_schema(schema: Value) -> Value {
    json!({"oneOf": [schema, {"type": "null"}]})
}

fn bounded_opaque_schema(reason: &str, max_serialized_bytes: usize) -> Value {
    json!({
        "description": "Opaque JSON owned by the referenced public contract; inspect that contract before constructing this value.",
        "x-yichen-opaque-reason": reason,
        "x-yichen-max-serialized-bytes": max_serialized_bytes
    })
}

fn protocol_version_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["major", "minor"],
        "properties": {
            "major": {"const": CURRENT_PROTOCOL_VERSION.major},
            "minor": {"const": CURRENT_PROTOCOL_VERSION.minor}
        }
    })
}

fn safe_value_schema() -> Value {
    json!({
        "oneOf": [
            {"type": "string", "maxLength": 4096},
            {"type": "integer", "minimum": i64::MIN, "maximum": i64::MAX},
            {"type": "boolean"}
        ]
    })
}

fn collection_view_definition_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["view_id", "kind", "fields", "selectable", "multi_select"],
        "properties": {
            "view_id": namespace_schema(),
            "kind": {"enum": ["list", "table", "tree"]},
            "fields": {
                "type": "array",
                "minItems": 1,
                "maxItems": 64,
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": [
                        "field_id", "label", "value_kind", "sortable", "filterable", "primary"
                    ],
                    "properties": {
                        "field_id": namespace_schema(),
                        "label": {"type": "string", "minLength": 1, "maxLength": 128, "pattern": "\\S"},
                        "value_kind": {"enum": ["text", "integer", "boolean"]},
                        "sortable": {"type": "boolean"},
                        "filterable": {"type": "boolean"},
                        "primary": {"type": "boolean"}
                    }
                }
            },
            "selectable": {"type": "boolean"},
            "multi_select": {"type": "boolean"}
        }
    })
}

fn collection_query_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["page", "search", "filters", "sorts", "parent_id"],
        "properties": {
            "page": {
                "type": "object",
                "additionalProperties": false,
                "required": ["cursor", "limit"],
                "properties": {
                    "cursor": nullable_schema(json!({
                        "type": "string", "minLength": 1, "maxLength": 512, "pattern": "^[ -~]+$"
                    })),
                    "limit": {"type": "integer", "minimum": 1, "maximum": COLLECTION_QUERY_MAX_PAGE_SIZE}
                }
            },
            "search": nullable_schema(json!({
                "type": "string", "minLength": 1, "maxLength": 256, "pattern": "\\S"
            })),
            "filters": {
                "type": "array",
                "maxItems": 32,
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["field_id", "operator", "values"],
                    "properties": {
                        "field_id": namespace_schema(),
                        "operator": {"enum": ["equals", "contains", "one_of", "greater_or_equal", "less_or_equal"]},
                        "values": {
                            "type": "array",
                            "minItems": 1,
                            "maxItems": 32,
                            "items": safe_value_schema()
                        }
                    }
                }
            },
            "sorts": {
                "type": "array",
                "maxItems": 3,
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["field_id", "direction"],
                    "properties": {
                        "field_id": namespace_schema(),
                        "direction": {"enum": ["ascending", "descending"]}
                    }
                }
            },
            "parent_id": nullable_schema(identifier_schema())
        }
    })
}

fn collection_query_result_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["query_id", "view_id", "parent_id", "revision", "page"],
        "properties": {
            "query_id": identifier_schema(),
            "view_id": namespace_schema(),
            "parent_id": nullable_schema(identifier_schema()),
            "revision": {"type": "integer", "minimum": 1, "maximum": u64::MAX},
            "page": {
                "type": "object",
                "additionalProperties": false,
                "required": ["protocol_version", "items", "next_cursor"],
                "properties": {
                    "protocol_version": protocol_version_schema(),
                    "items": {
                        "type": "array",
                        "maxItems": COLLECTION_QUERY_MAX_PAGE_SIZE,
                        "items": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["item_id", "parent_id", "has_children", "cells"],
                            "properties": {
                                "item_id": identifier_schema(),
                                "parent_id": nullable_schema(identifier_schema()),
                                "has_children": {"type": "boolean"},
                                "cells": {
                                    "type": "array",
                                    "maxItems": 64,
                                    "items": {
                                        "type": "object",
                                        "additionalProperties": false,
                                        "required": ["field_id", "value"],
                                        "properties": {
                                            "field_id": namespace_schema(),
                                            "value": nullable_schema(safe_value_schema())
                                        }
                                    }
                                }
                            }
                        }
                    },
                    "next_cursor": nullable_schema(json!({
                        "type": "string", "minLength": 1, "maxLength": 512, "pattern": "^[ -~]+$"
                    }))
                }
            }
        }
    })
}

fn confirmation_binding_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["plan_id", "plan_version", "target_type", "target_id", "expected_revision"],
        "properties": {
            "plan_id": identifier_schema(),
            "plan_version": {"type": "integer", "minimum": 1, "maximum": u16::MAX},
            "target_type": namespace_schema(),
            "target_id": identifier_schema(),
            "expected_revision": nullable_schema(json!({
                "type": "integer", "minimum": 0, "maximum": u64::MAX
            }))
        }
    })
}

fn safe_summary_schema() -> Value {
    json!({
        "type": "object",
        "maxProperties": 16,
        "propertyNames": {
            "type": "string",
            "minLength": 1,
            "maxLength": 64,
            "pattern": "^[a-z0-9_]+$",
            "not": {"enum": [
                "absolute_path", "body", "content", "draft", "file_path", "passphrase",
                "password", "private_key", "raw", "secret", "text", "token"
            ]}
        },
        "patternProperties": {
            "^[a-z0-9_]+$": {
                "oneOf": [
                    {"type": "string", "maxLength": 256},
                    {"type": "integer", "minimum": i64::MIN, "maximum": i64::MAX},
                    {"type": "boolean"}
                ]
            }
        },
        "additionalProperties": false
    })
}

fn field_error_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["path", "code", "message_key"],
        "properties": {
            "path": {"type": "string", "minLength": 1, "maxLength": 512},
            "code": namespace_schema(),
            "message_key": namespace_schema()
        }
    })
}

fn error_envelope_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["code", "category", "message_key", "retryability", "severity", "trace_id"],
        "properties": {
            "code": namespace_schema(),
            "category": {"enum": [
                "validation", "authentication", "authorization", "not_found", "conflict",
                "rate_limited", "temporarily_unavailable", "dependency_unavailable", "integrity", "internal"
            ]},
            "message_key": namespace_schema(),
            "safe_params": safe_summary_schema(),
            "retryability": {"enum": ["never", "manual", "automatic", "after_condition"]},
            "severity": {"enum": ["info", "warning", "error", "fatal"]},
            "trace_id": {"type": "string", "pattern": "^[0-9a-f]{32}$"},
            "field_errors": {"type": "array", "maxItems": 16, "items": field_error_schema()},
            "current_revision": nullable_schema(json!({
                "type": "integer", "minimum": 0, "maximum": u64::MAX
            })),
            "conflict_summary": safe_summary_schema(),
            "suggested_actions": {
                "type": "array",
                "maxItems": 8,
                "items": namespace_schema()
            },
            "cause_code": nullable_schema(identifier_schema())
        }
    })
}

fn task_envelope_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["protocol_version", "trace", "task_id", "task", "state"],
        "properties": {
            "protocol_version": protocol_version_schema(),
            "trace": {
                "type": "object",
                "additionalProperties": false,
                "required": ["trace_id", "span_id"],
                "properties": {
                    "trace_id": {"type": "string", "pattern": "^[0-9a-f]{32}$"},
                    "span_id": {"type": "string", "pattern": "^[0-9a-f]{16}$"},
                    "parent_span_id": nullable_schema(json!({
                        "type": "string", "pattern": "^[0-9a-f]{16}$"
                    }))
                }
            },
            "task_id": identifier_schema(),
            "task": namespace_schema(),
            "state": {"enum": [
                "queued", "running", "paused", "succeeded", "failed", "cancelled", "interrupted"
            ]},
            "progress": nullable_schema(json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["completed_units"],
                "properties": {
                    "completed_units": {"type": "integer", "minimum": 0, "maximum": u64::MAX},
                    "total_units": nullable_schema(json!({
                        "type": "integer", "minimum": 0, "maximum": u64::MAX
                    })),
                    "message_key": nullable_schema(namespace_schema())
                }
            })),
            "result": bounded_opaque_schema(
                "TaskEnvelope<unknown> deliberately keeps the terminal result generic; the feedback renderer never reads it.",
                YICHEN_TOOL_RESULT_MAX_BYTES as usize,
            ),
            "error": nullable_schema(error_envelope_schema())
        }
    })
}

fn document_warning_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["code", "message"],
        "properties": {
            "code": {"enum": [
                "encoding_fallback", "format_mismatch", "legacy_text_recovery",
                "sanitized_content", "unsupported_feature"
            ]},
            "message": {"type": "string", "minLength": 1, "maxLength": 2048}
        }
    })
}

fn safe_rich_document_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["contractVersion", "html", "text", "sourceFormat", "fidelity", "warnings"],
        "properties": {
            "contractVersion": {"const": 1},
            "html": {"type": "string", "maxLength": TEXT_EDITOR_MAX_CONTENT_BYTES},
            "text": {"type": "string", "maxLength": TEXT_EDITOR_MAX_CONTENT_BYTES},
            "sourceText": {"type": "string", "maxLength": TEXT_EDITOR_MAX_CONTENT_BYTES},
            "sourceFormat": {"enum": [
                "plain_text", "html", "markdown", "docx", "wps_ooxml", "legacy_doc", "legacy_wps"
            ]},
            "fidelity": {"enum": [
                "exact_text", "sanitized_structure", "basic_structure", "plain_text_recovery"
            ]},
            "warnings": {"type": "array", "maxItems": 32, "items": document_warning_schema()}
        }
    })
}

#[must_use]
pub fn text_editor_package() -> YichenToolPackage {
    let configuration_schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": [
            "contract_version", "editor_id", "format", "read_only",
            "enabled_features", "max_content_bytes"
        ],
        "properties": {
            "contract_version": {"const": TEXT_EDITOR_CONTRACT_VERSION},
            "editor_id": {"type": "string", "minLength": 1, "maxLength": 128},
            "format": {"enum": ["plain_text", "markdown", "rich_text"]},
            "read_only": {"type": "boolean"},
            "enabled_features": {
                "type": "array",
                "uniqueItems": true,
                "items": {"enum": [
                    "selection", "undo_redo", "markdown_formatting", "rich_text_formatting",
                    "inline_code", "link", "list", "code_block", "table",
                    "media_image", "media_gif", "media_audio", "media_video"
                ]}
            },
            "max_content_bytes": {"type": "integer", "minimum": 1, "maximum": 33554432}
        }
    });
    let submission_schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["contract_version", "editor_id", "write_precondition", "content"],
        "properties": {
            "contract_version": {"const": TEXT_EDITOR_CONTRACT_VERSION},
            "editor_id": {"type": "string", "minLength": 1, "maxLength": 128},
            "write_precondition": {
                "type": "object",
                "additionalProperties": false,
                "required": ["target_type", "target_id", "expected_revision"],
                "properties": {
                    "target_type": {"type": "string", "minLength": 3, "maxLength": 128},
                    "target_id": {"type": "string", "minLength": 1, "maxLength": 128},
                    "expected_revision": {"type": "integer", "minimum": 0}
                }
            },
            "content": {
                "type": "object",
                "additionalProperties": false,
                "required": ["format", "text", "rich_document"],
                "properties": {
                    "format": {"enum": ["plain_text", "markdown", "rich_text"]},
                    "text": {"type": "string", "maxLength": TEXT_EDITOR_MAX_CONTENT_BYTES},
                    "rich_document": nullable_schema(bounded_opaque_schema(
                        "TextEditorContent.rich_document is the bounded Lexical editor state from the public text-editor contract; its recursive node vocabulary is editor-owned.",
                        TEXT_EDITOR_MAX_CONTENT_BYTES as usize,
                    ))
                }
            }
        }
    });
    YichenToolPackage {
        package_id: TEXT_EDITOR_PACKAGE_ID.to_owned(),
        version: TEXT_EDITOR_VERSION.to_owned(),
        display_name: "Text editor".to_owned(),
        summary: "Independent text composition capability with headless plain-text state and an optional standard renderer for rich formatting, structured blocks, and media.".to_owned(),
        manual_ref: "manual.text_editor".to_owned(),
        provider_module: "module.standard_tools".to_owned(),
        tools: vec![YichenToolDefinition {
            tool_id: TEXT_EDITOR_TOOL_ID.to_owned(),
            package_id: TEXT_EDITOR_PACKAGE_ID.to_owned(),
            version: TEXT_EDITOR_VERSION.to_owned(),
            display_name: "Compose text".to_owned(),
            summary: "Create a revision-bound standard text submission.".to_owned(),
            input_schema: configuration_schema,
            output_schema: submission_schema,
            execution_mode: YichenToolExecutionMode::FrontendOnly,
            side_effect: YichenToolSideEffect::None,
            risk: ConfirmationRisk::Routine,
            confirmation_policy: YichenToolConfirmationPolicy::NotRequired,
            workspace_scopes: vec![
                YichenToolWorkspaceScope::Personal,
                YichenToolWorkspaceScope::Server,
            ],
            identity_kinds: vec![
                YichenToolIdentityKind::FormalDevice,
                YichenToolIdentityKind::Temporary,
            ],
            required_permissions: Vec::new(),
            execution_limits: None,
            manual_ref: "manual.text_editor_compose".to_owned(),
            provider_module: "module.standard_tools".to_owned(),
        }],
    }
}

#[must_use]
pub fn document_io_package() -> YichenToolPackage {
    let input_schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["operation", "format_id", "document"],
        "properties": {
            "operation": {"enum": ["import", "export"]},
            "format_id": {"type": "string", "minLength": 3, "maxLength": 192},
            "document": safe_rich_document_schema(),
            "source_name": {"type": ["string", "null"], "maxLength": 256}
        }
    });
    let output_schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["status", "format_id", "document", "warnings"],
        "properties": {
            "status": {"enum": ["converted", "unsupported", "failed"]},
            "format_id": {"type": "string", "minLength": 3, "maxLength": 192},
            "document": nullable_schema(safe_rich_document_schema()),
            "warnings": {"type": "array", "maxItems": 32, "items": document_warning_schema()}
        }
    });
    YichenToolPackage {
        package_id: DOCUMENT_IO_PACKAGE_ID.to_owned(),
        version: DOCUMENT_IO_VERSION.to_owned(),
        display_name: "Document import and export".to_owned(),
        summary: "Independent conversion between safe rich documents and declared file formats."
            .to_owned(),
        manual_ref: "manual.document_io".to_owned(),
        provider_module: "module.standard_tools".to_owned(),
        tools: vec![YichenToolDefinition {
            tool_id: DOCUMENT_IO_TOOL_ID.to_owned(),
            package_id: DOCUMENT_IO_PACKAGE_ID.to_owned(),
            version: DOCUMENT_IO_VERSION.to_owned(),
            display_name: "Convert document".to_owned(),
            summary: "Import or export one document without invoking another registered tool."
                .to_owned(),
            input_schema,
            output_schema,
            execution_mode: YichenToolExecutionMode::FrontendOnly,
            side_effect: YichenToolSideEffect::None,
            risk: ConfirmationRisk::Routine,
            confirmation_policy: YichenToolConfirmationPolicy::NotRequired,
            workspace_scopes: vec![YichenToolWorkspaceScope::Personal],
            identity_kinds: vec![YichenToolIdentityKind::FormalDevice],
            required_permissions: Vec::new(),
            execution_limits: None,
            manual_ref: "manual.document_io_convert".to_owned(),
            provider_module: "module.standard_tools".to_owned(),
        }],
    }
}

#[must_use]
pub fn document_reader_package() -> YichenToolPackage {
    let source_bytes = json!({
        "type": "array",
        "minItems": 1,
        "maxItems": DOCUMENT_READER_MAX_SOURCE_BYTES,
        "items": {"type": "integer", "minimum": 0, "maximum": 255}
    });
    let anchor = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["version", "kind", "index"],
        "properties": {
            "version": {"const": 1},
            "kind": {"enum": ["page", "section", "offset"]},
            "index": {"type": "integer", "minimum": 0, "maximum": u32::MAX}
        }
    });
    let input_schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["operation"],
        "properties": {
            "operation": {"enum": ["open", "read", "search", "close"]},
            "source_name": {
                "type": "string",
                "minLength": 1,
                "maxLength": 256,
                "pattern": r#"^[^<>:"/\\|?*\u0000-\u001f\u007f-\u009f]{1,256}$"#
            },
            "mime_type": {"type": ["string", "null"], "maxLength": 128},
            "source_bytes": source_bytes,
            "session_id": identifier_schema(),
            "anchor": anchor,
            "query": {"type": "string", "minLength": 1, "maxLength": 128, "pattern": "\\S"},
            "limit": {"type": "integer", "minimum": 1, "maximum": DOCUMENT_READER_MAX_SEARCH_RESULTS}
        },
        "oneOf": [
            {
                "required": ["operation", "source_name", "mime_type", "source_bytes"],
                "properties": {
                    "operation": {"const": "open"}
                }
            },
            {
                "required": ["operation", "session_id", "anchor"],
                "properties": {
                    "operation": {"const": "read"}
                }
            },
            {
                "required": ["operation", "session_id", "query", "limit"],
                "properties": {
                    "operation": {"const": "search"}
                }
            },
            {
                "required": ["operation", "session_id"],
                "properties": {
                    "operation": {"const": "close"},
                }
            }
        ]
    });
    let output_schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["status", "session_id", "result"],
        "properties": {
            "status": {"enum": ["opened", "read", "searched", "closed", "failed"]},
            "session_id": nullable_schema(identifier_schema()),
            "result": nullable_schema(bounded_opaque_schema(
                "Versioned reader render/search result owned by the yichen.document_reader frontend contract.",
                YICHEN_TOOL_RESULT_MAX_BYTES as usize,
            ))
        }
    });
    YichenToolPackage {
        package_id: DOCUMENT_READER_PACKAGE_ID.to_owned(),
        version: DOCUMENT_READER_VERSION.to_owned(),
        display_name: "Document reader".to_owned(),
        summary: "Bounded read-only sessions for text, Office documents, PDF, DRM-free ebooks, images, and supported archives, with explicit fidelity and warning metadata."
            .to_owned(),
        manual_ref: "manual.document_reader".to_owned(),
        provider_module: "module.standard_tools".to_owned(),
        tools: vec![YichenToolDefinition {
            tool_id: DOCUMENT_READER_TOOL_ID.to_owned(),
            package_id: DOCUMENT_READER_PACKAGE_ID.to_owned(),
            version: DOCUMENT_READER_VERSION.to_owned(),
            display_name: "Read a document".to_owned(),
            summary: "Open, read, search, and close one bounded reader session without invoking another registered tool."
                .to_owned(),
            input_schema,
            output_schema,
            execution_mode: YichenToolExecutionMode::FrontendOnly,
            side_effect: YichenToolSideEffect::None,
            risk: ConfirmationRisk::Routine,
            confirmation_policy: YichenToolConfirmationPolicy::NotRequired,
            workspace_scopes: vec![YichenToolWorkspaceScope::Personal],
            identity_kinds: vec![YichenToolIdentityKind::FormalDevice],
            required_permissions: Vec::new(),
            execution_limits: None,
            manual_ref: "manual.document_reader_session".to_owned(),
            provider_module: "module.standard_tools".to_owned(),
        }],
    }
}

#[must_use]
pub fn timed_text_package() -> YichenToolPackage {
    let input_schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["source_name", "format", "bytes"],
        "properties": {
            "source_name": {"type": "string", "minLength": 1, "maxLength": 256, "pattern": "\\S"},
            "format": {"type": ["string", "null"], "enum": ["lrc", "srt", "vtt", "ass", "ssa", "bilibili_xml", "dplayer_json", null]},
            "bytes": {
                "type": "array",
                "minItems": 1,
                "maxItems": TIMED_TEXT_MAX_SOURCE_BYTES,
                "items": {"type": "integer", "minimum": 0, "maximum": 255}
            }
        }
    });
    let output_schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["format", "cues", "metadata"],
        "properties": {
            "format": {"enum": ["lrc", "srt", "vtt", "ass", "ssa", "bilibili_xml", "dplayer_json"]},
            "cues": {
                "type": "array",
                "maxItems": TIMED_TEXT_MAX_CUES,
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["id", "start_ms", "end_ms", "text"],
                    "properties": {
                        "id": identifier_schema(),
                        "start_ms": {"type": "integer", "minimum": 0, "maximum": 604800000},
                        "end_ms": {"type": ["integer", "null"], "minimum": 0, "maximum": 604800000},
                        "text": {"type": "string", "maxLength": 2048},
                        "mode": {"enum": ["scroll", "top", "bottom", "subtitle"]},
                        "color": {"type": ["string", "null"], "pattern": "^#[0-9A-Fa-f]{6}$"},
                        "size_percent": {"type": "number"}
                    }
                }
            },
            "metadata": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "al": {"type": "string", "maxLength": 256},
                    "ar": {"type": "string", "maxLength": 256},
                    "au": {"type": "string", "maxLength": 256},
                    "by": {"type": "string", "maxLength": 256},
                    "re": {"type": "string", "maxLength": 256},
                    "ti": {"type": "string", "maxLength": 256},
                    "ve": {"type": "string", "maxLength": 256}
                }
            }
        }
    });
    YichenToolPackage {
        package_id: TIMED_TEXT_PACKAGE_ID.to_owned(),
        version: TIMED_TEXT_VERSION.to_owned(),
        display_name: "Timed text parser".to_owned(),
        summary: "Parse bounded LRC, SRT, WebVTT, ASS, SSA, Bilibili XML, and DPlayer JSON into stable plain-text cues."
            .to_owned(),
        manual_ref: "manual.timed_text".to_owned(),
        provider_module: "module.standard_tools".to_owned(),
        tools: vec![YichenToolDefinition {
            tool_id: TIMED_TEXT_TOOL_ID.to_owned(),
            package_id: TIMED_TEXT_PACKAGE_ID.to_owned(),
            version: TIMED_TEXT_VERSION.to_owned(),
            display_name: "Parse timed text".to_owned(),
            summary: "Parse one bounded timed-text file without executing markup or another registered tool."
                .to_owned(),
            input_schema,
            output_schema,
            execution_mode: YichenToolExecutionMode::FrontendOnly,
            side_effect: YichenToolSideEffect::None,
            risk: ConfirmationRisk::Routine,
            confirmation_policy: YichenToolConfirmationPolicy::NotRequired,
            workspace_scopes: vec![YichenToolWorkspaceScope::Personal],
            identity_kinds: vec![YichenToolIdentityKind::FormalDevice],
            required_permissions: Vec::new(),
            execution_limits: None,
            manual_ref: "manual.timed_text_parse".to_owned(),
            provider_module: "module.standard_tools".to_owned(),
        }],
    }
}

#[must_use]
pub fn component_user_data_package() -> YichenToolPackage {
    let scope_properties = json!({
        "component_id": namespace_schema(),
        "instance_id": identifier_schema()
    });
    let path_schema = json!({
        "type": "string",
        "maxLength": 1024,
        "pattern": "^[A-Za-z0-9._/-]*$"
    });
    let path_input = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["component_id", "instance_id", "relative_path"],
        "properties": {
            "component_id": scope_properties["component_id"].clone(),
            "instance_id": scope_properties["instance_id"].clone(),
            "relative_path": path_schema.clone()
        }
    });
    let write_input = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["component_id", "instance_id", "relative_path", "bytes"],
        "properties": {
            "component_id": scope_properties["component_id"].clone(),
            "instance_id": scope_properties["instance_id"].clone(),
            "relative_path": path_schema,
            "bytes": {
                "type": "array",
                "maxItems": 245_760,
                "items": {"type": "integer", "minimum": 0, "maximum": 255}
            }
        }
    });
    let list_output = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["entries"],
        "properties": {
            "entries": {
                "type": "array",
                "maxItems": 4096,
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["name", "kind", "size_bytes"],
                    "properties": {
                        "name": {"type": "string", "minLength": 1, "maxLength": 128},
                        "kind": {"enum": ["file", "directory"]},
                        "size_bytes": {"type": ["integer", "null"], "minimum": 0, "maximum": 245_760}
                    }
                }
            }
        }
    });
    let read_output = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["bytes"],
        "properties": {
            "bytes": {
                "oneOf": [
                    {"type": "null"},
                    {
                        "type": "array",
                        "maxItems": 245_760,
                        "items": {"type": "integer", "minimum": 0, "maximum": 255}
                    }
                ]
            }
        }
    });
    let mutation_output = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["applied"],
        "properties": {
            "applied": {"const": true}
        }
    });
    let definition = |tool_id: &str,
                      display_name: &str,
                      summary: &str,
                      input_schema: Value,
                      output_schema: Value,
                      side_effect: YichenToolSideEffect,
                      permission: &str| YichenToolDefinition {
        tool_id: tool_id.to_owned(),
        package_id: COMPONENT_USER_DATA_PACKAGE_ID.to_owned(),
        version: COMPONENT_USER_DATA_VERSION.to_owned(),
        display_name: display_name.to_owned(),
        summary: summary.to_owned(),
        input_schema,
        output_schema,
        execution_mode: YichenToolExecutionMode::Immediate,
        side_effect,
        risk: match side_effect {
            YichenToolSideEffect::None | YichenToolSideEffect::Read => ConfirmationRisk::Routine,
            _ => ConfirmationRisk::Consequential,
        },
        confirmation_policy: YichenToolConfirmationPolicy::NotRequired,
        workspace_scopes: vec![YichenToolWorkspaceScope::Personal],
        identity_kinds: vec![YichenToolIdentityKind::FormalDevice],
        required_permissions: vec![permission.to_owned()],
        execution_limits: Some(YichenToolExecutionLimits {
            timeout_ms: 10_000,
            max_result_bytes: YICHEN_TOOL_RESULT_MAX_BYTES,
            max_concurrency: 8,
        }),
        manual_ref: format!("manual.{tool_id}"),
        provider_module: "module.standard_tools".to_owned(),
    };
    YichenToolPackage {
        package_id: COMPONENT_USER_DATA_PACKAGE_ID.to_owned(),
        version: COMPONENT_USER_DATA_VERSION.to_owned(),
        display_name: "Component user data".to_owned(),
        summary: "Authenticated person-and-component scoped files with bounded reads and atomic replacement."
            .to_owned(),
        manual_ref: "manual.component_user_data".to_owned(),
        provider_module: "module.standard_tools".to_owned(),
        tools: vec![
            definition(
                COMPONENT_USER_DATA_ATOMIC_REPLACE_TOOL_ID,
                "Replace component data",
                "Atomically replace one bounded file in the authenticated component namespace.",
                write_input,
                mutation_output.clone(),
                YichenToolSideEffect::FileMutation,
                "component.user_data.write",
            ),
            definition(
                COMPONENT_USER_DATA_DELETE_TOOL_ID,
                "Delete component data",
                "Delete one file or subtree in the authenticated component namespace.",
                path_input.clone(),
                mutation_output,
                YichenToolSideEffect::FileMutation,
                "component.user_data.write",
            ),
            definition(
                COMPONENT_USER_DATA_LIST_TOOL_ID,
                "List component data",
                "List one bounded directory in the authenticated component namespace.",
                path_input.clone(),
                list_output,
                YichenToolSideEffect::Read,
                "component.user_data.read",
            ),
            definition(
                COMPONENT_USER_DATA_READ_TOOL_ID,
                "Read component data",
                "Read one bounded file in the authenticated component namespace.",
                path_input,
                read_output,
                YichenToolSideEffect::Read,
                "component.user_data.read",
            ),
        ],
    }
}

#[must_use]
pub fn llm_workbench_package() -> YichenToolPackage {
    let provider_module = "module.standard_tools";
    let mut tools = llm_workbench_task_tool_definitions(provider_module, true);
    tools.sort_by(|left, right| left.tool_id.cmp(&right.tool_id));
    YichenToolPackage {
        package_id: LLM_WORKBENCH_PACKAGE_ID.to_owned(),
        version: LLM_WORKBENCH_VERSION.to_owned(),
        display_name: "LLM workbench".to_owned(),
        summary: "V2 Task lifecycle for autonomous Workbench jobs; routing, model selection, tools, and resource release stay inside the Workbench.".to_owned(),
        manual_ref: "manual.llm_workbench".to_owned(),
        provider_module: provider_module.to_owned(),
        tools,
    }
}

/// Builds the public component-facing Task facade. The host injects the
/// schema version, operation, task-port reference, and authenticated caller
/// identity; none of those controls are part of a component's business input.
#[must_use]
pub fn llm_workbench_task_tool_definitions(
    provider_module: &str,
    require_component_permissions: bool,
) -> Vec<YichenToolDefinition> {
    let acceptance_contract = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["summary", "criteria"],
        "properties": {
            "summary": {"type": "string", "minLength": 1, "maxLength": 8192},
            "criteria": {
                "type": "array", "minItems": 1, "maxItems": 256,
                "items": {"type": "string", "minLength": 1, "maxLength": 8192}
            },
            "forbidden_outcomes": {
                "type": "array", "maxItems": 256,
                "items": {"type": "string", "minLength": 1, "maxLength": 8192}
            },
            "output_schema_ref": nullable_schema(identifier_schema())
        },
        "x-yichen-contract": "AcceptanceContract"
    });
    let asset_handle = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["handle_id", "kind", "mime_type", "display_name", "size_bytes", "sha256", "expires_at_unix_ms"],
        "properties": {
            "handle_id": identifier_schema(),
            "kind": {"enum": ["image", "audio", "video", "file"]},
            "mime_type": {"type": "string", "minLength": 3, "maxLength": 160},
            "display_name": {"type": "string", "minLength": 1, "maxLength": 260},
            "size_bytes": {"type": "integer", "minimum": 0, "maximum": JSON_SAFE_INTEGER_MAX},
            "sha256": {"type": "string", "pattern": "^[0-9a-f]{64}$"},
            "expires_at_unix_ms": {"type": "integer", "minimum": 0, "maximum": JSON_SAFE_INTEGER_MAX}
        },
        "x-yichen-contract": "LlmToolboxAssetHandle"
    });
    let asset_binding = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["asset_id", "handle"],
        "properties": {"asset_id": identifier_schema(), "handle": asset_handle},
        "x-yichen-contract": "ComponentWorkbenchAssetBinding"
    });
    let task_submit = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["caller_idempotency_key", "goal", "acceptance_contract"],
        "properties": {
            "caller_idempotency_key": {"type": "string", "minLength": 1, "maxLength": 200},
            "external_task_ref": nullable_schema(identifier_schema()),
            "goal": {"type": "string", "minLength": 1, "maxLength": 65536},
            "acceptance_contract": acceptance_contract,
            "context": bounded_opaque_schema("ComponentWorkbenchTaskSubmitRequest.context", 262144),
            "asset_bindings": {"type": "array", "maxItems": 256, "items": asset_binding},
            "business_input": bounded_opaque_schema("ComponentWorkbenchTaskSubmitRequest.business_input", 262144)
        },
        "x-yichen-contract": "ComponentWorkbenchTaskSubmitRequest",
        "x-yichen-max-serialized-bytes": 262144
    });
    let task_reference = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["execution_ref"],
        "properties": {"execution_ref": {"type": "string", "pattern": "^task:[0-9a-f]{64}$"}},
        "x-yichen-contract": "ComponentWorkbenchTaskGetRequest"
    });
    let task_list = json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "lifecycle_states": {"type": "array", "maxItems": 6, "items": {"enum": ["queued", "active", "waiting_for_beichen", "cancelling", "finalizing", "terminal"]}},
            "terminal_dispositions": {"type": "array", "maxItems": 4, "items": {"enum": ["completed", "failed", "blocked", "cancelled"]}},
            "limit": {"type": "integer", "minimum": 1, "maximum": 200},
            "cursor": nullable_schema(json!({"type": "string", "pattern": "^cursor:[0-9a-f]{64}:[0-9a-f]{64}$"}))
        },
        "x-yichen-contract": "ComponentWorkbenchTaskListFilters"
    });
    let task_cancel = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["caller_idempotency_key", "execution_ref", "reason"],
        "properties": {
            "caller_idempotency_key": {"type": "string", "minLength": 1, "maxLength": 200},
            "execution_ref": {"type": "string", "pattern": "^task:[0-9a-f]{64}$"},
            "reason": {"type": "string", "minLength": 1, "maxLength": 2048}
        },
        "x-yichen-contract": "ComponentWorkbenchTaskCancelRequest"
    });
    let report_pull = json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "limit": {"type": "integer", "minimum": 1, "maximum": 50},
            "execution_ref": {"type": "string", "pattern": "^task:[0-9a-f]{64}$"}
        },
        "x-yichen-contract": "ComponentWorkbenchTerminalReportPullRequest"
    });
    let report_ack = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["caller_idempotency_key", "report_ref", "disposition"],
        "properties": {
            "caller_idempotency_key": {"type": "string", "minLength": 1, "maxLength": 200},
            "report_ref": {"type": "string", "pattern": "^terminal-report:[0-9a-f]{64}$"},
            "disposition": {"enum": ["accepted", "dropped"]},
            "reason": nullable_schema(json!({"type": "string", "maxLength": 4096}))
        },
        "x-yichen-contract": "ComponentWorkbenchTerminalReportAckRequest"
    });
    let output = |contract: &str| {
        json!({
            "type": "object",
            "x-yichen-contract": contract,
            "x-yichen-opaque-reason": "The V2 response is defined by the standard Task port contract.",
            "x-yichen-max-serialized-bytes": YICHEN_TOOL_RESULT_MAX_BYTES
        })
    };
    let definition = |tool_id: &str,
                      display_name: &str,
                      summary: &str,
                      input_schema: Value,
                      output_schema: Value,
                      side_effect: YichenToolSideEffect,
                      permission: &str| YichenToolDefinition {
        tool_id: tool_id.to_owned(),
        package_id: LLM_WORKBENCH_PACKAGE_ID.to_owned(),
        version: LLM_WORKBENCH_VERSION.to_owned(),
        display_name: display_name.to_owned(),
        summary: summary.to_owned(),
        input_schema,
        output_schema,
        execution_mode: YichenToolExecutionMode::Immediate,
        side_effect,
        risk: if side_effect == YichenToolSideEffect::Read {
            ConfirmationRisk::Routine
        } else {
            ConfirmationRisk::Consequential
        },
        confirmation_policy: YichenToolConfirmationPolicy::NotRequired,
        workspace_scopes: vec![YichenToolWorkspaceScope::Personal],
        identity_kinds: vec![YichenToolIdentityKind::FormalDevice],
        required_permissions: require_component_permissions
            .then(|| permission.to_owned())
            .into_iter()
            .collect(),
        execution_limits: Some(YichenToolExecutionLimits {
            timeout_ms: 120_000,
            max_result_bytes: YICHEN_TOOL_RESULT_MAX_BYTES,
            max_concurrency: 5,
        }),
        manual_ref: format!("manual.{tool_id}"),
        provider_module: provider_module.to_owned(),
    };
    vec![
        definition(
            LLM_WORKBENCH_TASK_SUBMIT_TOOL_ID,
            "Submit Workbench Task",
            "Submit one complete autonomous task; the host supplies the Task port and Workbench owns its lifecycle.",
            task_submit,
            output("StandardTaskSubmitResponse"),
            YichenToolSideEffect::External,
            "component.llm.task.submit",
        ),
        definition(
            LLM_WORKBENCH_TASK_GET_TOOL_ID,
            "Get Workbench Task",
            "Read one Task projection in the authenticated component scope.",
            task_reference.clone(),
            output("StandardTaskGetResponse"),
            YichenToolSideEffect::Read,
            "component.llm.task.get",
        ),
        definition(
            LLM_WORKBENCH_TASK_LIST_TOOL_ID,
            "List Workbench Tasks",
            "List visible active and terminal Tasks in the authenticated component scope.",
            task_list,
            output("StandardTaskListResponse"),
            YichenToolSideEffect::Read,
            "component.llm.task.list",
        ),
        definition(
            LLM_WORKBENCH_TASK_CANCEL_TOOL_ID,
            "Cancel Workbench Task",
            "Request cooperative cancellation of one Workbench Task.",
            task_cancel,
            output("StandardTaskCancelResponse"),
            YichenToolSideEffect::External,
            "component.llm.task.cancel",
        ),
        definition(
            LLM_WORKBENCH_TASK_TERMINAL_REPORT_PULL_TOOL_ID,
            "Pull Workbench Terminal Reports",
            "Read durable terminal reports waiting for this component.",
            report_pull,
            output("StandardTaskTerminalReportPullResponse"),
            YichenToolSideEffect::Read,
            "component.llm.task.terminal_report.pull",
        ),
        definition(
            LLM_WORKBENCH_TASK_TERMINAL_REPORT_ACK_TOOL_ID,
            "Acknowledge Workbench Terminal Report",
            "Acknowledge a durable terminal report after the component has persisted its business result.",
            report_ack,
            output("StandardTaskTerminalReportAckResponse"),
            YichenToolSideEffect::External,
            "component.llm.task.terminal_report.ack",
        ),
    ]
}

/// Builds the canonical atomic Workbench port definitions. Caller ownership is
/// host-bound and therefore never appears in these public request schemas.
#[must_use]
pub fn llm_workbench_atomic_tool_definitions(
    provider_module: &str,
    require_component_permissions: bool,
) -> Vec<YichenToolDefinition> {
    let operation_schema = json!({
        "type": "string",
        "enum": [
            "chat", "embedding", "rerank", "image_generation",
            "video_generation", "speech_to_text", "text_to_speech"
        ]
    });
    let route_schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["channel_id", "model_id", "definition_fingerprint"],
        "properties": {
            "channel_id": identifier_schema(),
            "model_id": identifier_schema(),
            "definition_fingerprint": {"type": "string", "pattern": "^[0-9a-f]{64}$"}
        }
    });
    let job_input = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["job_id", "step_id"],
        "properties": {
            "job_id": identifier_schema(),
            "step_id": identifier_schema()
        },
        "x-yichen-contract": "LlmToolboxJobRef",
        "x-yichen-max-serialized-bytes": 1_024
    });
    let route_input = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["operation"],
        "properties": {
            "channel_id": nullable_schema(identifier_schema()),
            "model_id": nullable_schema(identifier_schema()),
            "definition_fingerprint": nullable_schema(json!({
                "type": "string", "pattern": "^[0-9a-f]{64}$"
            })),
            "operation": operation_schema.clone(),
            "required_capabilities": {
                "type": "array",
                "maxItems": 16,
                "items": {"type": "string", "minLength": 1, "maxLength": 64}
            }
        },
        "x-yichen-contract": "LlmToolboxRouteRequest",
        "x-yichen-max-serialized-bytes": 16_384
    });
    let catalog_input = json!({
        "type": "object",
        "additionalProperties": false,
        "maxProperties": 0,
        "properties": {
            "_empty": {"not": {}}
        },
        "x-yichen-contract": "LlmToolboxRouteCatalogRequest",
        "x-yichen-max-serialized-bytes": 1_024
    });
    let request_input = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["job_id", "step_id", "operation", "input", "parameters"],
        "properties": {
            "job_id": identifier_schema(),
            "step_id": identifier_schema(),
            "channel_id": nullable_schema(identifier_schema()),
            "model_id": nullable_schema(identifier_schema()),
            "definition_fingerprint": nullable_schema(json!({
                "type": "string", "pattern": "^[0-9a-f]{64}$"
            })),
            "operation": operation_schema.clone(),
            "required_capabilities": {
                "type": "array",
                "maxItems": 16,
                "items": {"type": "string", "minLength": 1, "maxLength": 64}
            },
            "input": bounded_opaque_schema("LlmToolboxSubmitRequest.input", 196_608),
            "parameters": bounded_opaque_schema("LlmToolboxSubmitRequest.parameters", 65_536)
        },
        "x-yichen-contract": "LlmToolboxSubmitRequest",
        "x-yichen-max-serialized-bytes": 262_144
    });
    let poll_output = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["job_id", "step_id", "state", "output", "error"],
        "properties": {
            "job_id": identifier_schema(),
            "step_id": identifier_schema(),
            "state": {"enum": ["pending", "succeeded", "failed", "cancelled"]},
            "output": nullable_schema(bounded_opaque_schema("LlmToolboxPollResult.output", YICHEN_TOOL_RESULT_MAX_BYTES as usize)),
            "error": nullable_schema(bounded_opaque_schema("ErrorEnvelope", 65_536)),
            "provider_interrupted": nullable_schema(json!({"type": "boolean"})),
            "resources_released": nullable_schema(json!({"type": "boolean"})),
            "cancellation_diagnostic": nullable_schema(json!({
                "type": "string", "minLength": 1, "maxLength": 128
            }))
        },
        "x-yichen-contract": "LlmToolboxPollResult",
        "x-yichen-max-serialized-bytes": YICHEN_TOOL_RESULT_MAX_BYTES
    });
    let submission_output = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["job_id", "step_id", "llm_task_id", "resolved_route"],
        "properties": {
            "job_id": identifier_schema(),
            "step_id": identifier_schema(),
            "llm_task_id": identifier_schema(),
            "resolved_route": route_schema.clone()
        },
        "x-yichen-contract": "LlmToolboxSubmission"
    });
    let catalog_entry_schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": [
            "channel_id", "model_id", "operation", "definition_fingerprint",
            "capabilities", "enabled", "invocable", "unavailable_reason"
        ],
        "properties": {
            "channel_id": identifier_schema(),
            "model_id": identifier_schema(),
            "operation": operation_schema,
            "definition_fingerprint": {"type": "string", "pattern": "^[0-9a-f]{64}$"},
            "capabilities": {
                "type": "array", "maxItems": 64,
                "items": {"type": "string", "minLength": 1, "maxLength": 64}
            },
            "enabled": {"type": "boolean"},
            "invocable": {"type": "boolean"},
            "unavailable_reason": nullable_schema(json!({
                "type": "string", "minLength": 1, "maxLength": 128
            }))
        }
    });
    let catalog_output = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["schema_version", "catalog_version", "default_chat_route", "routes"],
        "properties": {
            "schema_version": {"type": "string", "minLength": 1, "maxLength": 64},
            "catalog_version": {"type": "string", "minLength": 1, "maxLength": 128},
            "default_chat_route": nullable_schema(route_schema.clone()),
            "routes": {
                "type": "array",
                "maxItems": LLM_TOOLBOX_MAX_ROUTE_CATALOG_ENTRIES,
                "items": catalog_entry_schema
            }
        },
        "x-yichen-contract": "LlmToolboxRouteCatalogSnapshot"
    });
    let definition = |tool_id: &str,
                      display_name: &str,
                      summary: &str,
                      input_schema: Value,
                      output_schema: Value,
                      side_effect: YichenToolSideEffect,
                      permission: &str| YichenToolDefinition {
        tool_id: tool_id.to_owned(),
        package_id: LLM_WORKBENCH_PACKAGE_ID.to_owned(),
        version: LLM_WORKBENCH_VERSION.to_owned(),
        display_name: display_name.to_owned(),
        summary: summary.to_owned(),
        input_schema,
        output_schema,
        execution_mode: YichenToolExecutionMode::Immediate,
        side_effect,
        risk: if matches!(
            side_effect,
            YichenToolSideEffect::External
                | YichenToolSideEffect::Write
                | YichenToolSideEffect::FileMutation
                | YichenToolSideEffect::Administrative
        ) {
            ConfirmationRisk::Consequential
        } else {
            ConfirmationRisk::Routine
        },
        confirmation_policy: YichenToolConfirmationPolicy::NotRequired,
        workspace_scopes: vec![YichenToolWorkspaceScope::Personal],
        identity_kinds: vec![YichenToolIdentityKind::FormalDevice],
        required_permissions: require_component_permissions
            .then(|| permission.to_owned())
            .into_iter()
            .collect(),
        execution_limits: Some(YichenToolExecutionLimits {
            timeout_ms: 120_000,
            max_result_bytes: YICHEN_TOOL_RESULT_MAX_BYTES,
            max_concurrency: 5,
        }),
        manual_ref: format!("manual.{tool_id}"),
        provider_module: provider_module.to_owned(),
    };
    vec![
        definition(
            LLM_WORKBENCH_CANCEL_TOOL_ID,
            "Cancel compatible LLM operation",
            "Cancel the managed Workbench Run backing one actor-bound compatibility operation.",
            job_input.clone(),
            poll_output.clone(),
            YichenToolSideEffect::External,
            "component.llm.cancel",
        ),
        definition(
            LLM_WORKBENCH_POLL_TOOL_ID,
            "Read compatible LLM operation",
            "Read the managed Workbench Run state projected through one compatibility operation.",
            job_input,
            poll_output,
            YichenToolSideEffect::Read,
            "component.llm.poll",
        ),
        definition(
            LLM_WORKBENCH_RESOLVE_ROUTE_TOOL_ID,
            "Resolve LLM route",
            "Resolve the effective provider and model for one bounded request.",
            route_input,
            route_schema,
            YichenToolSideEffect::Read,
            "component.llm.resolve_route",
        ),
        definition(
            LLM_WORKBENCH_ROUTE_CATALOG_TOOL_ID,
            "Read LLM route catalog",
            "Read the actor-bound route and capability catalog.",
            catalog_input,
            catalog_output,
            YichenToolSideEffect::Read,
            "component.llm.route_catalog",
        ),
        definition(
            LLM_WORKBENCH_SUBMIT_TOOL_ID,
            "Submit compatible LLM operation",
            "Adapt one bounded operation request into the actor-bound managed Workbench Run lifecycle.",
            request_input,
            submission_output,
            YichenToolSideEffect::External,
            "component.llm.submit",
        ),
    ]
}

/// Builds the canonical managed Run definitions. These are the standard
/// intelligent-task lifecycle; the atomic definitions above remain only as
/// wire-compatible adapters owned by the same Workbench runtime.
#[must_use]
pub fn llm_workbench_run_tool_definitions(
    provider_module: &str,
    require_component_permissions: bool,
) -> Vec<YichenToolDefinition> {
    let run_id_schema = json!({
        "type": "string",
        "minLength": 1,
        "maxLength": 96,
        "pattern": "^[A-Za-z0-9][A-Za-z0-9._:-]{0,95}$"
    });
    let run_reference = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["run_id"],
        "properties": {"run_id": run_id_schema.clone()},
        "x-yichen-contract": "LlmWorkbenchRunReference",
        "x-yichen-max-serialized-bytes": 1_024
    });
    let task_file_schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["file_id", "name", "content"],
        "properties": {
            "file_id": identifier_schema(),
            "name": {"type": "string", "minLength": 1, "maxLength": 255},
            "media_type": {"type": "string", "minLength": 1, "maxLength": 128},
            "content": {"type": "string", "maxLength": 65_536}
        }
    });
    let asset_handle_schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": [
            "handle_id", "kind", "mime_type", "display_name", "size_bytes",
            "sha256", "expires_at_unix_ms"
        ],
        "properties": {
            "handle_id": identifier_schema(),
            "kind": {"enum": ["image", "audio", "video", "file"]},
            "mime_type": {"type": "string", "minLength": 1, "maxLength": 128},
            "display_name": {"type": "string", "minLength": 1, "maxLength": 255},
            "size_bytes": {"type": "integer", "minimum": 1, "maximum": JSON_SAFE_INTEGER_MAX},
            "sha256": {"type": "string", "pattern": "^[0-9a-f]{64}$"},
            "expires_at_unix_ms": {"type": "integer", "minimum": 1, "maximum": JSON_SAFE_INTEGER_MAX}
        }
    });
    let asset_binding_schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["asset_id", "handle"],
        "properties": {
            "asset_id": identifier_schema(),
            "handle": asset_handle_schema
        }
    });
    let tool_package_schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["package_id", "package_version", "package_digest"],
        "properties": {
            "package_id": identifier_schema(),
            "package_version": {"type": "integer", "minimum": 1, "maximum": u32::MAX},
            "package_digest": {"type": "string", "pattern": "^[0-9a-f]{64}$"}
        }
    });
    let run_submit = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["schema_version", "run_id", "goal", "parameters"],
        "properties": {
            "schema_version": {"const": "1.0"},
            "run_id": run_id_schema,
            "goal": {"type": "string", "minLength": 1, "maxLength": 32_768},
            "context": nullable_schema(bounded_opaque_schema("LlmWorkbenchRunSubmitRequest.context", 131_072)),
            "task_files": {"type": "array", "maxItems": 64, "items": task_file_schema},
            "asset_bindings": {"type": "array", "maxItems": 16, "items": asset_binding_schema},
            "channel_id": nullable_schema(identifier_schema()),
            "model_id": nullable_schema(identifier_schema()),
            "definition_fingerprint": nullable_schema(json!({
                "type": "string", "pattern": "^[0-9a-f]{64}$"
            })),
            "required_capabilities": {
                "type": "array", "maxItems": 16,
                "items": {"type": "string", "minLength": 1, "maxLength": 64}
            },
            "parameters": bounded_opaque_schema("LlmWorkbenchRunSubmitRequest.parameters", 32_768),
            "tool_packages": {"type": "array", "maxItems": 16, "items": tool_package_schema}
        },
        "x-yichen-contract": "LlmWorkbenchRunSubmitRequest",
        "x-yichen-max-serialized-bytes": 262_144
    });
    let run_snapshot = json!({
        "type": "object",
        "x-yichen-contract": "LlmWorkbenchRunSnapshot",
        "x-yichen-opaque-reason": "The durable Run snapshot is read-only here and is defined by the public LlmWorkbenchRunSnapshot contract.",
        "x-yichen-max-serialized-bytes": YICHEN_TOOL_RESULT_MAX_BYTES
    });
    let definition = |tool_id: &str,
                      display_name: &str,
                      summary: &str,
                      input_schema: Value,
                      side_effect: YichenToolSideEffect,
                      permission: &str| YichenToolDefinition {
        tool_id: tool_id.to_owned(),
        package_id: LLM_WORKBENCH_PACKAGE_ID.to_owned(),
        version: LLM_WORKBENCH_VERSION.to_owned(),
        display_name: display_name.to_owned(),
        summary: summary.to_owned(),
        input_schema,
        output_schema: run_snapshot.clone(),
        execution_mode: YichenToolExecutionMode::Immediate,
        side_effect,
        risk: if side_effect == YichenToolSideEffect::Read {
            ConfirmationRisk::Routine
        } else {
            ConfirmationRisk::Consequential
        },
        confirmation_policy: YichenToolConfirmationPolicy::NotRequired,
        workspace_scopes: vec![YichenToolWorkspaceScope::Personal],
        identity_kinds: vec![YichenToolIdentityKind::FormalDevice],
        required_permissions: require_component_permissions
            .then(|| permission.to_owned())
            .into_iter()
            .collect(),
        execution_limits: Some(YichenToolExecutionLimits {
            timeout_ms: 120_000,
            max_result_bytes: YICHEN_TOOL_RESULT_MAX_BYTES,
            max_concurrency: 5,
        }),
        manual_ref: format!("manual.{tool_id}"),
        provider_module: provider_module.to_owned(),
    };
    vec![
        definition(
            LLM_WORKBENCH_RUN_CANCEL_TOOL_ID,
            "Cancel managed run",
            "Request cooperative cancellation of one Workbench-managed intelligent task.",
            run_reference.clone(),
            YichenToolSideEffect::External,
            "component.llm.run.cancel",
        ),
        definition(
            LLM_WORKBENCH_RUN_GET_TOOL_ID,
            "Get managed run",
            "Read one durable Workbench-managed intelligent task snapshot.",
            run_reference,
            YichenToolSideEffect::Read,
            "component.llm.run.get",
        ),
        definition(
            LLM_WORKBENCH_RUN_SUBMIT_TOOL_ID,
            "Submit managed run",
            "Submit one goal-driven task into the single durable Workbench Run lifecycle.",
            run_submit,
            YichenToolSideEffect::External,
            "component.llm.run.submit",
        ),
    ]
}

/// Temporary manifest/catalog alias for components authored before the
/// Workbench package identity was consolidated. Both IDs resolve to one host
/// implementation; this package carries metadata only.
#[must_use]
pub fn legacy_llm_workbench_package() -> YichenToolPackage {
    let provider_module = "module.standard_tools";
    let mut tools = llm_workbench_atomic_tool_definitions(provider_module, true);
    tools.extend(llm_workbench_run_tool_definitions(provider_module, true));
    tools.sort_by(|left, right| left.tool_id.cmp(&right.tool_id));
    let mut package = YichenToolPackage {
        package_id: LLM_WORKBENCH_PACKAGE_ID.to_owned(),
        version: LLM_WORKBENCH_LEGACY_VERSION.to_owned(),
        display_name: "LLM workbench (legacy)".to_owned(),
        summary: "Legacy Workbench compatibility package retained for internal migration only."
            .to_owned(),
        manual_ref: "manual.llm_workbench.legacy".to_owned(),
        provider_module: provider_module.to_owned(),
        tools,
    };
    package.package_id = LLM_WORKBENCH_LEGACY_PACKAGE_ID.to_owned();
    for tool in &mut package.tools {
        tool.version = LLM_WORKBENCH_LEGACY_VERSION.to_owned();
        tool.package_id = LLM_WORKBENCH_LEGACY_PACKAGE_ID.to_owned();
        tool.tool_id =
            tool.tool_id
                .replacen(LLM_WORKBENCH_PACKAGE_ID, LLM_WORKBENCH_LEGACY_PACKAGE_ID, 1);
        tool.manual_ref = format!("manual.{}", tool.tool_id);
    }
    package
}

#[must_use]
pub fn canonical_standard_tool_package_id(package_id: &str) -> &str {
    if package_id == LLM_WORKBENCH_LEGACY_PACKAGE_ID {
        LLM_WORKBENCH_PACKAGE_ID
    } else {
        package_id
    }
}

#[must_use]
pub fn spreadsheet_io_package() -> YichenToolPackage {
    let cell_schema = json!({
        "type": "string",
        "maxLength": 32_767,
        "pattern": r"^[^\u0000]*$"
    });
    let input_schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["sheetName", "columns", "rows"],
        "properties": {
            "sheetName": {"type": "string", "minLength": 1, "maxLength": 256, "pattern": "\\S"},
            "columns": {
                "type": "array",
                "minItems": 1,
                "maxItems": 256,
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["key", "label"],
                    "properties": {
                        "key": {"type": "string", "minLength": 1, "maxLength": 256, "pattern": "\\S"},
                        "label": cell_schema.clone()
                    }
                }
            },
            "rows": {
                "type": "array",
                "maxItems": 50_000,
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["cells"],
                    "properties": {
                        "cells": {
                            "type": "array",
                            "maxItems": 256,
                            "items": cell_schema
                        }
                    }
                }
            }
        }
    });
    let output_schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["bytes"],
        "properties": {
            "bytes": {
                "type": "array",
                "maxItems": 33_554_432,
                "items": {"type": "integer", "minimum": 0, "maximum": 255}
            }
        }
    });
    YichenToolPackage {
        package_id: SPREADSHEET_IO_PACKAGE_ID.to_owned(),
        version: SPREADSHEET_IO_VERSION.to_owned(),
        display_name: "Spreadsheet writer".to_owned(),
        summary: "Create bounded spreadsheet bytes without selecting paths or writing files."
            .to_owned(),
        manual_ref: "manual.spreadsheet_io".to_owned(),
        provider_module: "module.standard_tools".to_owned(),
        tools: vec![YichenToolDefinition {
            tool_id: SPREADSHEET_IO_EXPORT_XLSX_TOOL_ID.to_owned(),
            package_id: SPREADSHEET_IO_PACKAGE_ID.to_owned(),
            version: SPREADSHEET_IO_VERSION.to_owned(),
            display_name: "Export XLSX".to_owned(),
            summary: "Create one bounded XLSX workbook in memory and return only its bytes."
                .to_owned(),
            input_schema,
            output_schema,
            execution_mode: YichenToolExecutionMode::FrontendOnly,
            side_effect: YichenToolSideEffect::None,
            risk: ConfirmationRisk::Routine,
            confirmation_policy: YichenToolConfirmationPolicy::NotRequired,
            workspace_scopes: vec![YichenToolWorkspaceScope::Personal],
            identity_kinds: vec![YichenToolIdentityKind::FormalDevice],
            required_permissions: Vec::new(),
            execution_limits: None,
            manual_ref: "manual.spreadsheet_io_export_xlsx".to_owned(),
            provider_module: "module.standard_tools".to_owned(),
        }],
    }
}

#[must_use]
pub fn annotation_store_package() -> YichenToolPackage {
    let anchor = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["version", "kind", "index"],
        "properties": {
            "version": {"const": 1},
            "kind": {"enum": ["page", "section", "offset", "time"]},
            "index": {"type": "integer", "minimum": 0, "maximum": u32::MAX}
        }
    });
    let record = json!({
        "type": "object",
        "additionalProperties": false,
        "required": [
            "record_id", "record_type", "anchor", "body", "created_at_unix_ms",
            "updated_at_unix_ms", "revision", "deleted_at_unix_ms"
        ],
        "properties": {
            "record_id": annotation_identifier_schema(),
            "record_type": {"enum": ["note", "bookmark"]},
            "anchor": anchor,
            "body": {
                "type": "string",
                "maxLength": ANNOTATION_STORE_MAX_BODY_CHARS,
                "pattern": r"^[^\u0000]*$"
            },
            "created_at_unix_ms": {"type": "integer", "minimum": 0, "maximum": JSON_SAFE_INTEGER_MAX},
            "updated_at_unix_ms": {"type": "integer", "minimum": 0, "maximum": JSON_SAFE_INTEGER_MAX},
            "revision": {"type": "integer", "minimum": 1, "maximum": JSON_SAFE_INTEGER_MAX},
            "deleted_at_unix_ms": {"type": ["integer", "null"], "minimum": 0, "maximum": JSON_SAFE_INTEGER_MAX}
        }
    });
    let scope_properties = json!({
        "component_id": namespace_schema(),
        "instance_id": annotation_identifier_schema()
    });
    let list_input = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["component_id", "instance_id", "cursor", "limit", "include_deleted"],
        "properties": {
            "component_id": scope_properties["component_id"].clone(),
            "instance_id": scope_properties["instance_id"].clone(),
            "cursor": {"type": ["string", "null"], "maxLength": 8, "pattern": "^[0-9]{1,8}$"},
            "limit": {"type": "integer", "minimum": 1, "maximum": ANNOTATION_STORE_MAX_PAGE_SIZE},
            "include_deleted": {"type": "boolean"}
        }
    });
    let mutation_input = json!({
        "type": "object",
        "additionalProperties": false,
        "required": [
            "component_id", "instance_id", "mutation_id", "expected_revision",
            "record_id", "record_type", "anchor", "body"
        ],
        "properties": {
            "component_id": scope_properties["component_id"].clone(),
            "instance_id": scope_properties["instance_id"].clone(),
            "mutation_id": annotation_identifier_schema(),
            "expected_revision": {"type": "integer", "minimum": 0, "maximum": JSON_SAFE_INTEGER_MAX},
            "record_id": annotation_identifier_schema(),
            "record_type": {"enum": ["note", "bookmark"]},
            "anchor": anchor,
            "body": {
                "type": "string",
                "maxLength": ANNOTATION_STORE_MAX_BODY_CHARS,
                "pattern": r"^[^\u0000]*$"
            }
        }
    });
    let delete_input = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["component_id", "instance_id", "mutation_id", "expected_revision", "record_id"],
        "properties": {
            "component_id": scope_properties["component_id"].clone(),
            "instance_id": scope_properties["instance_id"].clone(),
            "mutation_id": annotation_identifier_schema(),
            "expected_revision": {"type": "integer", "minimum": 1, "maximum": JSON_SAFE_INTEGER_MAX},
            "record_id": annotation_identifier_schema()
        }
    });
    let limits = || YichenToolExecutionLimits {
        timeout_ms: 5_000,
        max_result_bytes: YICHEN_TOOL_RESULT_MAX_BYTES,
        max_concurrency: 8,
    };
    let definition = |tool_id: &str,
                      display_name: &str,
                      summary: &str,
                      input_schema: Value,
                      output_schema: Value,
                      side_effect: YichenToolSideEffect,
                      permission: &str| YichenToolDefinition {
        tool_id: tool_id.to_owned(),
        package_id: ANNOTATION_STORE_PACKAGE_ID.to_owned(),
        version: ANNOTATION_STORE_VERSION.to_owned(),
        display_name: display_name.to_owned(),
        summary: summary.to_owned(),
        input_schema,
        output_schema,
        execution_mode: YichenToolExecutionMode::Immediate,
        side_effect,
        risk: if matches!(
            side_effect,
            YichenToolSideEffect::Read | YichenToolSideEffect::None
        ) {
            ConfirmationRisk::Routine
        } else {
            ConfirmationRisk::Consequential
        },
        confirmation_policy: YichenToolConfirmationPolicy::NotRequired,
        workspace_scopes: vec![YichenToolWorkspaceScope::Personal],
        identity_kinds: vec![YichenToolIdentityKind::FormalDevice],
        required_permissions: vec![permission.to_owned()],
        execution_limits: Some(limits()),
        manual_ref: format!("manual.{tool_id}"),
        provider_module: "module.standard_tools".to_owned(),
    };
    let list_output = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["records", "next_cursor"],
        "properties": {
            "records": {"type": "array", "maxItems": ANNOTATION_STORE_MAX_PAGE_SIZE, "items": record.clone()},
            "next_cursor": {"type": ["string", "null"], "maxLength": 8, "pattern": "^[0-9]{1,8}$"}
        }
    });
    YichenToolPackage {
        package_id: ANNOTATION_STORE_PACKAGE_ID.to_owned(),
        version: ANNOTATION_STORE_VERSION.to_owned(),
        display_name: "Annotation store".to_owned(),
        summary: "Authenticated, instance-scoped, revisioned notes and bookmarks with bounded pagination."
            .to_owned(),
        manual_ref: "manual.annotation_store".to_owned(),
        provider_module: "module.standard_tools".to_owned(),
        tools: vec![
            definition(
                ANNOTATION_STORE_DELETE_TOOL_ID,
                "Delete annotation",
                "Soft-delete one annotation with expected revision and mutation identity.",
                delete_input,
                record.clone(),
                YichenToolSideEffect::Write,
                "component.annotation.write",
            ),
            definition(
                ANNOTATION_STORE_LIST_TOOL_ID,
                "List annotations",
                "Read one bounded page of records for the authenticated component instance.",
                list_input,
                list_output,
                YichenToolSideEffect::Read,
                "component.annotation.read",
            ),
            definition(
                ANNOTATION_STORE_UPSERT_TOOL_ID,
                "Save annotation",
                "Create or update one annotation with expected revision and mutation identity.",
                mutation_input,
                record,
                YichenToolSideEffect::Write,
                "component.annotation.write",
            ),
        ],
    }
}

#[must_use]
pub fn media_player_package() -> YichenToolPackage {
    let source_schema = json!({
        "oneOf": [
            {
                "type": "object",
                "additionalProperties": false,
                "required": ["kind", "mime_type", "bytes"],
                "properties": {
                    "kind": {"const": "bytes"},
                    "mime_type": {
                        "type": "string",
                        "minLength": 7,
                        "maxLength": 128,
                        "pattern": "^(audio|video)/[A-Za-z0-9!#$&^_.+-]{1,96}$"
                    },
                    "display_name": {
                        "type": "string", "minLength": 1, "maxLength": 256, "pattern": "\\S"
                    },
                    "bytes": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": MEDIA_PLAYER_MAX_SOURCE_BYTES,
                        "items": {"type": "integer", "minimum": 0, "maximum": 255}
                    }
                }
            },
            {
                "type": "object",
                "additionalProperties": false,
                "required": ["kind", "source_id", "url", "mime_type", "display_name", "size_bytes"],
                "properties": {
                    "kind": {"const": "reference"},
                    "source_id": identifier_schema(),
                    "url": {"type": "string", "minLength": 1, "maxLength": 1024, "pattern": "^(https?://yichen-media\\.localhost/|yichen-media://localhost/)"},
                    "mime_type": {"type": "string", "minLength": 7, "maxLength": 128, "pattern": "^(audio|video)/[A-Za-z0-9!#$&^_.+-]{1,96}$"},
                    "display_name": {"type": "string", "minLength": 1, "maxLength": 256, "pattern": "\\S"},
                    "size_bytes": {"type": "integer", "minimum": 1, "maximum": u64::MAX}
                }
            }
        ]
    });
    let action_only_command = |action: &str| {
        json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["action"],
            "properties": {"action": {"const": action}}
        })
    };
    let command_schema = json!({
        "oneOf": [
            {
                "type": "object",
                "additionalProperties": false,
                "required": ["action", "source"],
                "properties": {
                    "action": {"const": "load"},
                    "source": source_schema
                }
            },
            action_only_command("play"),
            action_only_command("pause"),
            {
                "type": "object",
                "additionalProperties": false,
                "required": ["action", "position_seconds"],
                "properties": {
                    "action": {"const": "seek"},
                    "position_seconds": {
                        "type": "number", "minimum": 0,
                        "maximum": MEDIA_PLAYER_MAX_TIME_SECONDS
                    }
                }
            },
            {
                "type": "object",
                "additionalProperties": false,
                "required": ["action", "volume"],
                "properties": {
                    "action": {"const": "set_volume"},
                    "volume": {"type": "number", "minimum": 0, "maximum": 1}
                }
            },
            {
                "type": "object",
                "additionalProperties": false,
                "required": ["action", "muted"],
                "properties": {
                    "action": {"const": "set_muted"},
                    "muted": {"type": "boolean"}
                }
            },
            action_only_command("dispose")
        ]
    });
    let input_schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["command"],
        "properties": {"command": command_schema}
    });
    let failure_schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["code", "message"],
        "properties": {
            "code": {"enum": [
                "codec_unsupported", "decode_failed", "disposed", "invalid_seek",
                "invalid_source", "invalid_volume", "load_replaced", "load_timeout",
                "play_rejected", "source_aborted", "source_too_large",
                "source_unavailable", "unsupported_environment"
            ]},
            "message": {"type": "string", "minLength": 1, "maxLength": 512}
        }
    });
    let output_schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": [
            "status", "current_time_seconds", "duration_seconds", "volume", "muted",
            "ended", "error"
        ],
        "properties": {
            "status": {"enum": [
                "idle", "loading", "ready", "playing", "paused", "ended", "error", "disposed"
            ]},
            "current_time_seconds": {
                "type": "number", "minimum": 0,
                "maximum": MEDIA_PLAYER_MAX_TIME_SECONDS
            },
            "duration_seconds": nullable_schema(json!({
                "type": "number", "minimum": 0,
                "maximum": MEDIA_PLAYER_MAX_TIME_SECONDS
            })),
            "volume": {"type": "number", "minimum": 0, "maximum": 1},
            "muted": {"type": "boolean"},
            "ended": {"type": "boolean"},
            "error": nullable_schema(failure_schema)
        }
    });

    YichenToolPackage {
        package_id: MEDIA_PLAYER_PACKAGE_ID.to_owned(),
        version: MEDIA_PLAYER_VERSION.to_owned(),
        display_name: "Media player".to_owned(),
        summary: "Audio and video playback over bounded bytes, managed opaque file references, or host-mediated network streams, with one active load per handle."
            .to_owned(),
        manual_ref: "manual.media_player".to_owned(),
        provider_module: "module.standard_tools".to_owned(),
        tools: vec![
            YichenToolDefinition {
                tool_id: MEDIA_PLAYER_OPEN_NETWORK_REFERENCE_TOOL_ID.to_owned(),
                package_id: MEDIA_PLAYER_PACKAGE_ID.to_owned(),
                version: MEDIA_PLAYER_VERSION.to_owned(),
                display_name: "Open managed network stream".to_owned(),
                summary: "Resolve a host-registered network stream token into an expiring, component-authorized managed playback URL without exposing the upstream URL or credentials."
                    .to_owned(),
                input_schema: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["component_id", "instance_id", "provider_id", "provider_ref", "kind", "display_name", "mime_type"],
                    "properties": {
                        "component_id": namespace_schema(),
                        "instance_id": identifier_schema(),
                        "provider_id": {
                            "type": "string",
                            "minLength": 1,
                            "maxLength": 64,
                            "pattern": "^[a-z0-9_]+$"
                        },
                        "provider_ref": {
                            "type": "string",
                            "minLength": 1,
                            "maxLength": 512,
                            "pattern": "^[A-Za-z0-9._:-]+$"
                        },
                        "kind": {"enum": ["audio", "video"]},
                        "display_name": {"type": "string", "minLength": 1, "maxLength": 256, "pattern": "\\S"},
                        "mime_type": {"type": "string", "minLength": 7, "maxLength": 128, "pattern": "^(audio|video)/[A-Za-z0-9!#$&^_.+-]{1,96}$"}
                    }
                }),
                output_schema: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["source_id", "url", "display_name", "mime_type", "size_bytes", "expires_at_unix_ms"],
                    "properties": {
                        "source_id": identifier_schema(),
                        "url": {"type": "string", "minLength": 1, "maxLength": 1024, "pattern": "^(https?://yichen-media\\.localhost/|yichen-media://localhost/)"},
                        "display_name": {"type": "string", "minLength": 1, "maxLength": 256, "pattern": "\\S"},
                        "mime_type": {"type": "string", "minLength": 7, "maxLength": 128, "pattern": "^(audio|video)/[A-Za-z0-9!#$&^_.+-]{1,96}$"},
                        "size_bytes": {"type": "integer", "minimum": 1, "maximum": u64::MAX},
                        "expires_at_unix_ms": {"type": "integer", "minimum": 1, "maximum": u64::MAX}
                    }
                }),
                execution_mode: YichenToolExecutionMode::Immediate,
                side_effect: YichenToolSideEffect::Read,
                risk: ConfirmationRisk::Routine,
                confirmation_policy: YichenToolConfirmationPolicy::NotRequired,
                workspace_scopes: vec![YichenToolWorkspaceScope::Personal],
                identity_kinds: vec![YichenToolIdentityKind::FormalDevice],
                required_permissions: Vec::new(),
                execution_limits: Some(YichenToolExecutionLimits {
                    timeout_ms: 30_000,
                    max_result_bytes: 4_096,
                    max_concurrency: 4,
                }),
                manual_ref: "manual.media_player_open_network_reference".to_owned(),
                provider_module: "module.standard_tools".to_owned(),
            },
            YichenToolDefinition {
                tool_id: MEDIA_PLAYER_OPEN_REFERENCE_TOOL_ID.to_owned(),
                package_id: MEDIA_PLAYER_PACKAGE_ID.to_owned(),
                version: MEDIA_PLAYER_VERSION.to_owned(),
                display_name: "Open managed media reference".to_owned(),
                summary: "Issue an expiring, component-authorized playback URL for an opaque user-selected file reference.".to_owned(),
                input_schema: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["component_id", "instance_id", "reference_id", "kind", "display_name", "mime_type"],
                    "properties": {
                        "component_id": namespace_schema(),
                        "instance_id": identifier_schema(),
                        "reference_id": identifier_schema(),
                        "kind": {"enum": ["audio", "video"]},
                        "display_name": {"type": "string", "minLength": 1, "maxLength": 256, "pattern": "\\S"},
                        "mime_type": {"type": "string", "minLength": 7, "maxLength": 128, "pattern": "^(audio|video)/[A-Za-z0-9!#$&^_.+-]{1,96}$"}
                    }
                }),
                output_schema: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["source_id", "url", "content_fingerprint", "display_name", "mime_type", "size_bytes", "expires_at_unix_ms"],
                    "properties": {
                        "source_id": identifier_schema(),
                        "url": {"type": "string", "minLength": 1, "maxLength": 1024, "pattern": "^(https?://yichen-media\\.localhost/|yichen-media://localhost/)"},
                        "content_fingerprint": {"type": ["string", "null"], "pattern": "^[0-9a-f]{64}$"},
                        "display_name": {"type": "string", "minLength": 1, "maxLength": 256, "pattern": "\\S"},
                        "mime_type": {"type": "string", "minLength": 7, "maxLength": 128, "pattern": "^(audio|video)/[A-Za-z0-9!#$&^_.+-]{1,96}$"},
                        "size_bytes": {"type": "integer", "minimum": 1, "maximum": u64::MAX},
                        "expires_at_unix_ms": {"type": "integer", "minimum": 1, "maximum": u64::MAX}
                    }
                }),
                execution_mode: YichenToolExecutionMode::Immediate,
                side_effect: YichenToolSideEffect::Read,
                risk: ConfirmationRisk::Routine,
                confirmation_policy: YichenToolConfirmationPolicy::NotRequired,
                workspace_scopes: vec![YichenToolWorkspaceScope::Personal],
                identity_kinds: vec![YichenToolIdentityKind::FormalDevice],
                required_permissions: vec!["filesystem.user_selected.read".to_owned()],
                execution_limits: Some(YichenToolExecutionLimits {
                    timeout_ms: 5_000,
                    max_result_bytes: 4_096,
                    max_concurrency: 8,
                }),
                manual_ref: "manual.media_player_open_reference".to_owned(),
                provider_module: "module.standard_tools".to_owned(),
            },
            YichenToolDefinition {
                tool_id: MEDIA_PLAYER_TOOL_ID.to_owned(),
                package_id: MEDIA_PLAYER_PACKAGE_ID.to_owned(),
                version: MEDIA_PLAYER_VERSION.to_owned(),
                display_name: "Control media playback".to_owned(),
                summary: "Load one authorized audio or video source and control playback through a browser media element.".to_owned(),
                input_schema,
                output_schema,
                execution_mode: YichenToolExecutionMode::FrontendOnly,
                side_effect: YichenToolSideEffect::None,
                risk: ConfirmationRisk::Routine,
                confirmation_policy: YichenToolConfirmationPolicy::NotRequired,
                workspace_scopes: vec![
                    YichenToolWorkspaceScope::Personal,
                    YichenToolWorkspaceScope::Server,
                ],
                identity_kinds: vec![
                    YichenToolIdentityKind::FormalDevice,
                    YichenToolIdentityKind::Temporary,
                ],
                required_permissions: Vec::new(),
                execution_limits: None,
                manual_ref: "manual.media_player_playback".to_owned(),
                provider_module: "module.standard_tools".to_owned(),
            },
            YichenToolDefinition {
                tool_id: MEDIA_PLAYER_RELEASE_REFERENCE_TOOL_ID.to_owned(),
                package_id: MEDIA_PLAYER_PACKAGE_ID.to_owned(),
                version: MEDIA_PLAYER_VERSION.to_owned(),
                display_name: "Release managed media reference".to_owned(),
                summary: "Revoke an expiring playback reference when its component instance no longer needs it.".to_owned(),
                input_schema: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["component_id", "instance_id", "source_id"],
                    "properties": {
                        "component_id": namespace_schema(),
                        "instance_id": identifier_schema(),
                        "source_id": identifier_schema()
                    }
                }),
                output_schema: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["source_id", "released"],
                    "properties": {
                        "source_id": identifier_schema(),
                        "released": {"type": "boolean"}
                    }
                }),
                execution_mode: YichenToolExecutionMode::Immediate,
                side_effect: YichenToolSideEffect::None,
                risk: ConfirmationRisk::Routine,
                confirmation_policy: YichenToolConfirmationPolicy::NotRequired,
                workspace_scopes: vec![YichenToolWorkspaceScope::Personal],
                identity_kinds: vec![YichenToolIdentityKind::FormalDevice],
                required_permissions: Vec::new(),
                execution_limits: Some(YichenToolExecutionLimits {
                    timeout_ms: 5_000,
                    max_result_bytes: 1_024,
                    max_concurrency: 8,
                }),
                manual_ref: "manual.media_player_release_reference".to_owned(),
                provider_module: "module.standard_tools".to_owned(),
            },
        ],
    }
}

#[must_use]
pub fn video_package() -> YichenToolPackage {
    let source_schema = json!({
        "oneOf": [
            {
                "type": "object",
                "additionalProperties": false,
                "required": ["kind", "mime_type", "bytes"],
                "properties": {
                    "kind": {"const": "bytes"},
                    "mime_type": {
                        "type": "string",
                        "minLength": 7,
                        "maxLength": 128,
                        "pattern": "^(audio|video)/[A-Za-z0-9!#$&^_.+-]{1,96}$"
                    },
                    "display_name": {
                        "type": "string", "minLength": 1, "maxLength": 256, "pattern": "\\S"
                    },
                    "bytes": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": MEDIA_PLAYER_MAX_SOURCE_BYTES,
                        "items": {"type": "integer", "minimum": 0, "maximum": 255}
                    }
                }
            },
            {
                "type": "object",
                "additionalProperties": false,
                "required": ["kind", "source_id", "url", "mime_type", "display_name", "size_bytes"],
                "properties": {
                    "kind": {"const": "reference"},
                    "source_id": identifier_schema(),
                    "url": {"type": "string", "minLength": 1, "maxLength": 1024, "pattern": "^(https?://yichen-media\\.localhost/|yichen-media://localhost/)"},
                    "mime_type": {"type": "string", "minLength": 7, "maxLength": 128, "pattern": "^(audio|video)/[A-Za-z0-9!#$&^_.+-]{1,96}$"},
                    "display_name": {"type": "string", "minLength": 1, "maxLength": 256, "pattern": "\\S"},
                    "size_bytes": {"type": "integer", "minimum": 1, "maximum": u64::MAX}
                }
            }
        ]
    });
    let action_only_command = |action: &str| {
        json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["action"],
            "properties": {"action": {"const": action}}
        })
    };
    let command_schema = json!({
        "oneOf": [
            {
                "type": "object",
                "additionalProperties": false,
                "required": ["action", "source"],
                "properties": {
                    "action": {"const": "load"},
                    "source": source_schema
                }
            },
            action_only_command("play"),
            action_only_command("pause"),
            {
                "type": "object",
                "additionalProperties": false,
                "required": ["action", "position_seconds"],
                "properties": {
                    "action": {"const": "seek"},
                    "position_seconds": {
                        "type": "number", "minimum": 0,
                        "maximum": MEDIA_PLAYER_MAX_TIME_SECONDS
                    }
                }
            },
            {
                "type": "object",
                "additionalProperties": false,
                "required": ["action", "volume"],
                "properties": {
                    "action": {"const": "set_volume"},
                    "volume": {"type": "number", "minimum": 0, "maximum": 1}
                }
            },
            {
                "type": "object",
                "additionalProperties": false,
                "required": ["action", "muted"],
                "properties": {
                    "action": {"const": "set_muted"},
                    "muted": {"type": "boolean"}
                }
            },
            action_only_command("dispose")
        ]
    });
    let playback_output_schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": [
            "status", "current_time_seconds", "duration_seconds", "volume", "muted",
            "ended", "error"
        ],
        "properties": {
            "status": {"enum": [
                "idle", "loading", "ready", "playing", "paused", "ended", "error", "disposed"
            ]},
            "current_time_seconds": {
                "type": "number", "minimum": 0,
                "maximum": MEDIA_PLAYER_MAX_TIME_SECONDS
            },
            "duration_seconds": nullable_schema(json!({
                "type": "number", "minimum": 0,
                "maximum": MEDIA_PLAYER_MAX_TIME_SECONDS
            })),
            "volume": {"type": "number", "minimum": 0, "maximum": 1},
            "muted": {"type": "boolean"},
            "ended": {"type": "boolean"},
            "error": nullable_schema(json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["code", "message"],
                "properties": {
                    "code": {"type": "string", "minLength": 1, "maxLength": 128},
                    "message": {"type": "string", "minLength": 1, "maxLength": 512}
                }
            }))
        }
    });
    let timed_cue_schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["id", "start_ms", "end_ms", "text"],
        "properties": {
            "id": {"type": "string", "minLength": 1, "maxLength": 128},
            "start_ms": {"type": "integer", "minimum": 0, "maximum": 604_800_000},
            "end_ms": nullable_schema(json!({"type": "integer", "minimum": 0, "maximum": 604_800_000})),
            "text": {"type": "string", "minLength": 1, "maxLength": 2_048},
            "mode": {"enum": ["scroll", "top", "bottom", "subtitle"]},
            "color": nullable_schema(json!({"type": "string", "minLength": 7, "maxLength": 7}))
        }
    });
    YichenToolPackage {
        package_id: VIDEO_PACKAGE_ID.to_owned(),
        version: VIDEO_VERSION.to_owned(),
        display_name: "Video player tool".to_owned(),
        summary: "Integrated video playback, local/network sources, subtitle and danmaku parsing, and a timed-cue overlay surface for authored components."
            .to_owned(),
        manual_ref: "manual.video".to_owned(),
        provider_module: "module.standard_tools".to_owned(),
        tools: vec![
            YichenToolDefinition {
                tool_id: VIDEO_CONTROL_TOOL_ID.to_owned(),
                package_id: VIDEO_PACKAGE_ID.to_owned(),
                version: VIDEO_VERSION.to_owned(),
                display_name: "Control video playback".to_owned(),
                summary: "Load one authorized video source and control playback through the tool-owned media element.".to_owned(),
                input_schema: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["command"],
                    "properties": {"command": command_schema}
                }),
                output_schema: playback_output_schema,
                execution_mode: YichenToolExecutionMode::FrontendOnly,
                side_effect: YichenToolSideEffect::None,
                risk: ConfirmationRisk::Routine,
                confirmation_policy: YichenToolConfirmationPolicy::NotRequired,
                workspace_scopes: vec![YichenToolWorkspaceScope::Personal],
                identity_kinds: vec![YichenToolIdentityKind::FormalDevice],
                required_permissions: Vec::new(),
                execution_limits: None,
                manual_ref: "manual.video_control_playback".to_owned(),
                provider_module: "module.standard_tools".to_owned(),
            },
            YichenToolDefinition {
                tool_id: VIDEO_DANMAKU_FETCH_TOOL_ID.to_owned(),
                package_id: VIDEO_PACKAGE_ID.to_owned(),
                version: VIDEO_VERSION.to_owned(),
                display_name: "Fetch danmaku comments".to_owned(),
                summary: "Fetch bounded danmaku comment strings for a provider video through the host platform adapter.".to_owned(),
                input_schema: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["provider_ref", "cid"],
                    "properties": {
                        "provider_ref": {"type": "string", "minLength": 1, "maxLength": 512, "pattern": "^[A-Za-z0-9._:-]+$"},
                        "cid": {"type": "integer", "minimum": 1, "maximum": u64::MAX}
                    }
                }),
                output_schema: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["comments"],
                    "properties": {
                        "comments": {
                            "type": "array",
                            "maxItems": 10_000,
                            "items": {"type": "string", "minLength": 1, "maxLength": 512}
                        }
                    }
                }),
                execution_mode: YichenToolExecutionMode::Immediate,
                side_effect: YichenToolSideEffect::Read,
                risk: ConfirmationRisk::Routine,
                confirmation_policy: YichenToolConfirmationPolicy::NotRequired,
                workspace_scopes: vec![YichenToolWorkspaceScope::Personal],
                identity_kinds: vec![YichenToolIdentityKind::FormalDevice],
                required_permissions: Vec::new(),
                execution_limits: Some(YichenToolExecutionLimits {
                    timeout_ms: 30_000,
                    max_result_bytes: 1_048_576,
                    max_concurrency: 2,
                }),
                manual_ref: "manual.video_danmaku_fetch".to_owned(),
                provider_module: "module.standard_tools".to_owned(),
            },
            YichenToolDefinition {
                tool_id: VIDEO_OPEN_LOCAL_TOOL_ID.to_owned(),
                package_id: VIDEO_PACKAGE_ID.to_owned(),
                version: VIDEO_VERSION.to_owned(),
                display_name: "Open local video source".to_owned(),
                summary: "Issue an expiring, component-authorized playback URL for an opaque user-selected video file reference.".to_owned(),
                input_schema: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["component_id", "instance_id", "reference_id", "display_name", "mime_type"],
                    "properties": {
                        "component_id": namespace_schema(),
                        "instance_id": identifier_schema(),
                        "reference_id": identifier_schema(),
                        "display_name": {"type": "string", "minLength": 1, "maxLength": 256, "pattern": "\\S"},
                        "mime_type": {"type": "string", "minLength": 7, "maxLength": 128, "pattern": "^video/[A-Za-z0-9!#$&^_.+-]{1,96}$"}
                    }
                }),
                output_schema: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["source_id", "url", "content_fingerprint", "display_name", "mime_type", "size_bytes", "expires_at_unix_ms"],
                    "properties": {
                        "source_id": identifier_schema(),
                        "url": {"type": "string", "minLength": 1, "maxLength": 1024, "pattern": "^(https?://yichen-media\\.localhost/|yichen-media://localhost/)"},
                        "content_fingerprint": {"type": ["string", "null"], "pattern": "^[0-9a-f]{64}$"},
                        "display_name": {"type": "string", "minLength": 1, "maxLength": 256, "pattern": "\\S"},
                        "mime_type": {"type": "string", "minLength": 7, "maxLength": 128, "pattern": "^video/[A-Za-z0-9!#$&^_.+-]{1,96}$"},
                        "size_bytes": {"type": "integer", "minimum": 1, "maximum": u64::MAX},
                        "expires_at_unix_ms": {"type": "integer", "minimum": 1, "maximum": u64::MAX}
                    }
                }),
                execution_mode: YichenToolExecutionMode::Immediate,
                side_effect: YichenToolSideEffect::Read,
                risk: ConfirmationRisk::Routine,
                confirmation_policy: YichenToolConfirmationPolicy::NotRequired,
                workspace_scopes: vec![YichenToolWorkspaceScope::Personal],
                identity_kinds: vec![YichenToolIdentityKind::FormalDevice],
                required_permissions: vec!["filesystem.user_selected.read".to_owned()],
                execution_limits: Some(YichenToolExecutionLimits {
                    timeout_ms: 5_000,
                    max_result_bytes: 4_096,
                    max_concurrency: 8,
                }),
                manual_ref: "manual.video_open_local_source".to_owned(),
                provider_module: "module.standard_tools".to_owned(),
            },
            YichenToolDefinition {
                tool_id: VIDEO_OPEN_NETWORK_TOOL_ID.to_owned(),
                package_id: VIDEO_PACKAGE_ID.to_owned(),
                version: VIDEO_VERSION.to_owned(),
                display_name: "Open managed network video".to_owned(),
                summary: "Resolve a host-registered network video token into an expiring managed playback URL without exposing the upstream URL or credentials.".to_owned(),
                input_schema: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["component_id", "instance_id", "provider_id", "provider_ref", "display_name", "mime_type"],
                    "properties": {
                        "component_id": namespace_schema(),
                        "instance_id": identifier_schema(),
                        "provider_id": {"type": "string", "minLength": 1, "maxLength": 64, "pattern": "^[a-z0-9_]+$"},
                        "provider_ref": {"type": "string", "minLength": 1, "maxLength": 512, "pattern": "^[A-Za-z0-9._:-]+$"},
                        "display_name": {"type": "string", "minLength": 1, "maxLength": 256, "pattern": "\\S"},
                        "mime_type": {"type": "string", "minLength": 7, "maxLength": 128, "pattern": "^video/[A-Za-z0-9!#$&^_.+-]{1,96}$"}
                    }
                }),
                output_schema: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["source_id", "url", "display_name", "mime_type", "size_bytes", "expires_at_unix_ms"],
                    "properties": {
                        "source_id": identifier_schema(),
                        "url": {"type": "string", "minLength": 1, "maxLength": 1024, "pattern": "^(https?://yichen-media\\.localhost/|yichen-media://localhost/)"},
                        "display_name": {"type": "string", "minLength": 1, "maxLength": 256, "pattern": "\\S"},
                        "mime_type": {"type": "string", "minLength": 7, "maxLength": 128, "pattern": "^video/[A-Za-z0-9!#$&^_.+-]{1,96}$"},
                        "size_bytes": {"type": "integer", "minimum": 1, "maximum": u64::MAX},
                        "expires_at_unix_ms": {"type": "integer", "minimum": 1, "maximum": u64::MAX}
                    }
                }),
                execution_mode: YichenToolExecutionMode::Immediate,
                side_effect: YichenToolSideEffect::Read,
                risk: ConfirmationRisk::Routine,
                confirmation_policy: YichenToolConfirmationPolicy::NotRequired,
                workspace_scopes: vec![YichenToolWorkspaceScope::Personal],
                identity_kinds: vec![YichenToolIdentityKind::FormalDevice],
                required_permissions: Vec::new(),
                execution_limits: Some(YichenToolExecutionLimits {
                    timeout_ms: 30_000,
                    max_result_bytes: 4_096,
                    max_concurrency: 4,
                }),
                manual_ref: "manual.video_open_network_source".to_owned(),
                provider_module: "module.standard_tools".to_owned(),
            },
            YichenToolDefinition {
                tool_id: VIDEO_PARSE_TIMED_TEXT_TOOL_ID.to_owned(),
                package_id: VIDEO_PACKAGE_ID.to_owned(),
                version: VIDEO_VERSION.to_owned(),
                display_name: "Parse subtitle and danmaku text".to_owned(),
                summary: "Parse bounded SRT, VTT, ASS, SSA, Bilibili XML, or DPlayer JSON into stable timed cues.".to_owned(),
                input_schema: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["bytes", "source_name"],
                    "properties": {
                        "bytes": {
                            "type": "array",
                            "minItems": 1,
                            "maxItems": 1_048_576,
                            "items": {"type": "integer", "minimum": 0, "maximum": 255}
                        },
                        "source_name": {"type": "string", "minLength": 1, "maxLength": 256, "pattern": "\\S"},
                        "format": {"enum": ["lrc", "srt", "vtt", "ass", "ssa", "bilibili_xml", "dplayer_json"]}
                    }
                }),
                output_schema: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["format", "cues", "metadata"],
                    "properties": {
                        "format": {"enum": ["lrc", "srt", "vtt", "ass", "ssa", "bilibili_xml", "dplayer_json"]},
                        "cues": {
                            "type": "array",
                            "maxItems": 10_000,
                            "items": timed_cue_schema
                        },
                        "metadata": {
                            "type": "object",
                            "additionalProperties": false,
                            "properties": {
                                "al": {"type": "string", "maxLength": 256},
                                "ar": {"type": "string", "maxLength": 256},
                                "au": {"type": "string", "maxLength": 256},
                                "by": {"type": "string", "maxLength": 256},
                                "re": {"type": "string", "maxLength": 256},
                                "ti": {"type": "string", "maxLength": 256},
                                "ve": {"type": "string", "maxLength": 256}
                            }
                        }
                    }
                }),
                execution_mode: YichenToolExecutionMode::FrontendOnly,
                side_effect: YichenToolSideEffect::None,
                risk: ConfirmationRisk::Routine,
                confirmation_policy: YichenToolConfirmationPolicy::NotRequired,
                workspace_scopes: vec![YichenToolWorkspaceScope::Personal],
                identity_kinds: vec![YichenToolIdentityKind::FormalDevice],
                required_permissions: Vec::new(),
                execution_limits: None,
                manual_ref: "manual.video_parse_timed_text".to_owned(),
                provider_module: "module.standard_tools".to_owned(),
            },
            YichenToolDefinition {
                tool_id: VIDEO_RELEASE_SOURCE_TOOL_ID.to_owned(),
                package_id: VIDEO_PACKAGE_ID.to_owned(),
                version: VIDEO_VERSION.to_owned(),
                display_name: "Release video source".to_owned(),
                summary: "Revoke an expiring video source when its component instance no longer needs it.".to_owned(),
                input_schema: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["component_id", "instance_id", "source_id"],
                    "properties": {
                        "component_id": namespace_schema(),
                        "instance_id": identifier_schema(),
                        "source_id": identifier_schema()
                    }
                }),
                output_schema: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["source_id", "released"],
                    "properties": {
                        "source_id": identifier_schema(),
                        "released": {"type": "boolean"}
                    }
                }),
                execution_mode: YichenToolExecutionMode::Immediate,
                side_effect: YichenToolSideEffect::None,
                risk: ConfirmationRisk::Routine,
                confirmation_policy: YichenToolConfirmationPolicy::NotRequired,
                workspace_scopes: vec![YichenToolWorkspaceScope::Personal],
                identity_kinds: vec![YichenToolIdentityKind::FormalDevice],
                required_permissions: Vec::new(),
                execution_limits: Some(YichenToolExecutionLimits {
                    timeout_ms: 5_000,
                    max_result_bytes: 1_024,
                    max_concurrency: 8,
                }),
                manual_ref: "manual.video_release_source".to_owned(),
                provider_module: "module.standard_tools".to_owned(),
            },
            YichenToolDefinition {
                tool_id: VIDEO_SET_OVERLAY_TOOL_ID.to_owned(),
                package_id: VIDEO_PACKAGE_ID.to_owned(),
                version: VIDEO_VERSION.to_owned(),
                display_name: "Configure timed-cue overlay".to_owned(),
                summary: "Show or hide the subtitle/danmaku overlay and replace its bounded cue set on the tool-owned media element.".to_owned(),
                input_schema: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["visible"],
                    "properties": {
                        "visible": {"type": "boolean"},
                        "cues": {
                            "type": "array",
                            "maxItems": 10_000,
                            "items": timed_cue_schema
                        }
                    }
                }),
                output_schema: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["accepted"],
                    "properties": {"accepted": {"type": "boolean"}}
                }),
                execution_mode: YichenToolExecutionMode::FrontendOnly,
                side_effect: YichenToolSideEffect::None,
                risk: ConfirmationRisk::Routine,
                confirmation_policy: YichenToolConfirmationPolicy::NotRequired,
                workspace_scopes: vec![YichenToolWorkspaceScope::Personal],
                identity_kinds: vec![YichenToolIdentityKind::FormalDevice],
                required_permissions: Vec::new(),
                execution_limits: None,
                manual_ref: "manual.video_set_overlay".to_owned(),
                provider_module: "module.standard_tools".to_owned(),
            },
        ],
    }
}

#[must_use]
pub fn music_package() -> YichenToolPackage {
    let source_schema = json!({
        "oneOf": [
            {
                "type": "object",
                "additionalProperties": false,
                "required": ["kind", "mime_type", "bytes"],
                "properties": {
                    "kind": {"const": "bytes"},
                    "mime_type": {
                        "type": "string",
                        "minLength": 7,
                        "maxLength": 128,
                        "pattern": "^(audio|video)/[A-Za-z0-9!#$&^_.+-]{1,96}$"
                    },
                    "display_name": {
                        "type": "string", "minLength": 1, "maxLength": 256, "pattern": "\\S"
                    },
                    "bytes": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": MEDIA_PLAYER_MAX_SOURCE_BYTES,
                        "items": {"type": "integer", "minimum": 0, "maximum": 255}
                    }
                }
            },
            {
                "type": "object",
                "additionalProperties": false,
                "required": ["kind", "source_id", "url", "mime_type", "display_name", "size_bytes"],
                "properties": {
                    "kind": {"const": "reference"},
                    "source_id": identifier_schema(),
                    "url": {"type": "string", "minLength": 1, "maxLength": 1024, "pattern": "^(https?://yichen-media\\.localhost/|yichen-media://localhost/)"},
                    "mime_type": {"type": "string", "minLength": 7, "maxLength": 128, "pattern": "^(audio|video)/[A-Za-z0-9!#$&^_.+-]{1,96}$"},
                    "display_name": {"type": "string", "minLength": 1, "maxLength": 256, "pattern": "\\S"},
                    "size_bytes": {"type": "integer", "minimum": 1, "maximum": u64::MAX}
                }
            }
        ]
    });
    let action_only_command = |action: &str| {
        json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["action"],
            "properties": {"action": {"const": action}}
        })
    };
    let command_schema = json!({
        "oneOf": [
            {
                "type": "object",
                "additionalProperties": false,
                "required": ["action", "source"],
                "properties": {
                    "action": {"const": "load"},
                    "source": source_schema
                }
            },
            action_only_command("play"),
            action_only_command("pause"),
            {
                "type": "object",
                "additionalProperties": false,
                "required": ["action", "position_seconds"],
                "properties": {
                    "action": {"const": "seek"},
                    "position_seconds": {
                        "type": "number", "minimum": 0,
                        "maximum": MEDIA_PLAYER_MAX_TIME_SECONDS
                    }
                }
            },
            {
                "type": "object",
                "additionalProperties": false,
                "required": ["action", "volume"],
                "properties": {
                    "action": {"const": "set_volume"},
                    "volume": {"type": "number", "minimum": 0, "maximum": 1}
                }
            },
            {
                "type": "object",
                "additionalProperties": false,
                "required": ["action", "muted"],
                "properties": {
                    "action": {"const": "set_muted"},
                    "muted": {"type": "boolean"}
                }
            },
            action_only_command("dispose")
        ]
    });
    let playback_output_schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": [
            "status", "current_time_seconds", "duration_seconds", "volume", "muted",
            "ended", "error"
        ],
        "properties": {
            "status": {"enum": [
                "idle", "loading", "ready", "playing", "paused", "ended", "error", "disposed"
            ]},
            "current_time_seconds": {
                "type": "number", "minimum": 0,
                "maximum": MEDIA_PLAYER_MAX_TIME_SECONDS
            },
            "duration_seconds": nullable_schema(json!({
                "type": "number", "minimum": 0,
                "maximum": MEDIA_PLAYER_MAX_TIME_SECONDS
            })),
            "volume": {"type": "number", "minimum": 0, "maximum": 1},
            "muted": {"type": "boolean"},
            "ended": {"type": "boolean"},
            "error": nullable_schema(json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["code", "message"],
                "properties": {
                    "code": {"type": "string", "minLength": 1, "maxLength": 128},
                    "message": {"type": "string", "minLength": 1, "maxLength": 512}
                }
            }))
        }
    });
    YichenToolPackage {
        package_id: MUSIC_PACKAGE_ID.to_owned(),
        version: MUSIC_VERSION.to_owned(),
        display_name: "Music player tool".to_owned(),
        summary: "Integrated audio playback, local/network sources, lyrics parsing, and lyric sync helpers for authored components."
            .to_owned(),
        manual_ref: "manual.music".to_owned(),
        provider_module: "module.standard_tools".to_owned(),
        tools: vec![
            YichenToolDefinition {
                tool_id: MUSIC_CONTROL_TOOL_ID.to_owned(),
                package_id: MUSIC_PACKAGE_ID.to_owned(),
                version: MUSIC_VERSION.to_owned(),
                display_name: "Control audio playback".to_owned(),
                summary: "Load one authorized audio source and control playback through the tool-owned media element.".to_owned(),
                input_schema: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["command"],
                    "properties": {"command": command_schema}
                }),
                output_schema: playback_output_schema,
                execution_mode: YichenToolExecutionMode::FrontendOnly,
                side_effect: YichenToolSideEffect::None,
                risk: ConfirmationRisk::Routine,
                confirmation_policy: YichenToolConfirmationPolicy::NotRequired,
                workspace_scopes: vec![YichenToolWorkspaceScope::Personal],
                identity_kinds: vec![YichenToolIdentityKind::FormalDevice],
                required_permissions: Vec::new(),
                execution_limits: None,
                manual_ref: "manual.music_control_playback".to_owned(),
                provider_module: "module.standard_tools".to_owned(),
            },
            YichenToolDefinition {
                tool_id: MUSIC_OPEN_LOCAL_TOOL_ID.to_owned(),
                package_id: MUSIC_PACKAGE_ID.to_owned(),
                version: MUSIC_VERSION.to_owned(),
                display_name: "Open local music source".to_owned(),
                summary: "Issue an expiring, component-authorized playback URL for an opaque user-selected audio file reference.".to_owned(),
                input_schema: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["component_id", "instance_id", "reference_id", "display_name", "mime_type"],
                    "properties": {
                        "component_id": namespace_schema(),
                        "instance_id": identifier_schema(),
                        "reference_id": identifier_schema(),
                        "display_name": {"type": "string", "minLength": 1, "maxLength": 256, "pattern": "\\S"},
                        "mime_type": {"type": "string", "minLength": 7, "maxLength": 128, "pattern": "^audio/[A-Za-z0-9!#$&^_.+-]{1,96}$"}
                    }
                }),
                output_schema: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["source_id", "url", "content_fingerprint", "display_name", "mime_type", "size_bytes", "expires_at_unix_ms"],
                    "properties": {
                        "source_id": identifier_schema(),
                        "url": {"type": "string", "minLength": 1, "maxLength": 1024, "pattern": "^(https?://yichen-media\\.localhost/|yichen-media://localhost/)"},
                        "content_fingerprint": {"type": ["string", "null"], "pattern": "^[0-9a-f]{64}$"},
                        "display_name": {"type": "string", "minLength": 1, "maxLength": 256, "pattern": "\\S"},
                        "mime_type": {"type": "string", "minLength": 7, "maxLength": 128, "pattern": "^audio/[A-Za-z0-9!#$&^_.+-]{1,96}$"},
                        "size_bytes": {"type": "integer", "minimum": 1, "maximum": u64::MAX},
                        "expires_at_unix_ms": {"type": "integer", "minimum": 1, "maximum": u64::MAX}
                    }
                }),
                execution_mode: YichenToolExecutionMode::Immediate,
                side_effect: YichenToolSideEffect::Read,
                risk: ConfirmationRisk::Routine,
                confirmation_policy: YichenToolConfirmationPolicy::NotRequired,
                workspace_scopes: vec![YichenToolWorkspaceScope::Personal],
                identity_kinds: vec![YichenToolIdentityKind::FormalDevice],
                required_permissions: vec!["filesystem.user_selected.read".to_owned()],
                execution_limits: Some(YichenToolExecutionLimits {
                    timeout_ms: 5_000,
                    max_result_bytes: 4_096,
                    max_concurrency: 8,
                }),
                manual_ref: "manual.music_open_local_source".to_owned(),
                provider_module: "module.standard_tools".to_owned(),
            },
            YichenToolDefinition {
                tool_id: MUSIC_OPEN_NETWORK_TOOL_ID.to_owned(),
                package_id: MUSIC_PACKAGE_ID.to_owned(),
                version: MUSIC_VERSION.to_owned(),
                display_name: "Open managed network music".to_owned(),
                summary: "Resolve a host-registered network music token into an expiring managed playback URL without exposing the upstream URL or credentials.".to_owned(),
                input_schema: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["component_id", "instance_id", "provider_id", "provider_ref", "display_name", "mime_type"],
                    "properties": {
                        "component_id": namespace_schema(),
                        "instance_id": identifier_schema(),
                        "provider_id": {"type": "string", "minLength": 1, "maxLength": 64, "pattern": "^[a-z0-9_]+$"},
                        "provider_ref": {"type": "string", "minLength": 1, "maxLength": 512, "pattern": "^[A-Za-z0-9._:-]+$"},
                        "display_name": {"type": "string", "minLength": 1, "maxLength": 256, "pattern": "\\S"},
                        "mime_type": {"type": "string", "minLength": 7, "maxLength": 128, "pattern": "^audio/[A-Za-z0-9!#$&^_.+-]{1,96}$"}
                    }
                }),
                output_schema: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["source_id", "url", "display_name", "mime_type", "size_bytes", "expires_at_unix_ms"],
                    "properties": {
                        "source_id": identifier_schema(),
                        "url": {"type": "string", "minLength": 1, "maxLength": 1024, "pattern": "^(https?://yichen-media\\.localhost/|yichen-media://localhost/)"},
                        "display_name": {"type": "string", "minLength": 1, "maxLength": 256, "pattern": "\\S"},
                        "mime_type": {"type": "string", "minLength": 7, "maxLength": 128, "pattern": "^audio/[A-Za-z0-9!#$&^_.+-]{1,96}$"},
                        "size_bytes": {"type": "integer", "minimum": 1, "maximum": u64::MAX},
                        "expires_at_unix_ms": {"type": "integer", "minimum": 1, "maximum": u64::MAX}
                    }
                }),
                execution_mode: YichenToolExecutionMode::Immediate,
                side_effect: YichenToolSideEffect::Read,
                risk: ConfirmationRisk::Routine,
                confirmation_policy: YichenToolConfirmationPolicy::NotRequired,
                workspace_scopes: vec![YichenToolWorkspaceScope::Personal],
                identity_kinds: vec![YichenToolIdentityKind::FormalDevice],
                required_permissions: Vec::new(),
                execution_limits: Some(YichenToolExecutionLimits {
                    timeout_ms: 30_000,
                    max_result_bytes: 4_096,
                    max_concurrency: 4,
                }),
                manual_ref: "manual.music_open_network_source".to_owned(),
                provider_module: "module.standard_tools".to_owned(),
            },
            YichenToolDefinition {
                tool_id: MUSIC_PARSE_LYRICS_TOOL_ID.to_owned(),
                package_id: MUSIC_PACKAGE_ID.to_owned(),
                version: MUSIC_VERSION.to_owned(),
                display_name: "Parse lyrics text".to_owned(),
                summary: "Parse bounded LRC, SRT, or WebVTT lyrics into stable timed cues.".to_owned(),
                input_schema: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["bytes", "source_name"],
                    "properties": {
                        "bytes": {
                            "type": "array",
                            "minItems": 1,
                            "maxItems": 1_048_576,
                            "items": {"type": "integer", "minimum": 0, "maximum": 255}
                        },
                        "source_name": {"type": "string", "minLength": 1, "maxLength": 256, "pattern": "\\S"},
                        "format": {"enum": ["lrc", "srt", "vtt"]}
                    }
                }),
                output_schema: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["format", "cues", "metadata"],
                    "properties": {
                        "format": {"enum": ["lrc", "srt", "vtt"]},
                        "cues": {
                            "type": "array",
                            "maxItems": 10_000,
                            "items": {
                                "type": "object",
                                "additionalProperties": false,
                                "required": ["id", "start_ms", "end_ms", "text"],
                                "properties": {
                                    "id": {"type": "string", "minLength": 1, "maxLength": 128},
                                    "start_ms": {"type": "integer", "minimum": 0, "maximum": 604_800_000},
                                    "end_ms": nullable_schema(json!({"type": "integer", "minimum": 0, "maximum": 604_800_000})),
                                    "text": {"type": "string", "minLength": 1, "maxLength": 2_048}
                                }
                            }
                        },
                        "metadata": {
                            "type": "object",
                            "additionalProperties": false,
                            "properties": {
                                "al": {"type": "string", "maxLength": 256},
                                "ar": {"type": "string", "maxLength": 256},
                                "au": {"type": "string", "maxLength": 256},
                                "by": {"type": "string", "maxLength": 256},
                                "re": {"type": "string", "maxLength": 256},
                                "ti": {"type": "string", "maxLength": 256},
                                "ve": {"type": "string", "maxLength": 256}
                            }
                        }
                    }
                }),
                execution_mode: YichenToolExecutionMode::FrontendOnly,
                side_effect: YichenToolSideEffect::None,
                risk: ConfirmationRisk::Routine,
                confirmation_policy: YichenToolConfirmationPolicy::NotRequired,
                workspace_scopes: vec![YichenToolWorkspaceScope::Personal],
                identity_kinds: vec![YichenToolIdentityKind::FormalDevice],
                required_permissions: Vec::new(),
                execution_limits: None,
                manual_ref: "manual.music_parse_lyrics".to_owned(),
                provider_module: "module.standard_tools".to_owned(),
            },
            YichenToolDefinition {
                tool_id: MUSIC_RELEASE_SOURCE_TOOL_ID.to_owned(),
                package_id: MUSIC_PACKAGE_ID.to_owned(),
                version: MUSIC_VERSION.to_owned(),
                display_name: "Release music source".to_owned(),
                summary: "Revoke an expiring music source when its component instance no longer needs it.".to_owned(),
                input_schema: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["component_id", "instance_id", "source_id"],
                    "properties": {
                        "component_id": namespace_schema(),
                        "instance_id": identifier_schema(),
                        "source_id": identifier_schema()
                    }
                }),
                output_schema: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["source_id", "released"],
                    "properties": {
                        "source_id": identifier_schema(),
                        "released": {"type": "boolean"}
                    }
                }),
                execution_mode: YichenToolExecutionMode::Immediate,
                side_effect: YichenToolSideEffect::None,
                risk: ConfirmationRisk::Routine,
                confirmation_policy: YichenToolConfirmationPolicy::NotRequired,
                workspace_scopes: vec![YichenToolWorkspaceScope::Personal],
                identity_kinds: vec![YichenToolIdentityKind::FormalDevice],
                required_permissions: Vec::new(),
                execution_limits: Some(YichenToolExecutionLimits {
                    timeout_ms: 5_000,
                    max_result_bytes: 1_024,
                    max_concurrency: 8,
                }),
                manual_ref: "manual.music_release_source".to_owned(),
                provider_module: "module.standard_tools".to_owned(),
            },
            YichenToolDefinition {
                tool_id: MUSIC_SYNC_LYRICS_TOOL_ID.to_owned(),
                package_id: MUSIC_PACKAGE_ID.to_owned(),
                version: MUSIC_VERSION.to_owned(),
                display_name: "Sync lyrics cue".to_owned(),
                summary: "Resolve the active lyric cue for a playback position without mutating media state.".to_owned(),
                input_schema: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["position_ms"],
                    "properties": {
                        "position_ms": {"type": "integer", "minimum": 0, "maximum": 604_800_000}
                    }
                }),
                output_schema: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["cue"],
                    "properties": {
                        "cue": nullable_schema(json!({
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["id", "start_ms", "end_ms", "text"],
                            "properties": {
                                "id": {"type": "string", "minLength": 1, "maxLength": 128},
                                "start_ms": {"type": "integer", "minimum": 0, "maximum": 604_800_000},
                                "end_ms": nullable_schema(json!({"type": "integer", "minimum": 0, "maximum": 604_800_000})),
                                "text": {"type": "string", "minLength": 1, "maxLength": 2_048}
                            }
                        }))
                    }
                }),
                execution_mode: YichenToolExecutionMode::FrontendOnly,
                side_effect: YichenToolSideEffect::None,
                risk: ConfirmationRisk::Routine,
                confirmation_policy: YichenToolConfirmationPolicy::NotRequired,
                workspace_scopes: vec![YichenToolWorkspaceScope::Personal],
                identity_kinds: vec![YichenToolIdentityKind::FormalDevice],
                required_permissions: Vec::new(),
                execution_limits: None,
                manual_ref: "manual.music_sync_lyrics".to_owned(),
                provider_module: "module.standard_tools".to_owned(),
            },
        ],
    }
}

#[must_use]
pub fn system_file_picker_package() -> YichenToolPackage {
    let request_schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["request_id", "mode", "multiple", "recursive", "title", "filters", "purpose"],
        "properties": {
            "request_id": identifier_schema(),
            "mode": {"enum": ["files", "directories"]},
            "multiple": {"type": "boolean"},
            "recursive": {"type": "boolean"},
            "title": nullable_schema(json!({
                "type": "string", "minLength": 1, "maxLength": 128, "pattern": "\\S"
            })),
            "filters": {
                "type": "array",
                "maxItems": 16,
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["name", "extensions"],
                    "properties": {
                        "name": {"type": "string", "minLength": 1, "maxLength": 64, "pattern": "\\S"},
                        "extensions": {
                            "type": "array",
                            "minItems": 1,
                            "maxItems": 32,
                            "uniqueItems": true,
                            "items": {"type": "string", "pattern": "^[A-Za-z0-9]{1,24}$"}
                        }
                    }
                }
            },
            "purpose": namespace_schema()
        }
    });
    let selection_schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["request_id", "status", "selection_id", "items", "expires_at_unix_ms"],
        "properties": {
            "request_id": identifier_schema(),
            "status": {"enum": ["selected", "cancelled"]},
            "selection_id": nullable_schema(identifier_schema()),
            "items": {
                "type": "array",
                "maxItems": SYSTEM_FILE_PICKER_MAX_ITEMS,
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["item_ref", "display_name", "kind"],
                    "properties": {
                        "item_ref": identifier_schema(),
                        "display_name": {"type": "string", "minLength": 1, "maxLength": 255, "pattern": "\\S"},
                        "kind": {"enum": ["file", "directory"]}
                    }
                }
            },
            "expires_at_unix_ms": nullable_schema(json!({
                "type": "integer", "minimum": 0, "maximum": u64::MAX
            }))
        }
    });
    let mut package = YichenToolPackage {
        package_id: SYSTEM_FILE_PICKER_PACKAGE_ID.to_owned(),
        version: SYSTEM_FILE_PICKER_VERSION.to_owned(),
        display_name: "System file picker".to_owned(),
        summary: "Select files or folders through the operating system dialog.".to_owned(),
        manual_ref: "manual.system_file_picker".to_owned(),
        provider_module: "module.standard_tools".to_owned(),
        tools: vec![
            YichenToolDefinition {
                tool_id: SYSTEM_FILE_PICKER_PREPARE_ASSET_TOOL_ID.to_owned(),
                package_id: SYSTEM_FILE_PICKER_PACKAGE_ID.to_owned(),
                version: SYSTEM_FILE_PICKER_VERSION.to_owned(),
                display_name: "Prepare Workbench asset reference".to_owned(),
                summary: "Freeze a host-authorized caller-owned file selection into an opaque Workbench asset binding without exposing bytes or paths.".to_owned(),
                input_schema: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["asset_id", "item_ref"],
                    "properties": {
                        "asset_id": identifier_schema(),
                        "item_ref": identifier_schema()
                    }
                }),
                output_schema: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["asset_id", "handle"],
                    "properties": {
                        "asset_id": identifier_schema(),
                        "handle": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": [
                                "handle_id", "kind", "mime_type", "display_name",
                                "size_bytes", "sha256", "expires_at_unix_ms"
                            ],
                            "properties": {
                                "handle_id": identifier_schema(),
                                "kind": {"enum": ["image", "audio", "video", "file"]},
                                "mime_type": {"type": "string", "minLength": 3, "maxLength": 127, "pattern": "^[^\\s/]+/[^\\s/]+$"},
                                "display_name": {"type": "string", "minLength": 1, "maxLength": 256},
                                "size_bytes": {"type": "integer", "minimum": 1, "maximum": 536870912},
                                "sha256": {"type": "string", "pattern": "^[0-9a-f]{64}$"},
                                "expires_at_unix_ms": {"type": "integer", "minimum": 1, "maximum": u64::MAX}
                            }
                        }
                    }
                }),
                execution_mode: YichenToolExecutionMode::Immediate,
                side_effect: YichenToolSideEffect::Read,
                risk: ConfirmationRisk::Routine,
                confirmation_policy: YichenToolConfirmationPolicy::NotRequired,
                workspace_scopes: vec![YichenToolWorkspaceScope::Personal],
                identity_kinds: vec![YichenToolIdentityKind::FormalDevice],
                required_permissions: vec!["filesystem.user_selected.read".to_owned()],
                execution_limits: Some(YichenToolExecutionLimits {
                    timeout_ms: 300_000,
                    max_result_bytes: 4_096,
                    max_concurrency: 2,
                }),
                manual_ref: "manual.system_file_picker_prepare_asset_reference".to_owned(),
                provider_module: "module.standard_tools".to_owned(),
            },
            YichenToolDefinition {
                tool_id: SYSTEM_FILE_PICKER_ENUMERATE_TOOL_ID.to_owned(),
                package_id: SYSTEM_FILE_PICKER_PACKAGE_ID.to_owned(),
                version: SYSTEM_FILE_PICKER_VERSION.to_owned(),
                display_name: "Enumerate selected directory".to_owned(),
                summary: "Return bounded opaque references for matching files below an explicitly selected directory without exposing absolute paths.".to_owned(),
                input_schema: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["directory_ref", "recursive", "extensions", "max_items"],
                    "properties": {
                        "directory_ref": identifier_schema(),
                        "recursive": {"type": "boolean"},
                        "extensions": {
                            "type": "array",
                            "minItems": 1,
                            "maxItems": 32,
                            "uniqueItems": true,
                            "items": {"type": "string", "pattern": "^[a-z0-9]{1,24}$"}
                        },
                        "max_items": {
                            "type": "integer",
                            "minimum": 1,
                            "maximum": SYSTEM_FILE_PICKER_MAX_ENUMERATED_ITEMS
                        }
                    }
                }),
                output_schema: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["directory_ref", "items", "truncated"],
                    "properties": {
                        "directory_ref": identifier_schema(),
                        "items": {
                            "type": "array",
                            "maxItems": SYSTEM_FILE_PICKER_MAX_ENUMERATED_ITEMS,
                            "items": {
                                "type": "object",
                                "additionalProperties": false,
                                "required": ["item_ref", "display_name", "kind", "relative_display_path", "size_bytes"],
                                "properties": {
                                    "item_ref": identifier_schema(),
                                    "display_name": {"type": "string", "minLength": 1, "maxLength": 255, "pattern": "\\S"},
                                    "kind": {"const": "file"},
                                    "relative_display_path": {"type": "string", "minLength": 1, "maxLength": 1024, "pattern": "^[^\\\\/].*"},
                                    "size_bytes": {"type": "integer", "minimum": 0, "maximum": u64::MAX}
                                }
                            }
                        },
                        "truncated": {"type": "boolean"}
                    }
                }),
                execution_mode: YichenToolExecutionMode::Immediate,
                side_effect: YichenToolSideEffect::Read,
                risk: ConfirmationRisk::Routine,
                confirmation_policy: YichenToolConfirmationPolicy::NotRequired,
                workspace_scopes: vec![YichenToolWorkspaceScope::Personal],
                identity_kinds: vec![YichenToolIdentityKind::FormalDevice],
                required_permissions: vec!["filesystem.user_selected.read".to_owned()],
                execution_limits: Some(YichenToolExecutionLimits {
                    timeout_ms: 30_000,
                    max_result_bytes: 1_048_576,
                    max_concurrency: 2,
                }),
                manual_ref: "manual.system_file_picker_enumerate".to_owned(),
                provider_module: "module.standard_tools".to_owned(),
            },
            YichenToolDefinition {
                tool_id: SYSTEM_FILE_PICKER_RELEASE_TOOL_ID.to_owned(),
                package_id: SYSTEM_FILE_PICKER_PACKAGE_ID.to_owned(),
                version: SYSTEM_FILE_PICKER_VERSION.to_owned(),
                display_name: "Release selected file references".to_owned(),
                summary: "Revoke a bounded batch of opaque references owned by the calling component instance.".to_owned(),
                input_schema: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["item_refs"],
                    "properties": {
                        "item_refs": {
                            "type": "array",
                            "minItems": 1,
                            "maxItems": SYSTEM_FILE_PICKER_MAX_ENUMERATED_ITEMS,
                            "uniqueItems": true,
                            "items": identifier_schema()
                        }
                    }
                }),
                output_schema: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["released_item_refs"],
                    "properties": {
                        "released_item_refs": {
                            "type": "array",
                            "maxItems": SYSTEM_FILE_PICKER_MAX_ENUMERATED_ITEMS,
                            "uniqueItems": true,
                            "items": identifier_schema()
                        }
                    }
                }),
                execution_mode: YichenToolExecutionMode::Immediate,
                side_effect: YichenToolSideEffect::None,
                risk: ConfirmationRisk::Routine,
                confirmation_policy: YichenToolConfirmationPolicy::NotRequired,
                workspace_scopes: vec![
                    YichenToolWorkspaceScope::Personal,
                    YichenToolWorkspaceScope::Server,
                ],
                identity_kinds: vec![
                    YichenToolIdentityKind::FormalDevice,
                    YichenToolIdentityKind::Temporary,
                ],
                required_permissions: vec!["filesystem.user_selected.read".to_owned()],
                execution_limits: Some(YichenToolExecutionLimits {
                    timeout_ms: 10_000,
                    max_result_bytes: 131_072,
                    max_concurrency: 4,
                }),
                manual_ref: "manual.system_file_picker_release".to_owned(),
                provider_module: "module.standard_tools".to_owned(),
            },
            YichenToolDefinition {
                tool_id: SYSTEM_FILE_PICKER_RENEW_TOOL_ID.to_owned(),
                package_id: SYSTEM_FILE_PICKER_PACKAGE_ID.to_owned(),
                version: SYSTEM_FILE_PICKER_VERSION.to_owned(),
                display_name: "Renew selected file references".to_owned(),
                summary: "Extend a bounded component-owned reference batch without widening its path or capabilities.".to_owned(),
                input_schema: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["item_refs"],
                    "properties": {
                        "item_refs": {
                            "type": "array",
                            "minItems": 1,
                            "maxItems": SYSTEM_FILE_PICKER_MAX_ENUMERATED_ITEMS,
                            "uniqueItems": true,
                            "items": identifier_schema()
                        }
                    }
                }),
                output_schema: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["renewed_item_refs", "expires_at_unix_ms"],
                    "properties": {
                        "renewed_item_refs": {
                            "type": "array",
                            "minItems": 1,
                            "maxItems": SYSTEM_FILE_PICKER_MAX_ENUMERATED_ITEMS,
                            "uniqueItems": true,
                            "items": identifier_schema()
                        },
                        "expires_at_unix_ms": {
                            "type": "integer",
                            "minimum": 1,
                            "maximum": u64::MAX
                        }
                    }
                }),
                execution_mode: YichenToolExecutionMode::Immediate,
                side_effect: YichenToolSideEffect::None,
                risk: ConfirmationRisk::Routine,
                confirmation_policy: YichenToolConfirmationPolicy::NotRequired,
                workspace_scopes: vec![
                    YichenToolWorkspaceScope::Personal,
                    YichenToolWorkspaceScope::Server,
                ],
                identity_kinds: vec![
                    YichenToolIdentityKind::FormalDevice,
                    YichenToolIdentityKind::Temporary,
                ],
                required_permissions: vec!["filesystem.user_selected.read".to_owned()],
                execution_limits: Some(YichenToolExecutionLimits {
                    timeout_ms: 10_000,
                    max_result_bytes: 131_072,
                    max_concurrency: 4,
                }),
                manual_ref: "manual.system_file_picker_renew".to_owned(),
                provider_module: "module.standard_tools".to_owned(),
            },
            YichenToolDefinition {
                tool_id: SYSTEM_FILE_PICKER_READ_TOOL_ID.to_owned(),
                package_id: SYSTEM_FILE_PICKER_PACKAGE_ID.to_owned(),
                version: SYSTEM_FILE_PICKER_VERSION.to_owned(),
                display_name: "Read selected file".to_owned(),
                summary: "Read one bounded chunk through an unexpired opaque user-selection reference."
                    .to_owned(),
                input_schema: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["reference_id", "offset", "max_bytes"],
                    "properties": {
                        "reference_id": identifier_schema(),
                        "offset": {"type": "integer", "minimum": 0, "maximum": u64::MAX},
                        "max_bytes": {"type": "integer", "minimum": 1, "maximum": 1048576}
                    }
                }),
                output_schema: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["reference_id", "offset", "bytes", "end_of_file"],
                    "properties": {
                        "reference_id": identifier_schema(),
                        "offset": {"type": "integer", "minimum": 0, "maximum": u64::MAX},
                        "bytes": {"type": "array", "maxItems": 1048576, "items": {"type": "integer", "minimum": 0, "maximum": 255}},
                        "end_of_file": {"type": "boolean"}
                    }
                }),
                execution_mode: YichenToolExecutionMode::Immediate,
                side_effect: YichenToolSideEffect::Read,
                risk: ConfirmationRisk::Routine,
                confirmation_policy: YichenToolConfirmationPolicy::NotRequired,
                workspace_scopes: vec![YichenToolWorkspaceScope::Personal],
                identity_kinds: vec![YichenToolIdentityKind::FormalDevice],
                required_permissions: vec!["filesystem.user_selected.read".to_owned()],
                execution_limits: Some(YichenToolExecutionLimits {
                    timeout_ms: 10_000,
                    max_result_bytes: 1_048_576,
                    max_concurrency: 4,
                }),
                manual_ref: "manual.system_file_picker_read".to_owned(),
                provider_module: "module.standard_tools".to_owned(),
            },
            YichenToolDefinition {
                tool_id: SYSTEM_FILE_PICKER_SAVE_TOOL_ID.to_owned(),
                package_id: SYSTEM_FILE_PICKER_PACKAGE_ID.to_owned(),
                version: SYSTEM_FILE_PICKER_VERSION.to_owned(),
                display_name: "Save file as".to_owned(),
                summary: "Open the operating-system Save As dialog and transactionally commit one bounded byte payload to the user-selected file, with best-effort rollback on replacement failure.".to_owned(),
                input_schema: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["suggested_name", "format", "mime_type", "bytes"],
                    "properties": {
                        "suggested_name": {
                            "type": "string",
                            "minLength": 1,
                            "maxLength": 256,
                            "pattern": "^[^<>:\"/\\\\|?*\\u0000-\\u001f]+$"
                        },
                        "format": {"type": "string", "pattern": "^[a-z0-9]{1,24}$"},
                        "mime_type": {"type": "string", "minLength": 3, "maxLength": 128},
                        "bytes": {
                            "type": "array",
                            "maxItems": SYSTEM_SAVE_FILE_MAX_BYTES,
                            "items": {"type": "integer", "minimum": 0, "maximum": 255}
                        }
                    }
                }),
                output_schema: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["status", "display_name", "size_bytes", "failure", "message_key"],
                    "properties": {
                        "status": {"enum": ["saved", "cancelled", "failed"]},
                        "display_name": nullable_schema(json!({
                            "type": "string", "minLength": 1, "maxLength": 256
                        })),
                        "size_bytes": nullable_schema(json!({
                            "type": "integer", "minimum": 0, "maximum": SYSTEM_SAVE_FILE_MAX_BYTES
                        })),
                        "failure": {"enum": ["target_invalid", "write_failed", null]},
                        "message_key": namespace_schema()
                    }
                }),
                execution_mode: YichenToolExecutionMode::Immediate,
                side_effect: YichenToolSideEffect::FileMutation,
                risk: ConfirmationRisk::Consequential,
                confirmation_policy: YichenToolConfirmationPolicy::NotRequired,
                workspace_scopes: vec![YichenToolWorkspaceScope::Personal],
                identity_kinds: vec![YichenToolIdentityKind::FormalDevice],
                required_permissions: vec!["filesystem.user_selected.write".to_owned()],
                execution_limits: Some(YichenToolExecutionLimits {
                    timeout_ms: 300_000,
                    max_result_bytes: 4_096,
                    max_concurrency: 4,
                }),
                manual_ref: "manual.system_file_picker_save_destination".to_owned(),
                provider_module: "module.standard_tools".to_owned(),
            },
            YichenToolDefinition {
                tool_id: SYSTEM_FILE_PICKER_TOOL_ID.to_owned(),
                package_id: SYSTEM_FILE_PICKER_PACKAGE_ID.to_owned(),
                version: SYSTEM_FILE_PICKER_VERSION.to_owned(),
                display_name: "Select files or folders".to_owned(),
                summary: "Return temporary opaque references for an explicit system selection."
                    .to_owned(),
                input_schema: request_schema,
                output_schema: selection_schema,
                execution_mode: YichenToolExecutionMode::FrontendOnly,
                side_effect: YichenToolSideEffect::None,
                risk: ConfirmationRisk::Routine,
                confirmation_policy: YichenToolConfirmationPolicy::NotRequired,
                workspace_scopes: vec![
                    YichenToolWorkspaceScope::Personal,
                    YichenToolWorkspaceScope::Server,
                ],
                identity_kinds: vec![
                    YichenToolIdentityKind::FormalDevice,
                    YichenToolIdentityKind::Temporary,
                ],
                required_permissions: Vec::new(),
                execution_limits: None,
                manual_ref: "manual.system_file_picker_select".to_owned(),
                provider_module: "module.standard_tools".to_owned(),
            },
        ],
    };
    // Both save modes share the same bounded payload contract. Automatic
    // resource exports are local-only and require a separate caller grant.
    let mut resource_save = package.tools.iter()
        .find(|tool| tool.tool_id == SYSTEM_FILE_PICKER_SAVE_TOOL_ID)
        .expect("Save As definition").clone();
    resource_save.tool_id = SYSTEM_FILE_PICKER_RESOURCE_SAVE_TOOL_ID.to_owned();
    resource_save.display_name = "Save resource file".to_owned();
    resource_save.summary = "Save one complete immutable export beneath the authenticated actor and producer in the installation resource-data folder; never overwrite external edits or accept a caller path.".to_owned();
    resource_save.output_schema = json!({
        "type": "object", "additionalProperties": false,
        "required": ["file", "relative_path", "sha256"],
        "properties": {
            "file": resource_save.output_schema,
            "relative_path": {"type": "string", "minLength": 1, "maxLength": 1024},
            "sha256": {"type": "string", "pattern": "^[a-f0-9]{64}$"}
        }
    });
    resource_save.required_permissions = vec!["filesystem.resource_data.write".to_owned()];
    resource_save.manual_ref = "manual.system_file_picker_resource_save".to_owned();
    package.tools.push(resource_save);
    package
        .tools
        .sort_by(|left, right| left.tool_id.cmp(&right.tool_id));
    package
}

/// Canonical host subset for non-frontend modules that already received an
/// actor-owned opaque file reference through the host picker flow. The atomic
/// definition is selected from the full package so its schema cannot drift.
#[must_use]
pub fn system_file_picker_asset_ingress_package(provider_module: &str) -> YichenToolPackage {
    let mut package = system_file_picker_package();
    package
        .tools
        .retain(|tool| tool.tool_id == SYSTEM_FILE_PICKER_PREPARE_ASSET_TOOL_ID);
    package.summary =
        "Prepare host-authorized managed file references for Workbench input.".to_owned();
    package.provider_module = provider_module.to_owned();
    for tool in &mut package.tools {
        tool.provider_module = provider_module.to_owned();
    }
    package
}

#[must_use]
pub fn collection_package() -> YichenToolPackage {
    let input_schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["contract_version", "definition", "query", "result"],
        "properties": {
            "contract_version": {"const": COLLECTION_CONTRACT_VERSION},
            "definition": collection_view_definition_schema(),
            "query": collection_query_schema(),
            "result": collection_query_result_schema()
        }
    });
    let output_schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["selected_item_ids", "next_query"],
        "properties": {
            "selected_item_ids": {
                "type": "array",
                "maxItems": COLLECTION_QUERY_MAX_PAGE_SIZE,
                "uniqueItems": true,
                "items": identifier_schema()
            },
            "next_query": nullable_schema(collection_query_schema())
        }
    });
    YichenToolPackage {
        package_id: COLLECTION_PACKAGE_ID.to_owned(),
        version: COLLECTION_VERSION.to_owned(),
        display_name: "Collection views".to_owned(),
        summary: "Paged list, table, and lazy tree presentation contracts.".to_owned(),
        manual_ref: "manual.collection".to_owned(),
        provider_module: "module.standard_tools".to_owned(),
        tools: vec![YichenToolDefinition {
            tool_id: COLLECTION_TOOL_ID.to_owned(),
            package_id: COLLECTION_PACKAGE_ID.to_owned(),
            version: COLLECTION_VERSION.to_owned(),
            display_name: "Render collection".to_owned(),
            summary: "Render one bounded collection page and emit explicit query changes."
                .to_owned(),
            input_schema,
            output_schema,
            execution_mode: YichenToolExecutionMode::FrontendOnly,
            side_effect: YichenToolSideEffect::None,
            risk: ConfirmationRisk::Routine,
            confirmation_policy: YichenToolConfirmationPolicy::NotRequired,
            workspace_scopes: vec![
                YichenToolWorkspaceScope::Personal,
                YichenToolWorkspaceScope::Server,
            ],
            identity_kinds: vec![
                YichenToolIdentityKind::FormalDevice,
                YichenToolIdentityKind::Temporary,
            ],
            required_permissions: Vec::new(),
            execution_limits: None,
            manual_ref: "manual.collection_render".to_owned(),
            provider_module: "module.standard_tools".to_owned(),
        }],
    }
}

#[must_use]
pub fn operation_feedback_package() -> YichenToolPackage {
    let confirmation_schema = json!({
        "type": "object",
        "required": ["risk", "title", "summary", "details", "binding"],
        "additionalProperties": false,
        "properties": {
            "risk": {"enum": ["consequential", "destructive"]},
            "title": {"type": "string", "minLength": 1, "maxLength": 128},
            "summary": {"type": "string", "minLength": 1, "maxLength": 512},
            "details": {
                "type": "array",
                "maxItems": 16,
                "items": {"type": "string", "minLength": 1, "maxLength": 512, "pattern": "\\S"}
            },
            "binding": confirmation_binding_schema()
        }
    });
    let error_schema = json!({
        "type": "object",
        "required": ["error"],
        "additionalProperties": false,
        "properties": {"error": error_envelope_schema()}
    });
    let task_schema = json!({
        "type": "object",
        "required": ["task"],
        "additionalProperties": false,
        "properties": {"task": task_envelope_schema()}
    });
    let event_schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["action"],
        "properties": {
            "action": {"enum": ["none", "cancel", "confirm", "retry"]}
        }
    });
    let tools = [
        (
            OPERATION_FEEDBACK_CONFIRMATION_TOOL_ID,
            "Show confirmation",
            "Present an immutable operation plan and return the explicit decision.",
            confirmation_schema,
        ),
        (
            OPERATION_FEEDBACK_FORM_TOOL_ID,
            "Show form validation",
            "Map structured field errors to a standard form summary.",
            error_schema,
        ),
        (
            OPERATION_FEEDBACK_TASK_TOOL_ID,
            "Show task progress",
            "Present bounded task state, progress, failure, and retry availability.",
            task_schema,
        ),
    ]
    .into_iter()
    .map(
        |(tool_id, display_name, summary, input_schema)| YichenToolDefinition {
            tool_id: tool_id.to_owned(),
            package_id: OPERATION_FEEDBACK_PACKAGE_ID.to_owned(),
            version: OPERATION_FEEDBACK_VERSION.to_owned(),
            display_name: display_name.to_owned(),
            summary: summary.to_owned(),
            input_schema,
            output_schema: event_schema.clone(),
            execution_mode: YichenToolExecutionMode::FrontendOnly,
            side_effect: YichenToolSideEffect::None,
            risk: ConfirmationRisk::Routine,
            confirmation_policy: YichenToolConfirmationPolicy::NotRequired,
            workspace_scopes: vec![
                YichenToolWorkspaceScope::Personal,
                YichenToolWorkspaceScope::Server,
            ],
            identity_kinds: vec![
                YichenToolIdentityKind::FormalDevice,
                YichenToolIdentityKind::Temporary,
            ],
            required_permissions: Vec::new(),
            execution_limits: None,
            manual_ref: format!("manual.{tool_id}"),
            provider_module: "module.standard_tools".to_owned(),
        },
    )
    .collect();
    YichenToolPackage {
        package_id: OPERATION_FEEDBACK_PACKAGE_ID.to_owned(),
        version: OPERATION_FEEDBACK_VERSION.to_owned(),
        display_name: "Operation feedback".to_owned(),
        summary: "Standard form errors, confirmation, and task progress presentation.".to_owned(),
        manual_ref: "manual.operation_feedback".to_owned(),
        provider_module: "module.standard_tools".to_owned(),
        tools,
    }
}

pub fn operation_feedback_capability_from_dependency(
    dependency: &ComponentDependency,
) -> Result<OperationFeedbackCapability, StandardToolConfigurationError> {
    if dependency.kind != ComponentDependencyKind::StandardTool
        || dependency.dependency_id != OPERATION_FEEDBACK_PACKAGE_ID
    {
        return Err(StandardToolConfigurationError::new(
            StandardToolConfigurationErrorKind::WrongDependency,
        ));
    }
    let slices = dependency
        .declared_feature_slices()
        .collect::<BTreeSet<_>>();
    if slices.is_empty()
        || slices
            .iter()
            .any(|slice| !OPERATION_FEEDBACK_SLICES.contains(slice))
    {
        return Err(StandardToolConfigurationError::new(if slices.is_empty() {
            StandardToolConfigurationErrorKind::InvalidConfiguration
        } else {
            StandardToolConfigurationErrorKind::UnknownFeatureSlice
        }));
    }
    Ok(OperationFeedbackCapability {
        confirmation: slices.contains(FEEDBACK_SLICE_CONFIRMATION),
        empty: slices.contains(FEEDBACK_SLICE_EMPTY),
        error: slices.contains(FEEDBACK_SLICE_ERROR),
        form_validation: slices.contains(FEEDBACK_SLICE_FORM_VALIDATION),
        task_progress: slices.contains(FEEDBACK_SLICE_TASK_PROGRESS),
    })
}

pub fn collection_capability_from_dependency(
    dependency: &ComponentDependency,
) -> Result<CollectionCapability, StandardToolConfigurationError> {
    if dependency.kind != ComponentDependencyKind::StandardTool
        || dependency.dependency_id != COLLECTION_PACKAGE_ID
    {
        return Err(StandardToolConfigurationError::new(
            StandardToolConfigurationErrorKind::WrongDependency,
        ));
    }
    let slices = dependency
        .declared_feature_slices()
        .collect::<BTreeSet<_>>();
    if slices
        .iter()
        .any(|slice| !COLLECTION_SLICES.contains(slice))
    {
        return Err(StandardToolConfigurationError::new(
            StandardToolConfigurationErrorKind::UnknownFeatureSlice,
        ));
    }
    let view_kinds = [
        (COLLECTION_SLICE_LIST, CollectionViewKind::List),
        (COLLECTION_SLICE_TABLE, CollectionViewKind::Table),
        (COLLECTION_SLICE_TREE, CollectionViewKind::Tree),
    ]
    .into_iter()
    .filter(|(slice, _)| slices.contains(slice))
    .map(|(_, view_kind)| view_kind)
    .collect::<Vec<_>>();
    let view_kind = match view_kinds.as_slice() {
        [] => {
            return Err(StandardToolConfigurationError::new(
                StandardToolConfigurationErrorKind::MissingFormatSlice,
            ));
        }
        [view_kind] => *view_kind,
        _ => {
            return Err(StandardToolConfigurationError::new(
                StandardToolConfigurationErrorKind::MultipleFormatSlices,
            ));
        }
    };
    Ok(CollectionCapability {
        view_kind,
        search: slices.contains(COLLECTION_SLICE_SEARCH),
        filter: slices.contains(COLLECTION_SLICE_FILTER),
        sort: slices.contains(COLLECTION_SLICE_SORT),
        multi_select: slices.contains(COLLECTION_SLICE_MULTI_SELECT),
    })
}

pub fn system_file_picker_capability_from_dependency(
    dependency: &ComponentDependency,
) -> Result<SystemFilePickerCapability, StandardToolConfigurationError> {
    if dependency.kind != ComponentDependencyKind::StandardTool
        || dependency.dependency_id != SYSTEM_FILE_PICKER_PACKAGE_ID
    {
        return Err(StandardToolConfigurationError::new(
            StandardToolConfigurationErrorKind::WrongDependency,
        ));
    }
    let slices = dependency
        .declared_feature_slices()
        .collect::<BTreeSet<_>>();
    if slices
        .iter()
        .any(|slice| !SYSTEM_FILE_PICKER_SLICES.contains(slice))
    {
        return Err(StandardToolConfigurationError::new(
            StandardToolConfigurationErrorKind::UnknownFeatureSlice,
        ));
    }
    let mode = match (
        slices.contains(FILE_PICKER_SLICE_FILES),
        slices.contains(FILE_PICKER_SLICE_DIRECTORIES),
        slices.contains(FILE_PICKER_SLICE_FILES_AND_DIRECTORIES),
    ) {
        (true, false, false) => SystemFilePickerCapabilityMode::Files,
        (false, true, false) => SystemFilePickerCapabilityMode::Directories,
        (false, false, true) => SystemFilePickerCapabilityMode::FilesAndDirectories,
        (false, false, false) => {
            return Err(StandardToolConfigurationError::new(
                StandardToolConfigurationErrorKind::MissingFormatSlice,
            ));
        }
        _ => {
            return Err(StandardToolConfigurationError::new(
                StandardToolConfigurationErrorKind::MultipleFormatSlices,
            ));
        }
    };
    let recursive = slices.contains(FILE_PICKER_SLICE_RECURSIVE);
    let enumerate = slices.contains(FILE_PICKER_SLICE_ENUMERATE);
    let directory_capable = matches!(
        mode,
        SystemFilePickerCapabilityMode::Directories
            | SystemFilePickerCapabilityMode::FilesAndDirectories
    );
    if (recursive || enumerate) && !directory_capable {
        return Err(StandardToolConfigurationError::new(
            StandardToolConfigurationErrorKind::InvalidConfiguration,
        ));
    }
    Ok(SystemFilePickerCapability {
        mode,
        multiple: slices.contains(FILE_PICKER_SLICE_MULTIPLE),
        recursive,
        enumerate,
        read_bytes: slices.contains(FILE_PICKER_SLICE_READ_BYTES),
        release: slices.contains(FILE_PICKER_SLICE_RELEASE),
        renew: slices.contains(FILE_PICKER_SLICE_RENEW),
        save_destination: slices.contains(FILE_PICKER_SLICE_SAVE_DESTINATION),
    })
}

pub fn text_editor_configuration_from_dependency(
    dependency: &ComponentDependency,
    editor_id: String,
    max_content_bytes: u32,
) -> Result<TextEditorConfiguration, StandardToolConfigurationError> {
    if dependency.kind != ComponentDependencyKind::StandardTool
        || dependency.dependency_id != TEXT_EDITOR_PACKAGE_ID
    {
        return Err(StandardToolConfigurationError::new(
            StandardToolConfigurationErrorKind::WrongDependency,
        ));
    }
    let slices = dependency
        .declared_feature_slices()
        .collect::<BTreeSet<_>>();
    if slices
        .iter()
        .any(|slice| !TEXT_EDITOR_SLICES.contains(slice))
    {
        return Err(StandardToolConfigurationError::new(
            StandardToolConfigurationErrorKind::UnknownFeatureSlice,
        ));
    }
    let formats = [
        (TEXT_SLICE_PLAIN, TextEditorFormat::PlainText),
        (TEXT_SLICE_MARKDOWN, TextEditorFormat::Markdown),
        (TEXT_SLICE_RICH, TextEditorFormat::RichText),
    ]
    .into_iter()
    .filter(|(slice, _)| slices.contains(slice))
    .map(|(_, format)| format)
    .collect::<Vec<_>>();
    let format = match formats.as_slice() {
        [] => {
            return Err(StandardToolConfigurationError::new(
                StandardToolConfigurationErrorKind::MissingFormatSlice,
            ));
        }
        [format] => *format,
        _ => {
            return Err(StandardToolConfigurationError::new(
                StandardToolConfigurationErrorKind::MultipleFormatSlices,
            ));
        }
    };
    let mut enabled_features = Vec::new();
    if slices.contains(TEXT_SLICE_SELECTION) {
        enabled_features.push(TextEditorFeature::Selection);
    }
    if slices.contains(TEXT_SLICE_UNDO_REDO) {
        enabled_features.push(TextEditorFeature::UndoRedo);
    }
    if format == TextEditorFormat::Markdown {
        enabled_features.push(TextEditorFeature::MarkdownFormatting);
    }
    if format == TextEditorFormat::RichText {
        enabled_features.push(TextEditorFeature::RichTextFormatting);
    }
    for (slice, feature) in [
        (TEXT_SLICE_INLINE_CODE, TextEditorFeature::InlineCode),
        (TEXT_SLICE_LINK, TextEditorFeature::Link),
        (TEXT_SLICE_LIST, TextEditorFeature::List),
        (TEXT_SLICE_CODE_BLOCK, TextEditorFeature::CodeBlock),
        (TEXT_SLICE_TABLE, TextEditorFeature::Table),
        (TEXT_SLICE_MEDIA_IMAGE, TextEditorFeature::MediaImage),
        (TEXT_SLICE_MEDIA_GIF, TextEditorFeature::MediaGif),
        (TEXT_SLICE_MEDIA_AUDIO, TextEditorFeature::MediaAudio),
        (TEXT_SLICE_MEDIA_VIDEO, TextEditorFeature::MediaVideo),
    ] {
        if slices.contains(slice) {
            enabled_features.push(feature);
        }
    }
    enabled_features.sort();
    let configuration = TextEditorConfiguration {
        contract_version: TEXT_EDITOR_CONTRACT_VERSION,
        editor_id,
        format,
        read_only: slices.contains(TEXT_SLICE_READ_ONLY),
        enabled_features,
        max_content_bytes,
    };
    configuration.validate().map_err(|_| {
        StandardToolConfigurationError::new(
            StandardToolConfigurationErrorKind::InvalidConfiguration,
        )
    })?;
    Ok(configuration)
}

#[cfg(test)]
mod tests {
    use serde_json::Map;
    use yichen_contracts::ComponentDependencyRequirement;

    use super::*;

    fn dependency(slices: &[&str]) -> ComponentDependency {
        ComponentDependency {
            kind: ComponentDependencyKind::StandardTool,
            dependency_id: TEXT_EDITOR_PACKAGE_ID.to_owned(),
            version_requirement: "^0.2".to_owned(),
            requirement: ComponentDependencyRequirement::Required,
            feature_slices: slices.iter().map(|slice| (*slice).to_owned()).collect(),
            optional_feature_slices: Vec::new(),
        }
    }

    #[test]
    fn package_is_a_valid_frontend_only_registry_definition() {
        let package = text_editor_package();
        assert!(package.validate().is_ok());
        assert_eq!(
            package.tools[0].execution_mode,
            YichenToolExecutionMode::FrontendOnly
        );
        assert!(package.tools[0].execution_limits.is_none());
    }

    #[test]
    fn standard_package_and_component_dependency_catalogs_share_one_identity_set() {
        let packages = standard_tool_packages();
        let dependencies = standard_component_dependencies();
        assert_eq!(packages.len(), 14);
        assert_eq!(dependencies.len(), packages.len());
        for package in packages {
            package.validate().expect("valid standard package");
            let dependency = dependencies
                .iter()
                .find(|entry| entry.dependency_id == package.package_id)
                .expect("matching standard dependency");
            dependency
                .validate()
                .expect("valid dependency availability");
            assert_eq!(dependency.kind, ComponentDependencyKind::StandardTool);
            assert_eq!(dependency.version, package.version);
            assert!(dependency.enabled);
        }
    }

    #[test]
    fn authoritative_definitions_validate_optional_slices_without_faking_missing_packages() {
        let mut requirement = ComponentToolRequirement {
            package_id: MUSIC_PACKAGE_ID.to_owned(),
            version_requirement: "^0.3".to_owned(),
            requirement: ComponentDependencyRequirement::Required,
            feature_slices: vec![MUSIC_SLICE_PLAYBACK.to_owned()],
            optional_feature_slices: vec![MUSIC_SLICE_SOURCE_NETWORK.to_owned()],
        };
        assert_eq!(validate_standard_tool_feature_declarations(&[requirement.clone()]), Ok(()));
        requirement.optional_feature_slices = vec!["music.unknown".to_owned()];
        assert_eq!(validate_standard_tool_feature_declarations(&[requirement.clone()]),
            Err("standard_tool.feature_slice_unknown"));
        requirement.package_id = "unregistered.package".to_owned();
        assert_eq!(validate_standard_tool_feature_declarations(&[requirement]), Ok(()));
        let mut legacy = ComponentToolRequirement {
            package_id: LLM_WORKBENCH_LEGACY_PACKAGE_ID.to_owned(),
            version_requirement: "^0.3".to_owned(),
            requirement: ComponentDependencyRequirement::Required,
            feature_slices: vec![LLM_WORKBENCH_SLICE_TASK_CANCEL.to_owned()],
            optional_feature_slices: Vec::new(),
        };
        assert_eq!(validate_standard_tool_feature_declarations(&[legacy.clone()]), Ok(()));
        legacy.optional_feature_slices.push("workbench.unknown".to_owned());
        assert!(validate_standard_tool_feature_declarations(&[legacy]).is_err());
    }

    #[test]
    fn canonical_workbench_port_exposes_discovery_without_public_host_scope() {
        let package = llm_workbench_package();
        package.validate().expect("valid Workbench package");
        assert_eq!(package.package_id, LLM_WORKBENCH_PACKAGE_ID);
        assert_eq!(package.tools.len(), 6);
        assert_eq!(
            package
                .tools
                .iter()
                .map(|tool| tool.tool_id.as_str())
                .collect::<Vec<_>>(),
            vec![
                LLM_WORKBENCH_TASK_CANCEL_TOOL_ID,
                LLM_WORKBENCH_TASK_GET_TOOL_ID,
                LLM_WORKBENCH_TASK_LIST_TOOL_ID,
                LLM_WORKBENCH_TASK_SUBMIT_TOOL_ID,
                LLM_WORKBENCH_TASK_TERMINAL_REPORT_ACK_TOOL_ID,
                LLM_WORKBENCH_TASK_TERMINAL_REPORT_PULL_TOOL_ID,
            ]
        );
        let public_schema = serde_json::to_string(&package.tools).expect("schemas");
        assert!(!public_schema.contains("component_id"));
        assert!(!public_schema.contains("instance_id"));
        for tool in package.tools {
            assert_schema_closed(&tool.input_schema, &format!("{}.input", tool.tool_id));
            assert_schema_closed(&tool.output_schema, &format!("{}.output", tool.tool_id));
        }
    }

    #[test]
    fn checked_in_llm_catalog_exactly_matches_the_registered_standard_tools() {
        let generated = standard_tool_catalog_json().expect("serializable standard tool catalog");
        assert_eq!(
            generated,
            include_str!("../../../components/STANDARD_TOOL_CATALOG.json")
        );

        let catalog = standard_tool_catalog_value();
        let package_ids = catalog["packages"]
            .as_array()
            .expect("packages")
            .iter()
            .map(|package| package["package_id"].as_str().expect("package id"))
            .collect::<Vec<_>>();
        assert!(package_ids.windows(2).all(|pair| pair[0] < pair[1]));
        for package in catalog["packages"].as_array().expect("packages") {
            let tool_ids = package["tools"]
                .as_array()
                .expect("tools")
                .iter()
                .map(|tool| tool["tool_id"].as_str().expect("tool id"))
                .collect::<Vec<_>>();
            assert!(tool_ids.windows(2).all(|pair| pair[0] < pair[1]));
        }
        let availability_ids = catalog["availability"]
            .as_array()
            .expect("availability")
            .iter()
            .map(|entry| entry["dependency_id"].as_str().expect("dependency id"))
            .collect::<Vec<_>>();
        assert!(availability_ids.windows(2).all(|pair| pair[0] < pair[1]));
        for entry in catalog["availability"].as_array().expect("availability") {
            let slices = entry["feature_slices"]
                .as_array()
                .expect("feature slices")
                .iter()
                .map(|slice| slice.as_str().expect("feature slice"))
                .collect::<Vec<_>>();
            assert!(slices.windows(2).all(|pair| pair[0] < pair[1]));
        }
    }

    #[test]
    fn every_registered_tool_schema_is_recursively_constructible() {
        for package in standard_tool_packages() {
            for tool in package.tools {
                assert_schema_closed(
                    &tool.input_schema,
                    &format!("{}.input_schema", tool.tool_id),
                );
                assert_schema_closed(
                    &tool.output_schema,
                    &format!("{}.output_schema", tool.tool_id),
                );
            }
        }
    }

    fn assert_schema_closed(schema: &Value, path: &str) {
        let object = schema
            .as_object()
            .unwrap_or_else(|| panic!("{path} must be a JSON Schema object"));
        if let Some(reason) = object.get("x-yichen-opaque-reason") {
            assert!(
                reason
                    .as_str()
                    .is_some_and(|value| !value.trim().is_empty()),
                "{path} opaque exceptions must explain their contract owner"
            );
            assert!(
                object
                    .get("x-yichen-max-serialized-bytes")
                    .and_then(Value::as_u64)
                    .is_some_and(|limit| limit > 0),
                "{path} opaque exceptions must declare a serialized byte bound"
            );
            return;
        }

        let declared_types = object
            .get("type")
            .map_or_else(Vec::new, |value| match value {
                Value::String(value) => vec![value.as_str()],
                Value::Array(values) => values.iter().filter_map(Value::as_str).collect(),
                _ => panic!("{path}.type must be a string or array"),
            });
        if declared_types.contains(&"object") {
            assert_eq!(
                object.get("additionalProperties"),
                Some(&Value::Bool(false)),
                "{path} object schemas must fail closed"
            );
            let named = non_empty_schema_map(object, "properties");
            let patterned = non_empty_schema_map(object, "patternProperties");
            assert!(
                named || patterned,
                "{path} object schemas must describe named or patterned properties"
            );
        }
        if declared_types.contains(&"array") {
            assert!(
                object.get("items").is_some_and(Value::is_object),
                "{path} array schemas must describe their item shape"
            );
        }

        for key in ["properties", "patternProperties", "$defs", "definitions"] {
            if let Some(children) = object.get(key).and_then(Value::as_object) {
                for (name, child) in children {
                    assert_schema_closed(child, &format!("{path}.{key}.{name}"));
                }
            }
        }
        for key in [
            "items",
            "contains",
            "not",
            "if",
            "then",
            "else",
            "propertyNames",
            "additionalProperties",
        ] {
            if let Some(child) = object.get(key).filter(|value| value.is_object()) {
                assert_schema_closed(child, &format!("{path}.{key}"));
            }
        }
        for key in ["oneOf", "anyOf", "allOf"] {
            if let Some(children) = object.get(key).and_then(Value::as_array) {
                assert!(!children.is_empty(), "{path}.{key} must not be empty");
                for (index, child) in children.iter().enumerate() {
                    assert_schema_closed(child, &format!("{path}.{key}[{index}]"));
                }
            }
        }
    }

    fn non_empty_schema_map(object: &Map<String, Value>, key: &str) -> bool {
        object
            .get(key)
            .and_then(Value::as_object)
            .is_some_and(|value| !value.is_empty())
    }

    #[test]
    fn component_slices_resolve_to_one_standard_configuration() {
        let config = text_editor_configuration_from_dependency(
            &dependency(&[
                TEXT_SLICE_MARKDOWN,
                TEXT_SLICE_SELECTION,
                TEXT_SLICE_UNDO_REDO,
            ]),
            "editor-01".to_owned(),
            65_536,
        )
        .expect("configuration");
        assert_eq!(config.format, TextEditorFormat::Markdown);
        assert_eq!(
            config.enabled_features,
            vec![
                TextEditorFeature::Selection,
                TextEditorFeature::UndoRedo,
                TextEditorFeature::MarkdownFormatting,
            ]
        );
    }

    #[test]
    fn unknown_or_ambiguous_format_slices_fail_closed() {
        assert_eq!(
            text_editor_configuration_from_dependency(
                &dependency(&[TEXT_SLICE_PLAIN, TEXT_SLICE_RICH]),
                "editor-01".to_owned(),
                65_536,
            )
            .expect_err("ambiguous")
            .kind(),
            StandardToolConfigurationErrorKind::MultipleFormatSlices
        );
        assert_eq!(
            text_editor_configuration_from_dependency(
                &dependency(&["text.private"]),
                "editor-01".to_owned(),
                65_536,
            )
            .expect_err("unknown")
            .kind(),
            StandardToolConfigurationErrorKind::UnknownFeatureSlice
        );
    }

    #[test]
    fn dependency_configuration_helpers_include_optional_declared_slices() {
        let mut text = dependency(&[TEXT_SLICE_PLAIN]);
        text.optional_feature_slices = vec![TEXT_SLICE_SELECTION.to_owned()];
        let configuration = text_editor_configuration_from_dependency(
            &text,
            "editor-optional".to_owned(),
            65_536,
        )
        .expect("optional text declaration");
        assert!(configuration.enabled_features.contains(&TextEditorFeature::Selection));

        let mut collection = dependency(&[COLLECTION_SLICE_LIST]);
        collection.dependency_id = COLLECTION_PACKAGE_ID.to_owned();
        collection.optional_feature_slices = vec![COLLECTION_SLICE_SEARCH.to_owned()];
        assert!(
            collection_capability_from_dependency(&collection)
                .expect("optional collection declaration")
                .search
        );

        let mut picker = dependency(&[FILE_PICKER_SLICE_DIRECTORIES]);
        picker.dependency_id = SYSTEM_FILE_PICKER_PACKAGE_ID.to_owned();
        picker.optional_feature_slices = vec![FILE_PICKER_SLICE_RECURSIVE.to_owned()];
        assert!(
            system_file_picker_capability_from_dependency(&picker)
                .expect("optional picker declaration")
                .recursive
        );

        let mut feedback = dependency(&[FEEDBACK_SLICE_ERROR]);
        feedback.dependency_id = OPERATION_FEEDBACK_PACKAGE_ID.to_owned();
        feedback.optional_feature_slices = vec![FEEDBACK_SLICE_TASK_PROGRESS.to_owned()];
        assert!(
            operation_feedback_capability_from_dependency(&feedback)
                .expect("optional feedback declaration")
                .task_progress
        );
    }

    #[test]
    fn dependency_configuration_helpers_reject_unknown_optional_slices() {
        let mut value = dependency(&[TEXT_SLICE_PLAIN]);
        value.optional_feature_slices = vec!["unknown.extension".to_owned()];
        assert_eq!(
            text_editor_configuration_from_dependency(
                &value,
                "editor-optional".to_owned(),
                65_536,
            )
            .expect_err("unknown optional text slice")
            .kind(),
            StandardToolConfigurationErrorKind::UnknownFeatureSlice
        );
        value.dependency_id = COLLECTION_PACKAGE_ID.to_owned();
        value.feature_slices = vec![COLLECTION_SLICE_LIST.to_owned()];
        assert_eq!(
            collection_capability_from_dependency(&value)
                .expect_err("unknown optional collection slice")
                .kind(),
            StandardToolConfigurationErrorKind::UnknownFeatureSlice
        );
        value.dependency_id = SYSTEM_FILE_PICKER_PACKAGE_ID.to_owned();
        value.feature_slices = vec![FILE_PICKER_SLICE_FILES.to_owned()];
        assert_eq!(
            system_file_picker_capability_from_dependency(&value)
                .expect_err("unknown optional picker slice")
                .kind(),
            StandardToolConfigurationErrorKind::UnknownFeatureSlice
        );
        value.dependency_id = OPERATION_FEEDBACK_PACKAGE_ID.to_owned();
        value.feature_slices = vec![FEEDBACK_SLICE_ERROR.to_owned()];
        assert_eq!(
            operation_feedback_capability_from_dependency(&value)
                .expect_err("unknown optional feedback slice")
                .kind(),
            StandardToolConfigurationErrorKind::UnknownFeatureSlice
        );
    }

    #[test]
    fn system_picker_package_and_directory_slices_are_registered() {
        system_file_picker_package()
            .validate()
            .expect("valid system file picker package");
        let dependency = ComponentDependency {
            kind: ComponentDependencyKind::StandardTool,
            dependency_id: SYSTEM_FILE_PICKER_PACKAGE_ID.to_owned(),
            version_requirement: "^1.0".to_owned(),
            requirement: ComponentDependencyRequirement::Required,
            feature_slices: vec![
                FILE_PICKER_SLICE_DIRECTORIES.to_owned(),
                FILE_PICKER_SLICE_MULTIPLE.to_owned(),
                FILE_PICKER_SLICE_RECURSIVE.to_owned(),
            ],
            optional_feature_slices: Vec::new(),
        };
        assert_eq!(
            system_file_picker_capability_from_dependency(&dependency).expect("picker capability"),
            SystemFilePickerCapability {
                mode: SystemFilePickerCapabilityMode::Directories,
                multiple: true,
                recursive: true,
                enumerate: false,
                read_bytes: false,
                release: false,
                renew: false,
                save_destination: false,
            }
        );
    }

    #[test]
    fn system_picker_mixed_selection_can_enumerate_directories() {
        let dependency = ComponentDependency {
            kind: ComponentDependencyKind::StandardTool,
            dependency_id: SYSTEM_FILE_PICKER_PACKAGE_ID.to_owned(),
            version_requirement: "^0.3".to_owned(),
            requirement: ComponentDependencyRequirement::Required,
            feature_slices: vec![
                FILE_PICKER_SLICE_FILES_AND_DIRECTORIES.to_owned(),
                FILE_PICKER_SLICE_ENUMERATE.to_owned(),
                FILE_PICKER_SLICE_MULTIPLE.to_owned(),
                FILE_PICKER_SLICE_RECURSIVE.to_owned(),
                FILE_PICKER_SLICE_READ_BYTES.to_owned(),
            ],
            optional_feature_slices: Vec::new(),
        };
        assert_eq!(
            system_file_picker_capability_from_dependency(&dependency).expect("picker capability"),
            SystemFilePickerCapability {
                mode: SystemFilePickerCapabilityMode::FilesAndDirectories,
                multiple: true,
                recursive: true,
                enumerate: true,
                read_bytes: true,
                release: false,
                renew: false,
                save_destination: false,
            }
        );
    }

    #[test]
    fn media_player_supports_bounded_bytes_and_managed_references() {
        let package = media_player_package();
        package.validate().expect("valid media player package");
        assert_eq!(package.package_id, MEDIA_PLAYER_PACKAGE_ID);
        assert_eq!(package.version, MEDIA_PLAYER_VERSION);
        assert_eq!(package.tools.len(), 4);

        let tool = &package.tools[2];
        assert_eq!(tool.tool_id, MEDIA_PLAYER_TOOL_ID);
        assert_eq!(tool.execution_mode, YichenToolExecutionMode::FrontendOnly);
        assert_eq!(tool.side_effect, YichenToolSideEffect::None);
        assert_eq!(MEDIA_PLAYER_MAX_CONCURRENT_LOADS, 1);
        let commands = tool.input_schema["properties"]["command"]["oneOf"]
            .as_array()
            .expect("strict command alternatives");
        assert_eq!(commands.len(), 7);
        assert!(commands.iter().all(|command| {
            command["type"] == "object" && command["additionalProperties"] == false
        }));
        assert_eq!(
            commands[0]["properties"]["source"]["oneOf"][0]["properties"]["bytes"]["maxItems"],
            json!(MEDIA_PLAYER_MAX_SOURCE_BYTES)
        );
        assert_eq!(
            commands[0]["properties"]["source"]["oneOf"][0]["properties"]["mime_type"]["pattern"],
            json!("^(audio|video)/[A-Za-z0-9!#$&^_.+-]{1,96}$")
        );
        assert_eq!(
            commands[0]["properties"]["source"]["oneOf"][0]["required"],
            json!(["kind", "mime_type", "bytes"])
        );
        assert_eq!(
            commands[0]["properties"]["source"]["oneOf"][0]["properties"]["kind"],
            json!({"const": "bytes"})
        );
        assert_eq!(
            commands[0]["properties"]["source"]["oneOf"][0]["properties"]["display_name"],
            json!({
                "type": "string", "minLength": 1, "maxLength": 256,
                "pattern": "\\S"
            })
        );
        assert_eq!(commands[1]["properties"].as_object().map(Map::len), Some(1));
        assert_eq!(commands[2]["properties"].as_object().map(Map::len), Some(1));
        assert_eq!(commands[6]["properties"].as_object().map(Map::len), Some(1));
        assert_eq!(
            commands[3]["required"],
            json!(["action", "position_seconds"])
        );
        assert_eq!(commands[4]["required"], json!(["action", "volume"]));
        assert_eq!(commands[5]["required"], json!(["action", "muted"]));
        assert_eq!(
            commands[3]["properties"]["position_seconds"]["maximum"],
            json!(MEDIA_PLAYER_MAX_TIME_SECONDS)
        );
        assert_eq!(
            tool.output_schema["properties"]["current_time_seconds"]["maximum"],
            json!(MEDIA_PLAYER_MAX_TIME_SECONDS)
        );
        assert_eq!(
            tool.output_schema["properties"]["duration_seconds"]["oneOf"][0]["maximum"],
            json!(MEDIA_PLAYER_MAX_TIME_SECONDS)
        );
        // The shared contract forbids backend limits on FrontendOnly tools. Source,
        // strings, result shape, and runtime load timeout are bounded instead.
        assert!(tool.execution_limits.is_none());

        let availability = standard_component_dependencies()
            .into_iter()
            .find(|entry| entry.dependency_id == MEDIA_PLAYER_PACKAGE_ID)
            .expect("registered media player availability");
        assert_eq!(
            availability.feature_slices,
            MEDIA_PLAYER_SLICES.map(str::to_owned)
        );
        assert!(
            availability
                .feature_slices
                .contains(&MEDIA_PLAYER_SLICE_VIDEO.to_owned())
        );
        assert!(
            availability
                .feature_slices
                .contains(&MEDIA_PLAYER_SLICE_SOURCE_REFERENCE.to_owned())
        );
    }

    #[test]
    fn reader_timed_text_and_annotation_packages_are_bounded_and_independent() {
        let reader = document_reader_package();
        reader.validate().expect("valid reader package");
        assert_eq!(DOCUMENT_READER_MAX_CONCURRENT_OPERATIONS, 4);
        assert_eq!(DOCUMENT_READER_MAX_CONCURRENT_RENDERS, 2);
        assert_eq!(DOCUMENT_READER_MAX_PENDING_RENDERS, 4);
        assert_eq!(
            reader.tools[0].execution_mode,
            YichenToolExecutionMode::FrontendOnly
        );
        assert_eq!(reader.tools[0].side_effect, YichenToolSideEffect::None);
        assert!(reader.tools[0].execution_limits.is_none());
        assert!(
            reader.tools[0]
                .input_schema
                .to_string()
                .contains("33554432")
        );
        assert_eq!(
            reader.tools[0].input_schema["properties"]["operation"],
            json!({"enum": ["open", "read", "search", "close"]})
        );
        assert!(
            reader.tools[0].input_schema["properties"]
                .get("scale_percent")
                .is_none()
        );
        assert_eq!(
            reader.tools[0].input_schema["oneOf"][0]["required"],
            json!(["operation", "source_name", "mime_type", "source_bytes"])
        );
        assert_eq!(
            reader.tools[0].input_schema["properties"]["source_name"]["pattern"],
            json!(r#"^[^<>:"/\\|?*\u0000-\u001f\u007f-\u009f]{1,256}$"#)
        );
        assert_eq!(
            reader.tools[0].output_schema["properties"]["status"],
            json!({"enum": ["opened", "read", "searched", "closed", "failed"]})
        );

        let timed = timed_text_package();
        timed.validate().expect("valid timed text package");
        assert_eq!(
            timed.tools[0].execution_mode,
            YichenToolExecutionMode::FrontendOnly
        );
        assert!(timed.tools[0].output_schema.to_string().contains("10000"));
        assert_eq!(
            timed.tools[0].input_schema["required"],
            json!(["source_name", "format", "bytes"])
        );
        assert_eq!(
            timed.tools[0].input_schema["properties"]["format"],
            json!({"type": ["string", "null"], "enum": ["lrc", "srt", "vtt", "ass", "ssa", "bilibili_xml", "dplayer_json", null]})
        );
        let cue = &timed.tools[0].output_schema["properties"]["cues"]["items"];
        assert_eq!(cue["properties"]["mode"]["enum"], json!(["scroll", "top", "bottom", "subtitle"]));
        assert_eq!(cue["properties"]["color"]["type"], json!(["string", "null"]));
        assert_eq!(cue["properties"]["size_percent"]["type"], json!("number"));
        assert_eq!(safe_rich_document_schema()["properties"]["sourceText"]["type"], json!("string"));
        assert!(TEXT_EDITOR_SLICES.contains(&TEXT_SLICE_DOCUMENT));
        assert!(TEXT_EDITOR_SLICES.contains(&TEXT_SLICE_PRESENTATION));
        assert!(TEXT_EDITOR_SLICES.contains(&TEXT_SLICE_DOCUMENT_WORKBOOK));
        assert!(TEXT_EDITOR_SLICES.contains(&TEXT_SLICE_DOCUMENT_DECK));
        assert!(TEXT_EDITOR_SLICES.contains(&TEXT_SLICE_DOCUMENT_EXCHANGE));
        assert_ne!(TEXT_SLICE_PRESENTATION, TEXT_SLICE_DOCUMENT_DECK);

        let annotations = annotation_store_package();
        annotations.validate().expect("valid annotation package");
        assert_eq!(annotations.tools.len(), 3);
        assert!(annotations.tools.iter().all(|tool| {
            tool.execution_mode == YichenToolExecutionMode::Immediate
                && tool.execution_limits.is_some()
                && tool.workspace_scopes == vec![YichenToolWorkspaceScope::Personal]
                && tool.identity_kinds == vec![YichenToolIdentityKind::FormalDevice]
        }));
        let annotation_id_pattern = json!("^[A-Za-z0-9._:-]{1,128}$");
        for tool in &annotations.tools {
            assert_eq!(
                tool.input_schema["properties"]["instance_id"]["pattern"],
                annotation_id_pattern
            );
            if tool.tool_id != "yichen.annotation_store.list" {
                assert_eq!(
                    tool.input_schema["properties"]["mutation_id"]["pattern"],
                    annotation_id_pattern
                );
                assert_eq!(
                    tool.input_schema["properties"]["record_id"]["pattern"],
                    annotation_id_pattern
                );
            }
        }
        let upsert = annotations
            .tools
            .iter()
            .find(|tool| tool.tool_id == ANNOTATION_STORE_UPSERT_TOOL_ID)
            .expect("annotation upsert");
        assert_eq!(
            upsert.input_schema["properties"]["body"]["pattern"],
            json!(r"^[^\u0000]*$")
        );
        assert_eq!(
            upsert.output_schema["properties"]["body"]["pattern"],
            json!(r"^[^\u0000]*$")
        );
        for tool in &annotations.tools {
            let record_schema = if tool.tool_id == ANNOTATION_STORE_LIST_TOOL_ID {
                &tool.output_schema["properties"]["records"]["items"]
            } else {
                &tool.output_schema
            };
            for field in [
                "created_at_unix_ms",
                "updated_at_unix_ms",
                "revision",
                "deleted_at_unix_ms",
            ] {
                assert_eq!(
                    record_schema["properties"][field]["maximum"],
                    json!(JSON_SAFE_INTEGER_MAX)
                );
            }
            if tool.tool_id != ANNOTATION_STORE_LIST_TOOL_ID {
                assert_eq!(
                    tool.input_schema["properties"]["expected_revision"]["maximum"],
                    json!(JSON_SAFE_INTEGER_MAX)
                );
            }
        }

        let dependencies = standard_component_dependencies();
        for (package, slices) in [
            (
                DOCUMENT_READER_PACKAGE_ID,
                DOCUMENT_READER_SLICES.as_slice(),
            ),
            (TIMED_TEXT_PACKAGE_ID, TIMED_TEXT_SLICES.as_slice()),
            (SPREADSHEET_IO_PACKAGE_ID, SPREADSHEET_IO_SLICES.as_slice()),
            (
                ANNOTATION_STORE_PACKAGE_ID,
                ANNOTATION_STORE_SLICES.as_slice(),
            ),
        ] {
            let availability = dependencies
                .iter()
                .find(|entry| entry.dependency_id == package)
                .expect("registered availability");
            assert_eq!(
                availability.feature_slices,
                slices
                    .iter()
                    .map(|slice| (*slice).to_owned())
                    .collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn spreadsheet_writer_is_bounded_frontend_only_and_has_no_side_effects() {
        let package = spreadsheet_io_package();
        package.validate().expect("valid spreadsheet package");
        assert_eq!(package.package_id, SPREADSHEET_IO_PACKAGE_ID);
        assert_eq!(package.tools.len(), 1);
        let tool = &package.tools[0];
        assert_eq!(tool.tool_id, SPREADSHEET_IO_EXPORT_XLSX_TOOL_ID);
        assert_eq!(tool.execution_mode, YichenToolExecutionMode::FrontendOnly);
        assert_eq!(tool.side_effect, YichenToolSideEffect::None);
        assert!(tool.required_permissions.is_empty());
        assert!(tool.execution_limits.is_none());
        assert_eq!(
            tool.output_schema["properties"]["bytes"]["maxItems"],
            json!(33_554_432)
        );
    }

    #[test]
    fn system_save_as_is_one_complete_bounded_backend_tool() {
        let package = system_file_picker_package();
        let tool = package
            .tools
            .iter()
            .find(|tool| tool.tool_id == SYSTEM_FILE_PICKER_SAVE_TOOL_ID)
            .expect("registered Save As tool");
        assert_eq!(tool.version, SYSTEM_FILE_PICKER_VERSION);
        assert_eq!(tool.execution_mode, YichenToolExecutionMode::Immediate);
        assert_eq!(tool.side_effect, YichenToolSideEffect::FileMutation);
        assert_eq!(tool.risk, ConfirmationRisk::Consequential);
        assert!(tool.execution_limits.is_some());
        assert_eq!(
            tool.required_permissions,
            vec!["filesystem.user_selected.write"]
        );
        assert_eq!(
            tool.input_schema["required"],
            json!(["suggested_name", "format", "mime_type", "bytes"])
        );
        assert_eq!(
            tool.output_schema["properties"]["status"],
            json!({"enum": ["saved", "cancelled", "failed"]})
        );
        assert!(tool.input_schema.to_string().contains("33554432"));
        assert!(!tool.input_schema.to_string().contains("destination_token"));
    }

    #[test]
    fn module_asset_ingress_reuses_the_canonical_picker_definition() {
        let canonical = system_file_picker_package();
        let ingress = system_file_picker_asset_ingress_package("module.llm_workbench");
        assert_eq!(ingress.package_id, SYSTEM_FILE_PICKER_PACKAGE_ID);
        assert_eq!(ingress.tools.len(), 1);
        let ingress_tool = &ingress.tools[0];
        let canonical_tool = canonical
            .tools
            .iter()
            .find(|tool| tool.tool_id == SYSTEM_FILE_PICKER_PREPARE_ASSET_TOOL_ID)
            .expect("canonical asset ingress");
        assert_eq!(ingress_tool.input_schema, canonical_tool.input_schema);
        assert_eq!(ingress_tool.output_schema, canonical_tool.output_schema);
        assert_eq!(ingress_tool.version, canonical_tool.version);
        assert_eq!(ingress_tool.provider_module, "module.llm_workbench");
    }

    #[test]
    fn resource_save_is_a_separate_local_grant_not_a_remote_callback_or_path_writer() {
        let package = system_file_picker_package();
        assert!(package.validate().is_ok());
        let save = package.tools.iter().find(|tool| tool.tool_id == SYSTEM_FILE_PICKER_SAVE_TOOL_ID).unwrap();
        let resource = package.tools.iter().find(|tool| tool.tool_id == SYSTEM_FILE_PICKER_RESOURCE_SAVE_TOOL_ID).unwrap();
        assert_eq!(resource.input_schema, save.input_schema);
        assert_eq!(resource.required_permissions, vec!["filesystem.resource_data.write"]);
        assert_ne!(resource.required_permissions, save.required_permissions);
        assert!(!component_local_file_tool_ids().contains(&SYSTEM_FILE_PICKER_RESOURCE_SAVE_TOOL_ID));
        assert_eq!(resource.workspace_scopes, vec![YichenToolWorkspaceScope::Personal]);
        assert_eq!(resource.identity_kinds, vec![YichenToolIdentityKind::FormalDevice]);
        assert!(!resource.input_schema.to_string().contains("path"));
        assert_eq!(resource.output_schema["properties"]["sha256"]["pattern"], "^[a-f0-9]{64}$");
    }

    #[test]
    fn collection_package_and_table_capability_are_registered() {
        assert!(collection_package().validate().is_ok());
        let dependency = ComponentDependency {
            kind: ComponentDependencyKind::StandardTool,
            dependency_id: COLLECTION_PACKAGE_ID.to_owned(),
            version_requirement: "^1.0".to_owned(),
            requirement: ComponentDependencyRequirement::Required,
            feature_slices: vec![
                COLLECTION_SLICE_TABLE.to_owned(),
                COLLECTION_SLICE_SEARCH.to_owned(),
                COLLECTION_SLICE_FILTER.to_owned(),
                COLLECTION_SLICE_SORT.to_owned(),
                COLLECTION_SLICE_MULTI_SELECT.to_owned(),
            ],
            optional_feature_slices: Vec::new(),
        };
        assert_eq!(
            collection_capability_from_dependency(&dependency).expect("collection capability"),
            CollectionCapability {
                view_kind: CollectionViewKind::Table,
                search: true,
                filter: true,
                sort: true,
                multi_select: true,
            }
        );
    }

    #[test]
    fn collection_dependency_requires_exactly_one_view_kind() {
        let dependency = ComponentDependency {
            kind: ComponentDependencyKind::StandardTool,
            dependency_id: COLLECTION_PACKAGE_ID.to_owned(),
            version_requirement: "^1.0".to_owned(),
            requirement: ComponentDependencyRequirement::Required,
            feature_slices: vec![
                COLLECTION_SLICE_LIST.to_owned(),
                COLLECTION_SLICE_TREE.to_owned(),
            ],
            optional_feature_slices: Vec::new(),
        };
        assert_eq!(
            collection_capability_from_dependency(&dependency)
                .expect_err("ambiguous view")
                .kind(),
            StandardToolConfigurationErrorKind::MultipleFormatSlices
        );
    }

    #[test]
    fn operation_feedback_reuses_registered_structured_contracts() {
        let package = operation_feedback_package();
        assert!(package.validate().is_ok());
        assert_eq!(package.tools.len(), 3);
        let dependency = ComponentDependency {
            kind: ComponentDependencyKind::StandardTool,
            dependency_id: OPERATION_FEEDBACK_PACKAGE_ID.to_owned(),
            version_requirement: "^1.0".to_owned(),
            requirement: ComponentDependencyRequirement::Required,
            feature_slices: vec![
                FEEDBACK_SLICE_CONFIRMATION.to_owned(),
                FEEDBACK_SLICE_FORM_VALIDATION.to_owned(),
                FEEDBACK_SLICE_TASK_PROGRESS.to_owned(),
            ],
            optional_feature_slices: Vec::new(),
        };
        assert_eq!(
            operation_feedback_capability_from_dependency(&dependency)
                .expect("feedback capability"),
            OperationFeedbackCapability {
                confirmation: true,
                empty: false,
                error: false,
                form_validation: true,
                task_progress: true,
            }
        );
    }
}
