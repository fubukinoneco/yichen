import type {
  Bookmark, ChoiceRecord, ExerciseAttempt, NavigationResult, PresentationSettings,
  ReadingPackage, ReadingSession,
} from "./types.js";
import { conditionMatches, getPlayerView, getSlideView, projectReadingPackage } from "./selectors.js";
import { getRecordIndex, isPlainObject } from "./records.js";

export type SessionAction =
  | { type: "advance" } | { type: "choose"; choiceId: string } | { type: "start_unit"; unitId: string }
  | { type: "rewind"; sceneId: string } | { type: "slide"; slideId: string } | { type: "slide_step"; direction: 1 | -1 }
  | { type: "answer"; checkpointId: string; optionId: string }
  | { type: "skip_checkpoint"; checkpointId: string }
  | { type: "settings"; patch: Partial<PresentationSettings> } | { type: "bookmark"; label: string }
  | { type: "restore_bookmark"; bookmarkId: string } | { type: "reveal"; boundary: number };

export const DEFAULT_PRESENTATION_SETTINGS: Readonly<PresentationSettings> = Object.freeze({
  fontSize: 18, lineHeight: 1.8, textSpeed: "instant", autoPlay: false, skipReadOnly: true,
  reducedMotion: false, highContrast: false, showCharacters: true, volume: 0, showNotes: false,
});

export function maxRevealBoundary(pkg: ReadingPackage): number {
  return Math.max(0, ...[...getRecordIndex(pkg).values()].map((item) => item.visibility?.minReveal ?? 0));
}

export function createSession(pkg: ReadingPackage): ReadingSession {
  const world = pkg.meta.worlds.find((item) => item.kind !== "adaptation") ?? pkg.meta.worlds[0];
  const entry = pkg.scenes.find((item) => item.id === world?.entrySceneId && item.worldId === world.id);
  if (!world || !entry) throw new Error("reading_session_entry_missing");
  const session: ReadingSession = {
    packageId: pkg.meta.id, packageRevision: pkg.meta.revision, worldId: world.id, routeId: entry.routeId,
    revealBoundary: pkg.meta.mode === "novel" ? 0 : maxRevealBoundary(pkg), unitId: entry.unitId,
    sceneId: entry.id, beatIndex: 0, slideId: "", slideStep: 0, choices: [], readSceneIds: [], attempts: [],
    settings: { ...DEFAULT_PRESENTATION_SETTINGS }, bookmarks: [],
  };
  const projection = projectReadingPackage(pkg, session);
  if (!projection.scenes.some((item) => item.id === entry.id)) throw new Error("reading_session_entry_hidden");
  if (!conditionMatches(entry.entryCondition, session)) throw new Error("reading_session_entry_locked");
  session.slideId = projection.slides.find((item) => item.unitId === entry.unitId)?.id ?? projection.slides[0]?.id ?? "";
  if (!session.slideId) throw new Error("reading_session_slide_missing");
  return session;
}

const unchanged = (session: ReadingSession, reason: string): NavigationResult => ({ session, changed: false, reason });
const changed = (session: ReadingSession): NavigationResult => ({ session, changed: true, reason: null });
const unique = (values: string[]) => [...new Set(values)];

function enterScene(pkg: ReadingPackage, session: ReadingSession, sceneId: string, markPrevious = true): NavigationResult {
  const target = pkg.scenes.find((scene) => scene.id === sceneId && scene.worldId === session.worldId);
  if (!target) return unchanged(session, "scene_not_available");
  const next = { ...session, routeId: target.routeId, readSceneIds: markPrevious ? unique([...session.readSceneIds, session.sceneId]) : session.readSceneIds.slice() };
  const projection = projectReadingPackage(pkg, next);
  if (!projection.scenes.some((scene) => scene.id === sceneId) || !conditionMatches(target.entryCondition, next)) return unchanged(session, "scene_locked");
  const slide = projection.slides.find((item) => item.id === session.slideId)
    ?? projection.slides.find((item) => item.unitId === target.unitId) ?? projection.slides[0];
  if (!slide) return unchanged(session, "slide_not_available");
  const maxStep = projection.notes.find((note) => note.slideId === slide.id)?.revealSteps.length ?? 0;
  return changed({ ...next, sceneId, beatIndex: 0, unitId: target.unitId,
    slideId: slide.id, slideStep: slide.id === session.slideId ? Math.min(session.slideStep, maxStep) : 0,
    readSceneIds: next.readSceneIds,
  });
}

export function advance(pkg: ReadingPackage, session: ReadingSession): NavigationResult {
  const player = getPlayerView(pkg, session);
  if (!player.scene || !player.beat) return unchanged(session, "scene_not_available");
  if (!player.atSceneEnd) return changed({ ...session, beatIndex: session.beatIndex + 1 });
  if (player.ended) return session.readSceneIds.includes(session.sceneId) ? unchanged(session, "reading_complete") : changed({ ...session, readSceneIds: unique([...session.readSceneIds, session.sceneId]) });
  if (player.scene.choiceGroupId) return unchanged(session, player.choices.length ? "choice_required" : "choice_locked");
  if (player.scene.checkpointId && !session.attempts.some((attempt) => attempt.checkpointId === player.scene?.checkpointId)) return unchanged(session, "checkpoint_required");
  const rawScene = pkg.scenes.find((scene) => scene.id === session.sceneId);
  const nextId = rawScene?.nextSceneId ?? rawScene?.returnSceneId;
  return nextId ? enterScene(pkg, session, nextId) : unchanged(session, "scene_has_no_successor");
}

export function chooseChoice(pkg: ReadingPackage, session: ReadingSession, choiceId: string): NavigationResult {
  const player = getPlayerView(pkg, session);
  const choice = player.choices.find((item) => item.id === choiceId);
  if (!choice || !player.scene) return unchanged(session, "choice_not_available");
  const record: ChoiceRecord = { choiceId, sceneId: player.scene.id, worldId: session.worldId };
  const candidate = { ...session, choices: [...session.choices, record] };
  for (const effect of choice.effects) if (effect.kind === "mark_read" && effect.sceneId === session.sceneId) candidate.readSceneIds = unique([...candidate.readSceneIds, effect.sceneId]);
  return enterScene(pkg, candidate, choice.targetSceneId);
}

export function startUnit(pkg: ReadingPackage, session: ReadingSession, unitId: string): NavigationResult {
  const projection = projectReadingPackage(pkg, session);
  const unit = projection.units.find((item) => item.id === unitId);
  const entry = unit ? projection.scenes.find((scene) => scene.unitId === unit.id && conditionMatches(scene.entryCondition, session)) : null;
  return entry ? enterScene(pkg, session, entry.id, false) : unchanged(session, "unit_not_available");
}

export function rewindToScene(pkg: ReadingPackage, session: ReadingSession, sceneId: string): NavigationResult {
  if (sceneId !== session.sceneId && !session.readSceneIds.includes(sceneId)) return unchanged(session, "scene_not_read");
  return enterScene(pkg, session, sceneId, false);
}

export function selectSlide(pkg: ReadingPackage, session: ReadingSession, slideId: string): NavigationResult {
  const slide = projectReadingPackage(pkg, session).slides.find((item) => item.id === slideId);
  if (!slide) return unchanged(session, "slide_not_available");
  if (slideId === session.slideId && session.slideStep === 0) return unchanged(session, "slide_unchanged");
  // Courseware has its own cursor; switching pages must not move the novel cursor.
  return changed({ ...session, slideId, slideStep: 0 });
}

export function stepSlide(pkg: ReadingPackage, session: ReadingSession, direction: 1 | -1): NavigationResult {
  const view = getSlideView(pkg, session);
  if (!view.slide || (direction !== 1 && direction !== -1)) return unchanged(session, "slide_not_available");
  const max = view.note?.revealSteps.length ?? 0;
  const nextStep = session.slideStep + direction;
  if (nextStep >= 0 && nextStep <= max) return changed({ ...session, slideStep: nextStep });
  const slides = projectReadingPackage(pkg, session).slides.slice().sort((a, b) => a.order - b.order || a.id.localeCompare(b.id, "en"));
  const nextIndex = view.index + direction;
  const next = nextIndex >= 0 ? slides.at(nextIndex) : undefined;
  if (!next) return unchanged(session, direction === 1 ? "last_slide" : "first_slide");
  return changed({ ...session, slideId: next.id, slideStep: direction === 1 ? 0 : projectReadingPackage(pkg, session).notes.find((note) => note.slideId === next.id)?.revealSteps.length ?? 0 });
}

export function answerCheckpoint(pkg: ReadingPackage, session: ReadingSession, checkpointId: string, optionId: string): NavigationResult {
  const checkpoint = projectReadingPackage(pkg, session).checkpoints.find((item) => item.id === checkpointId);
  if (!checkpoint?.options.some((option) => option.id === optionId)) return unchanged(session, "checkpoint_option_not_available");
  const attempt: ExerciseAttempt = { checkpointId, optionId, outcome: checkpoint.kind === "self_assessment" ? "self_assessed" : checkpoint.correctOptionIds.includes(optionId) ? "correct" : "incorrect" };
  return changed({ ...session, attempts: [...session.attempts, attempt] });
}

export function skipCheckpoint(pkg: ReadingPackage, session: ReadingSession, checkpointId: string): NavigationResult {
  if (!projectReadingPackage(pkg, session).checkpoints.some(checkpoint => checkpoint.id === checkpointId)) return unchanged(session, "checkpoint_not_available");
  return changed({ ...session, attempts: [...session.attempts, { checkpointId, optionId: null, outcome: "skipped" }] });
}

function readSettings(input: unknown): PresentationSettings {
  if (!isPlainObject(input) || Object.keys(input).length !== Object.keys(DEFAULT_PRESENTATION_SETTINGS).length || Object.keys(input).some((key) => !Object.hasOwn(DEFAULT_PRESENTATION_SETTINGS, key))) throw new Error("reading_settings_invalid");
  const font = input.fontSize;
  const line = input.lineHeight;
  const speed = input.textSpeed;
  const volume = input.volume;
  if (font !== 16 && font !== 18 && font !== 20 && font !== 22) throw new Error("reading_font_invalid");
  if (line !== 1.5 && line !== 1.8 && line !== 2) throw new Error("reading_line_height_invalid");
  if (speed !== "instant" && speed !== "slow" && speed !== "normal" && speed !== "fast") throw new Error("reading_speed_invalid");
  if (typeof volume !== "number" || !Number.isFinite(volume) || volume < 0 || volume > 1) throw new Error("reading_volume_invalid");
  const bool = (key: string) => { const value = new Map(Object.entries(input)).get(key); if (typeof value !== "boolean") throw new Error(`reading_setting_invalid:${key}`); return value; };
  return { fontSize: font, lineHeight: line, textSpeed: speed, volume,
    autoPlay: bool("autoPlay"), skipReadOnly: bool("skipReadOnly"), reducedMotion: bool("reducedMotion"), highContrast: bool("highContrast"), showCharacters: bool("showCharacters"), showNotes: bool("showNotes") };
}

export function updateSettings(session: ReadingSession, patch: Partial<PresentationSettings>): NavigationResult {
  try { return changed({ ...session, settings: readSettings({ ...session.settings, ...patch }) }); }
  catch { return unchanged(session, "settings_invalid"); }
}

export function addBookmark(pkg: ReadingPackage, session: ReadingSession, label: string): NavigationResult {
  if (session.bookmarks.length >= 100 || !getPlayerView(pkg, session).scene || !getSlideView(pkg, session).slide) return unchanged(session, "bookmark_not_available");
  const id = `bookmark_${session.bookmarks.length + 1}`;
  if (session.bookmarks.some((bookmark) => bookmark.id === id)) return unchanged(session, "bookmark_id_conflict");
  const bookmark: Bookmark = { id, label: Array.from(label.trim() || `阅读位置 ${session.bookmarks.length + 1}`).slice(0, 80).join(""), sceneId: session.sceneId, beatIndex: session.beatIndex, slideId: session.slideId, worldId: session.worldId };
  return changed({ ...session, bookmarks: [...session.bookmarks, bookmark] });
}

export function restoreBookmark(pkg: ReadingPackage, session: ReadingSession, bookmarkId: string): NavigationResult {
  const bookmark = session.bookmarks.find((item) => item.id === bookmarkId && item.worldId === session.worldId);
  if (!bookmark) return unchanged(session, "bookmark_not_available");
  const result = enterScene(pkg, session, bookmark.sceneId, false);
  if (!result.changed || !projectReadingPackage(pkg, session).slides.some((slide) => slide.id === bookmark.slideId)) return unchanged(session, result.reason ?? "bookmark_locked");
  return changed({ ...result.session, beatIndex: bookmark.beatIndex, slideId: bookmark.slideId, slideStep: 0 });
}

export function setRevealBoundary(pkg: ReadingPackage, session: ReadingSession, boundary: number): NavigationResult {
  if (!Number.isInteger(boundary) || boundary < 0 || boundary > maxRevealBoundary(pkg)) return unchanged(session, "reveal_boundary_invalid");
  if (boundary === session.revealBoundary) return unchanged(session, "reveal_boundary_unchanged");
  const candidate = { ...session, revealBoundary: boundary };
  const projection = projectReadingPackage(pkg, candidate);
  const scene = projection.scenes.find((item) => item.id === candidate.sceneId) ?? projection.scenes[0];
  const slide = projection.slides.find((item) => item.id === candidate.slideId) ?? projection.slides.find((item) => item.unitId === scene?.unitId) ?? projection.slides[0];
  if (!scene || !slide) return unchanged(session, "reveal_boundary_no_entry");
  return changed({ ...candidate, sceneId: scene.id, unitId: scene.unitId, routeId: scene.routeId,
    beatIndex: scene.id === session.sceneId ? Math.min(session.beatIndex, scene.beats.length - 1) : 0,
    slideId: slide.id, slideStep: slide.id === session.slideId ? session.slideStep : 0,
    choices: session.choices.filter((item) => projection.choices.some((choice) => choice.id === item.choiceId)),
    readSceneIds: session.readSceneIds.filter((id) => projection.scenes.some((item) => item.id === id)),
    attempts: session.attempts.filter((item) => projection.checkpoints.some((checkpoint) => checkpoint.id === item.checkpointId)),
    bookmarks: session.bookmarks.filter((item) => projection.scenes.some((node) => node.id === item.sceneId) && projection.slides.some((node) => node.id === item.slideId)),
  });
}

export function reduceReadingSession(pkg: ReadingPackage, session: ReadingSession, action: SessionAction): NavigationResult {
  if (session.packageId !== pkg.meta.id || session.packageRevision !== pkg.meta.revision) return unchanged(session, "package_revision_mismatch");
  switch (action.type) {
    case "advance": return advance(pkg, session);
    case "choose": return chooseChoice(pkg, session, action.choiceId);
    case "start_unit": return startUnit(pkg, session, action.unitId);
    case "rewind": return rewindToScene(pkg, session, action.sceneId);
    case "slide": return selectSlide(pkg, session, action.slideId);
    case "slide_step": return stepSlide(pkg, session, action.direction);
    case "answer": return answerCheckpoint(pkg, session, action.checkpointId, action.optionId);
    case "skip_checkpoint": return skipCheckpoint(pkg, session, action.checkpointId);
    case "settings": return updateSettings(session, action.patch);
    case "bookmark": return addBookmark(pkg, session, action.label);
    case "restore_bookmark": return restoreBookmark(pkg, session, action.bookmarkId);
    case "reveal": return setRevealBoundary(pkg, session, action.boundary);
  }
}

/** Import is an explicit parser: no user JSON is cast to a ReadingSession. */
export function restoreReadingSession(pkg: ReadingPackage, input: unknown): ReadingSession {
  if (!isPlainObject(input)) throw new Error("reading_session_invalid");
  const expected = ["packageId", "packageRevision", "worldId", "routeId", "revealBoundary", "unitId", "sceneId", "beatIndex", "slideId", "slideStep", "choices", "readSceneIds", "attempts", "settings", "bookmarks"];
  if (Object.keys(input).length !== expected.length || Object.keys(input).some((key) => !expected.includes(key))) throw new Error("reading_session_unknown_fields");
  const string = (value: unknown, name: string) => { if (typeof value !== "string" || value.length > 1000) throw new Error(`reading_session_invalid:${name}`); return value; };
  const integer = (value: unknown, name: string) => { if (typeof value !== "number" || !Number.isInteger(value) || value < 0 || value > 1000000) throw new Error(`reading_session_invalid:${name}`); return value; };
  const array = (value: unknown, name: string, max = 10000): unknown[] => { if (!Array.isArray(value) || value.length > max) throw new Error(`reading_session_invalid:${name}`); return value; };
  const object = (value: unknown, keys: string[], name: string): Record<string, unknown> => { if (!isPlainObject(value) || Object.keys(value).length !== keys.length || Object.keys(value).some((key) => !keys.includes(key))) throw new Error(`reading_session_invalid:${name}`); return value; };
  const choices: ChoiceRecord[] = array(input.choices, "choices").map((value) => { const row = object(value, ["choiceId", "sceneId", "worldId"], "choice"); return { choiceId: string(row.choiceId, "choiceId"), sceneId: string(row.sceneId, "choice.sceneId"), worldId: string(row.worldId, "choice.worldId") }; });
  const attempts: ExerciseAttempt[] = array(input.attempts, "attempts").map((value) => {
    const row = object(value, ["checkpointId", "optionId", "outcome"], "attempt"); const outcome = row.outcome;
    if (outcome !== "correct" && outcome !== "incorrect" && outcome !== "skipped" && outcome !== "self_assessed") throw new Error("reading_session_outcome_invalid");
    return { checkpointId: string(row.checkpointId, "checkpointId"), optionId: row.optionId === null ? null : string(row.optionId, "optionId"), outcome };
  });
  const bookmarks: Bookmark[] = array(input.bookmarks, "bookmarks", 100).map((value) => { const row = object(value, ["id", "label", "sceneId", "beatIndex", "slideId", "worldId"], "bookmark"); return { id: string(row.id, "bookmark.id"), label: string(row.label, "bookmark.label"), sceneId: string(row.sceneId, "bookmark.sceneId"), beatIndex: integer(row.beatIndex, "bookmark.beatIndex"), slideId: string(row.slideId, "bookmark.slideId"), worldId: string(row.worldId, "bookmark.worldId") }; });
  const session: ReadingSession = {
    packageId: string(input.packageId, "packageId"), packageRevision: integer(input.packageRevision, "packageRevision"), worldId: string(input.worldId, "worldId"), routeId: string(input.routeId, "routeId"),
    revealBoundary: integer(input.revealBoundary, "revealBoundary"), unitId: string(input.unitId, "unitId"), sceneId: string(input.sceneId, "sceneId"), beatIndex: integer(input.beatIndex, "beatIndex"), slideId: string(input.slideId, "slideId"), slideStep: integer(input.slideStep, "slideStep"),
    choices, readSceneIds: array(input.readSceneIds, "readSceneIds").map((id) => string(id, "readSceneId")), attempts, settings: readSettings(input.settings), bookmarks,
  };
  if (session.packageId !== pkg.meta.id || session.packageRevision !== pkg.meta.revision || session.revealBoundary > maxRevealBoundary(pkg)) throw new Error("reading_session_package_mismatch");
  const world = pkg.meta.worlds.find((row) => row.id === session.worldId);
  if (!world) throw new Error("reading_session_world_invalid");
  const projection = projectReadingPackage(pkg, session);
  const scene = projection.scenes.find((row) => row.id === session.sceneId && row.unitId === session.unitId && row.routeId === session.routeId);
  const slide = projection.slides.find((row) => row.id === session.slideId);
  const note = projection.notes.find((row) => row.slideId === session.slideId);
  if (!scene || !slide || session.beatIndex >= scene.beats.length || session.slideStep > (note?.revealSteps.length ?? 0)) throw new Error("reading_session_cursor_invalid");
  for (const choice of choices) if (choice.worldId !== world.id || !projection.choices.some((row) => row.id === choice.choiceId && row.fromSceneId === choice.sceneId)) throw new Error("reading_session_choice_invalid");
  if (new Set(session.readSceneIds).size !== session.readSceneIds.length || session.readSceneIds.some((id) => !projection.scenes.some((row) => row.id === id))) throw new Error("reading_session_history_invalid");
  for (const attempt of attempts) {
    const checkpoint = projection.checkpoints.find((row) => row.id === attempt.checkpointId);
    if (!checkpoint || (attempt.optionId === null ? attempt.outcome !== "skipped" : !checkpoint.options.some((row) => row.id === attempt.optionId))) throw new Error("reading_session_attempt_invalid");
    const expectedOutcome = attempt.optionId === null ? "skipped" : checkpoint.kind === "self_assessment" ? "self_assessed" : checkpoint.correctOptionIds.includes(attempt.optionId) ? "correct" : "incorrect";
    if (attempt.outcome !== expectedOutcome) throw new Error("reading_session_forged_outcome");
  }
  if (new Set(bookmarks.map((item) => item.id)).size !== bookmarks.length) throw new Error("reading_session_bookmark_duplicate");
  for (const bookmark of bookmarks) {
    const target = projection.scenes.find((row) => row.id === bookmark.sceneId);
    if (bookmark.worldId !== world.id || !target || bookmark.beatIndex >= target.beats.length || !projection.slides.some((row) => row.id === bookmark.slideId)) throw new Error("reading_session_bookmark_invalid");
  }
  return session;
}
