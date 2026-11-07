import assert from "node:assert/strict";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";
import { createElement } from "react";
import { privateOwnerFixture } from "./private-owner-fixture.js";
import { controllerFixture } from "./test-ports.js";
import { parseReadingFile, parseReaderState, serializeReadingFile } from "../../../../components/system/yichen.research_reader/frontend/controller.js";
import { createDemoPackage, createSession, projectReadingPackage } from "../../../../components/system/yichen.research_reader/frontend/domain/index.js";
import { omitOptionalDeliveredReadingImages, parseDeliveredReadingImages, projectDeliveredReadingImages, receiveDeliveredReadingImages, type DeliveredReadingImage } from "../../../../components/system/yichen.research_reader/frontend/delivered-images.js";
import { DeliveredImageContext, ImageContext } from "../../../../components/system/yichen.research_reader/frontend/views/formula.js";
import { ContentBlocks } from "../../../../components/system/yichen.research_reader/frontend/views/content.js";
import { createCoursewareDeck } from "../../../../components/system/yichen.research_reader/frontend/courseware-export.js";
import { createDeckDocument, validateDeckDocument } from "../../src/tools/office/slides/controller.js";
import type { ComponentWorkbenchTerminalReport } from "../../src/components/component-standard-tools/llm-workbench.js";

export const png = Uint8Array.from(Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aZ1cAAAAASUVORK5CYII=", "base64"));

test("original Task image is durable before ACK/finish and sealed target digest stays unchanged", async () => {
  const f = await privateOwnerFixture({ bytes: png, required: true });
  await f.submit();
  const saved = await f.read(), row = saved.taskOwner.entries[0];
  assert.equal(row.consumption, "accepted"); assert.equal(row.ack, "acked"); assert.equal(row.nativeFinish.fully_released, true);
  assert.equal(saved.reading.deliveredImages["figure.task"].status, "available");
  assert.equal(f.imageReads(), 1); assert.ok(f.events.indexOf("image") < f.events.indexOf("consume"));
  assert.equal((await f.controller.taskDocumentRegistry().load(f.entry)).sha256, f.sealedImageTargetSha());
  await f.controller.exportPackage();
  const file = parseReadingFile(f.exported());
  assert.equal(file.deliveredImages?.["figure.task"]?.status, "available");
  const persisted = (await f.host.store.load()).bytes!;
  const reopened = controllerFixture(f.storage); await reopened.controller.initialize();
  assert.deepEqual(reopened.controller.getSnapshot().deliveredImages, f.controller.getSnapshot().deliveredImages);
  assert.equal(parseReaderState(persisted, reopened.controller.getSnapshot()).deliveredImages["figure.task"]?.status, "available");
  assert.equal(reopened.taskCalls(), 0, "saved lineage never requests the old native Task");
  const imported = controllerFixture(); await imported.controller.initialize(); imported.setImport(f.exported()); await imported.controller.importPackage();
  assert.equal(imported.controller.getSnapshot().deliveredImages["figure.task"]?.status, "available");
  assert.equal(imported.taskCalls(), 0);
  await imported.controller.dispose(); await reopened.controller.dispose(); await f.controller.dispose();
});

test("missing required PNG quarantines and completes the original ACK/finish rather than polling forever", async () => {
  const f = await privateOwnerFixture({ bytes: png, required: true, failRead: true }); await f.submit();
  const saved = await f.read(), row = saved.taskOwner.entries[0];
  assert.equal(row.consumption, "quarantined"); assert.equal(row.reason, "required_image_unavailable");
  assert.equal(row.nativeAcknowledgement.request.disposition, "dropped"); assert.equal(row.nativeFinish.fully_released, true);
  assert.equal(saved.reading.package.meta.revision, 1); assert.equal(f.imageReads(), 1);
  await f.controller.recoverManagedTasks(); assert.equal(f.imageReads(), 1);
  await f.controller.dispose();
});

test("optional bad PNG retains the complete candidate and an explicit saved fallback", async () => {
  const f = await privateOwnerFixture({ bytes: Uint8Array.from([1, 2, 3]), required: false, expectUnavailable: true }); await f.submit();
  const saved = await f.read();
  assert.equal(saved.taskOwner.entries[0].consumption, "accepted");
  assert.equal(saved.reading.deliveredImages["figure.task"].status, "unavailable");
  assert.equal(f.imageReads(), 1); assert.equal(saved.taskOwner.entries[0].nativeFinish.fully_released, true);
  await f.controller.dispose();
});

test("figure rendering and PPTX consume actual PNGs, while future source images remain undisclosed", async () => {
  const f = await privateOwnerFixture({ bytes: png, required: true }); await f.submit();
  const state = f.controller.getSnapshot(), projection = projectReadingPackage(state.package, state.session);
  const figure = projection.slides.flatMap(slide => slide.body).find(block => block.kind === "figure")!;
  const html = renderToStaticMarkup(createElement(DeliveredImageContext.Provider, { value: projectDeliveredReadingImages(state.deliveredImages, projection) },
    createElement(ImageContext.Provider, { value: (source, alt, className) => createElement("img", { src: source, alt, className }) },
      createElement(ContentBlocks, { blocks: [figure], onEvidence: () => {} }))));
  assert.match(html, /data:image\/png;base64/); assert.match(html, /Task-delivered PNG/);
  const deck = createCoursewareDeck({ createDeckDocument, validateDeckDocument }, projection, state.deliveredImages);
  assert.equal(deck.assets.length, 1); assert.equal(deck.assets[0]?.dataBase64, Buffer.from(png).toString("base64"));
  assert.ok(deck.model.pages.some(page => page.elements.some(element => element.type === "image" && element.assetId === "figure.task")));
  const hidden = structuredClone(state.package); hidden.sources[0]!.blocks[0]!.visibility.minReveal = 5;
  const hiddenProjection = projectReadingPackage(hidden, state.session);
  assert.deepEqual(projectDeliveredReadingImages(state.deliveredImages, hiddenProjection), {});
  await f.controller.dispose();
});

test("legacy files stay unchanged and malformed bytes or arbitrary lineage fields do not gain read authority", async () => {
  const pkg = createDemoPackage(), session = createSession(pkg);
  const text = serializeReadingFile({ package: pkg, session, page: "overview" });
  assert.deepEqual(parseReadingFile(text), { package: pkg, session, page: "overview" });
  assert.throws(() => parseReadingFile(JSON.stringify({ format: "reading-session-v1", package: pkg, session, page: "overview", deliveredImages: { missing: { path: "C:/private" } } })), /invalid_saved_images/);
  const task = await privateOwnerFixture({ bytes: png, required: true }); await task.submit();
  const state = task.controller.getSnapshot(), image = state.deliveredImages["figure.task"] as DeliveredReadingImage;
  assert.throws(() => parseDeliveredReadingImages(undefined, state.package), /required_saved_image_missing/);
  assert.throws(() => parseDeliveredReadingImages({}, state.package), /required_saved_image_missing/);
  assert.throws(() => parseDeliveredReadingImages({ "figure.task": { ...image, path: "C:/private" } }, state.package), /invalid_saved_images/);
  assert.throws(() => parseDeliveredReadingImages({ "figure.task": { ...image, byteLength: 5 } }, state.package), /invalid_saved_images/);
  assert.throws(() => parseDeliveredReadingImages({ "figure.task": { ...image, byteLength: 2 * 1024 * 1024 + 1 } }, state.package), /invalid_saved_images/);
  const result = await receiveDeliveredReadingImages(state.package, { execution_ref: image.executionRef, report_ref: image.reportRef, artifacts: [] } as unknown as ComponentWorkbenchTerminalReport,
    async () => { throw new Error("must_not_read_an_unlisted_image"); });
  assert.equal(result.missingRequired, true);
  await task.controller.dispose();
});

test("package byte pressure records optional image gaps without removing required copies or changing the sealed package", async () => {
  const f = await privateOwnerFixture({ bytes: png, required: true }); await f.submit();
  const state = f.controller.getSnapshot(), pkg = structuredClone(state.package), before = JSON.stringify(pkg);
  const required = state.deliveredImages["figure.task"] as DeliveredReadingImage;
  pkg.meta.assets.push({ ...pkg.meta.assets[0]!, id: "optional.figure", required: false });
  const frozen = JSON.stringify(pkg);
  const limited = omitOptionalDeliveredReadingImages({ ...state.deliveredImages, "optional.figure": required }, pkg);
  assert.equal(limited["figure.task"]?.status, "available");
  assert.equal(limited["optional.figure"]?.status, "unavailable");
  assert.equal(JSON.stringify(pkg), frozen); assert.notEqual(before, frozen);
  await f.controller.dispose();
});
