import assert from "node:assert/strict";
import test from "node:test";

import {
  listStandardFrontendTools,
  requireStandardAnnotationStoreTool,
  requireStandardCollectionTool,
  requireStandardDocumentIoTool,
  requireStandardDocumentReaderTool,
  requireStandardFeedbackTool,
  requireStandardMediaPlayerTool,
  requireStandardMusicTool,
  requireStandardSpreadsheetIoTool,
  requireStandardTextEditorTool,
  requireStandardTimedTextTool,
  requireStandardVideoTool,
  resolveStandardFrontendTool,
} from "../src/tools/standard-tool-registry.js";

test("the text editor is resolved only through the standard frontend registry", () => {
  const tools = listStandardFrontendTools();
  assert.equal(tools.length, 14);
  assert.deepEqual(
    tools.map((tool) => tool.packageId),
    [
      "yichen.annotation_store",
      "yichen.collection",
      "yichen.component_user_data",
      "yichen.document_io",
      "yichen.document_reader",
      "yichen.workbench",
      "yichen.media_player",
      "yichen.music",
      "yichen.operation_feedback",
      "yichen.spreadsheet_io",
      "yichen.system_file_picker",
      "yichen.text_editor",
      "yichen.timed_text",
      "yichen.video",
    ],
  );
  const documentIo = resolveStandardFrontendTool("yichen.document_io");
  assert.deepEqual(documentIo?.toolIds, ["yichen.document_io.convert"]);
  assert.equal(documentIo?.kind, "document_converter");
  const documentReader = resolveStandardFrontendTool("yichen.document_reader");
  assert.deepEqual(documentReader?.toolIds, ["yichen.document_reader.session"]);
  assert.equal(documentReader?.kind, "document_reader");
  assert.deepEqual(documentReader?.featureSlices, [
    "reader.lifecycle",
    "reader.open",
    "reader.render",
    "reader.search",
  ]);
  const timedText = resolveStandardFrontendTool("yichen.timed_text");
  assert.deepEqual(timedText?.toolIds, ["yichen.timed_text.parse"]);
  assert.equal(timedText?.kind, "timed_text_parser");
  const annotations = resolveStandardFrontendTool("yichen.annotation_store");
  assert.deepEqual(annotations?.toolIds, [
    "yichen.annotation_store.delete",
    "yichen.annotation_store.list",
    "yichen.annotation_store.upsert",
  ]);
  assert.equal(annotations?.kind, "annotation_store");
  const feedback = resolveStandardFrontendTool("yichen.operation_feedback");
  assert.deepEqual(feedback?.toolIds, [
    "yichen.operation_feedback.confirmation",
    "yichen.operation_feedback.form_validation",
    "yichen.operation_feedback.task_progress",
  ]);
  assert.equal(feedback?.kind, "feedback_renderers");
  const mediaPlayer = resolveStandardFrontendTool("yichen.media_player");
  assert.deepEqual(mediaPlayer?.toolIds, [
    "yichen.media_player.open_network_reference",
    "yichen.media_player.open_reference",
    "yichen.media_player.playback",
    "yichen.media_player.release_reference",
  ]);
  assert.equal(mediaPlayer?.kind, "media_player");
  assert.equal(mediaPlayer?.version, "0.3.0");
  assert.deepEqual(mediaPlayer?.featureSlices, [
    "media.audio",
    "media.events",
    "media.lifecycle",
    "media.playback",
    "media.seek",
    "media.source.bytes",
    "media.source.network",
    "media.source.reference",
    "media.video",
    "media.volume",
  ]);
  const music = resolveStandardFrontendTool("yichen.music");
  assert.deepEqual(music?.toolIds, [
    "yichen.music.control_playback",
    "yichen.music.open_local_source",
    "yichen.music.open_network_source",
    "yichen.music.parse_lyrics",
    "yichen.music.release_source",
    "yichen.music.sync_lyrics",
  ]);
  assert.equal(music?.kind, "music_tool");
  assert.equal(music?.version, "0.1.0");
  assert.deepEqual(music?.featureSlices, [
    "music.file_picker",
    "music.lyrics.parse",
    "music.lyrics.sync",
    "music.playback",
    "music.source.local",
    "music.source.network",
  ]);
  const video = resolveStandardFrontendTool("yichen.video");
  assert.deepEqual(video?.toolIds, [
    "yichen.video.control_playback",
    "yichen.video.danmaku_fetch",
    "yichen.video.open_local_source",
    "yichen.video.open_network_source",
    "yichen.video.parse_timed_text",
    "yichen.video.release_source",
    "yichen.video.set_overlay",
  ]);
  assert.equal(video?.kind, "video_tool");
  assert.equal(video?.version, "0.1.0");
  assert.deepEqual(video?.featureSlices, [
    "video.danmaku.fetch",
    "video.danmaku.overlay",
    "video.danmaku.parse",
    "video.file_picker",
    "video.playback",
    "video.source.local",
    "video.source.network",
    "video.subtitle.overlay",
    "video.subtitle.parse",
  ]);
  const collection = resolveStandardFrontendTool("yichen.collection");
  assert.deepEqual(collection?.toolIds, ["yichen.collection.render"]);
  assert.equal(collection?.kind, "collection_renderer");
  const textEditor = resolveStandardFrontendTool("yichen.text_editor");
  assert.deepEqual(textEditor?.toolIds, ["yichen.text_editor.compose"]);
  assert.equal(textEditor?.kind, "renderer");
  assert.equal(textEditor?.version, "0.3.0");
  assert.equal(textEditor?.kind === "renderer" ? typeof textEditor.createDocumentEditor : null, "function");
  assert.equal(
    textEditor?.kind === "renderer" ? typeof textEditor.createBuffer : null,
    "function",
  );
  assert.deepEqual(textEditor?.featureSlices, [
    "text.code_block",
    "text.document",
    "text.document.canvas",
    "text.document.deck",
    "text.document.exchange",
    "text.document.objects",
    "text.document.pagination",
    "text.document.workbook",
    "text.inline_code",
    "text.link",
    "text.list",
    "text.markdown",
    "text.media.audio",
    "text.media.gif",
    "text.media.image",
    "text.media.video",
    "text.plain",
    "text.presentation",
    "text.read_only",
    "text.rich",
    "text.selection",
    "text.table",
    "text.undo_redo",
  ]);
  const filePicker = resolveStandardFrontendTool("yichen.system_file_picker");
  assert.deepEqual(filePicker?.toolIds, [
    "yichen.system_file_picker.enumerate",
    "yichen.system_file_picker.prepare_asset_reference",
    "yichen.system_file_picker.read",
    "yichen.system_file_picker.release",
    "yichen.system_file_picker.renew",
    "yichen.system_file_picker.save_destination",
    "yichen.system_file_picker.save_resource_data",
    "yichen.system_file_picker.select",
  ]);
  assert.equal(filePicker?.kind, "adapter");
  assert.equal(filePicker?.version, "0.3.3");
  assert.deepEqual(filePicker?.featureSlices, [
    "file_picker.directories",
    "file_picker.enumerate",
    "file_picker.files",
    "file_picker.files_and_directories",
    "file_picker.multiple",
    "file_picker.prepare_asset_reference",
    "file_picker.read_bytes",
    "file_picker.recursive",
    "file_picker.release",
    "file_picker.renew",
    "file_picker.save_destination",
    "file_picker.save_resource_data",
  ]);
  const spreadsheet = resolveStandardFrontendTool("yichen.spreadsheet_io");
  assert.deepEqual(spreadsheet?.toolIds, ["yichen.spreadsheet_io.export_xlsx"]);
  assert.equal(spreadsheet?.kind, "spreadsheet_writer");
  assert.deepEqual(spreadsheet?.featureSlices, ["spreadsheet.export.xlsx"]);
  assert.equal(resolveStandardFrontendTool("component.private_editor"), null);
  assert.equal(
    requireStandardCollectionTool().renderer,
    collection?.kind === "collection_renderer" ? collection.renderer : null,
  );
  assert.equal(
    requireStandardFeedbackTool().form,
    feedback?.kind === "feedback_renderers" ? feedback.form : null,
  );
  assert.equal(
    requireStandardTextEditorTool().renderer,
    textEditor?.kind === "renderer" ? textEditor.renderer : null,
  );
  assert.equal(
    requireStandardDocumentIoTool().importFile,
    documentIo?.kind === "document_converter" ? documentIo.importFile : null,
  );
  assert.equal(
    requireStandardMediaPlayerTool().create,
    mediaPlayer?.kind === "media_player" ? mediaPlayer.create : null,
  );
  assert.equal(
    requireStandardMusicTool().create,
    music?.kind === "music_tool" ? music.create : null,
  );
  assert.equal(
    requireStandardVideoTool().Surface,
    video?.kind === "video_tool" ? video.Surface : null,
  );
  assert.equal(
    requireStandardDocumentReaderTool().open,
    documentReader?.kind === "document_reader" ? documentReader.open : null,
  );
  assert.equal(
    requireStandardDocumentReaderTool().createProtocol,
    documentReader?.kind === "document_reader"
      ? documentReader.createProtocol
      : null,
  );
  assert.equal(
    requireStandardTimedTextTool().parse,
    timedText?.kind === "timed_text_parser" ? timedText.parse : null,
  );
  assert.equal(
    requireStandardSpreadsheetIoTool().exportXlsx,
    spreadsheet?.kind === "spreadsheet_writer" ? spreadsheet.exportXlsx : null,
  );
  assert.equal(
    requireStandardAnnotationStoreTool().forScope,
    annotations?.kind === "annotation_store" ? annotations.forScope : null,
  );
});
