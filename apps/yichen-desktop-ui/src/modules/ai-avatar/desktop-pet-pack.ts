export const CODEX_PET_MANIFEST_FILE = "pet.json" as const;
export const CODEX_PET_WEBP_SPRITESHEET_FILE = "spritesheet.webp" as const;
export const CODEX_PET_PNG_SPRITESHEET_FILE = "spritesheet.png" as const;
export const YICHEN_DESKTOP_ACTIONS_FILE = "desktop-actions.json" as const;

export const CODEX_PET_SPRITE_VERSION = 2 as const;
export const CODEX_PET_CELL_WIDTH = 192 as const;
export const CODEX_PET_CELL_HEIGHT = 208 as const;
export const CODEX_PET_ATLAS_COLUMNS = 8 as const;
export const CODEX_PET_ATLAS_ROWS = 11 as const;
export const CODEX_PET_ATLAS_WIDTH =
  CODEX_PET_CELL_WIDTH * CODEX_PET_ATLAS_COLUMNS;
export const CODEX_PET_ATLAS_HEIGHT =
  CODEX_PET_CELL_HEIGHT * CODEX_PET_ATLAS_ROWS;

export const CODEX_PET_STANDARD_ROW_NAMES = [
  "idle",
  "running-right",
  "running-left",
  "waving",
  "jumping",
  "failed",
  "waiting",
  "running",
  "review",
] as const;

export type CodexPetStandardRow = (typeof CODEX_PET_STANDARD_ROW_NAMES)[number];

export type CodexPetStandardRowDefinition = Readonly<{
  rowIndex: number;
  usedColumns: number;
  frameDurationsMs: readonly number[];
}>;

export const CODEX_PET_STANDARD_ROWS: Readonly<
  Record<CodexPetStandardRow, CodexPetStandardRowDefinition>
> = {
  idle: {
    rowIndex: 0,
    usedColumns: 6,
    frameDurationsMs: [280, 110, 110, 140, 140, 320],
  },
  "running-right": {
    rowIndex: 1,
    usedColumns: 8,
    frameDurationsMs: [120, 120, 120, 120, 120, 120, 120, 220],
  },
  "running-left": {
    rowIndex: 2,
    usedColumns: 8,
    frameDurationsMs: [120, 120, 120, 120, 120, 120, 120, 220],
  },
  waving: {
    rowIndex: 3,
    usedColumns: 4,
    frameDurationsMs: [140, 140, 140, 280],
  },
  jumping: {
    rowIndex: 4,
    usedColumns: 5,
    frameDurationsMs: [140, 140, 140, 140, 280],
  },
  failed: {
    rowIndex: 5,
    usedColumns: 8,
    frameDurationsMs: [140, 140, 140, 140, 140, 140, 140, 240],
  },
  waiting: {
    rowIndex: 6,
    usedColumns: 6,
    frameDurationsMs: [150, 150, 150, 150, 150, 260],
  },
  running: {
    rowIndex: 7,
    usedColumns: 6,
    frameDurationsMs: [120, 120, 120, 120, 120, 220],
  },
  review: {
    rowIndex: 8,
    usedColumns: 6,
    frameDurationsMs: [150, 150, 150, 150, 150, 280],
  },
};

export const CODEX_PET_LOOK_DIRECTION_NAMES = [
  "000",
  "022.5",
  "045",
  "067.5",
  "090",
  "112.5",
  "135",
  "157.5",
  "180",
  "202.5",
  "225",
  "247.5",
  "270",
  "292.5",
  "315",
  "337.5",
] as const;

export type CodexPetLookDirection =
  (typeof CODEX_PET_LOOK_DIRECTION_NAMES)[number];

export type CodexPetLookCell = Readonly<{
  direction: CodexPetLookDirection;
  rowIndex: 9 | 10;
  columnIndex: number;
}>;

export const CODEX_PET_LOOK_CELLS: readonly CodexPetLookCell[] =
  CODEX_PET_LOOK_DIRECTION_NAMES.map((direction, index) => ({
    direction,
    rowIndex: index < CODEX_PET_ATLAS_COLUMNS ? 9 : 10,
    columnIndex: index % CODEX_PET_ATLAS_COLUMNS,
  })) as readonly CodexPetLookCell[];

export type CodexPetSpritesheetFile =
  | typeof CODEX_PET_WEBP_SPRITESHEET_FILE
  | typeof CODEX_PET_PNG_SPRITESHEET_FILE;

export type CodexPetManifest = Readonly<{
  id: string;
  displayName: string;
  description: string;
  spriteVersionNumber: typeof CODEX_PET_SPRITE_VERSION;
  spritesheetPath: CodexPetSpritesheetFile;
}>;

export type CodexPetSpritesheetDescriptor = Readonly<{
  fileName: CodexPetSpritesheetFile;
  width: typeof CODEX_PET_ATLAS_WIDTH;
  height: typeof CODEX_PET_ATLAS_HEIGHT;
  mimeType: "image/png" | "image/webp";
}>;

export const DESKTOP_PET_ACTION_CUES = [
  "processing",
  "thinking",
  "tool",
  "reply",
  "idle",
  "wave",
  "jump",
  "fail",
  "wait",
  "work",
  "review",
  "roam-left",
  "roam-right",
  "climb-window",
  "grab",
  "drag-left",
  "drag-right",
  "throw",
  "recover",
  "speaking",
] as const;

export type DesktopPetActionCue = (typeof DESKTOP_PET_ACTION_CUES)[number];

export const YICHEN_DESKTOP_ACTION_MAPPING_CUES = [
  "roam-left",
  "roam-right",
  "climb-window",
  "grab",
  "drag-left",
  "drag-right",
  "throw",
  "recover",
  "speaking",
] as const;

export type YichenDesktopActionMappingCue =
  (typeof YICHEN_DESKTOP_ACTION_MAPPING_CUES)[number];

export const YICHEN_DESKTOP_ACTIONS_SCHEMA_VERSION = 1 as const;

/**
 * Optional Yichen adapter for Codex rows. This does not add rows, assets,
 * commands, or paths to the canonical Codex v2 package.
 */
export type YichenDesktopActionsMetadata = Readonly<{
  schemaVersion: typeof YICHEN_DESKTOP_ACTIONS_SCHEMA_VERSION;
  rowMappings: Readonly<
    Partial<Record<YichenDesktopActionMappingCue, CodexPetStandardRow>>
  >;
}>;

export type DesktopPetActionPlayback = "loop" | "once";
export type DesktopPetMouthMode = "atlas" | "fixed-open";

export type ResolvedDesktopPetAction = Readonly<{
  cue: DesktopPetActionCue;
  row: CodexPetStandardRow;
  rowIndex: number;
  usedColumns: number;
  frameDurationsMs: readonly number[];
  playback: DesktopPetActionPlayback;
  mouthMode: DesktopPetMouthMode;
}>;

export type DesktopPetPack = Readonly<{
  manifest: CodexPetManifest;
  spritesheet: CodexPetSpritesheetDescriptor;
  desktopActions: YichenDesktopActionsMetadata;
  desktopActionsSource: "codex-v2-fallback" | "desktop-actions.json";
}>;

export type DesktopPetPackValidationIssue = Readonly<{
  code:
    | "invalid_document"
    | "invalid_field"
    | "invalid_manifest"
    | "invalid_spritesheet"
    | "invalid_desktop_actions";
  field: string;
  message: string;
}>;

export type DesktopPetPackValidationResult<T> =
  | Readonly<{ ok: true; value: T }>
  | Readonly<{
      ok: false;
      errors: readonly DesktopPetPackValidationIssue[];
    }>;

const MAX_MANIFEST_JSON_LENGTH = 64 * 1024;
const MAX_ACTIONS_JSON_LENGTH = 32 * 1024;
const SAFE_ID = /^[a-z0-9](?:[a-z0-9_-]{0,62}[a-z0-9])?$/;

const DEFAULT_ACTION_ROWS: Readonly<
  Record<DesktopPetActionCue, CodexPetStandardRow>
> = {
  processing: "running",
  thinking: "review",
  tool: "running",
  reply: "waving",
  idle: "idle",
  wave: "waving",
  jump: "jumping",
  fail: "failed",
  wait: "waiting",
  work: "running",
  review: "review",
  "roam-left": "running-left",
  "roam-right": "running-right",
  "climb-window": "jumping",
  grab: "waiting",
  "drag-left": "running-left",
  "drag-right": "running-right",
  throw: "jumping",
  recover: "failed",
  speaking: "waving",
};

const LOOPING_ACTIONS: ReadonlySet<DesktopPetActionCue> = new Set([
  "processing",
  "thinking",
  "tool",
  "reply",
  "idle",
  "wait",
  "work",
  "review",
  "roam-left",
  "roam-right",
  "grab",
  "drag-left",
  "drag-right",
  "speaking",
]);

const FIXED_OPEN_MOUTH_ACTIONS: ReadonlySet<DesktopPetActionCue> = new Set([
  "reply",
  "speaking",
]);

const DEFAULT_DESKTOP_ACTIONS: YichenDesktopActionsMetadata = {
  schemaVersion: YICHEN_DESKTOP_ACTIONS_SCHEMA_VERSION,
  rowMappings: {},
};

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function issue(
  code: DesktopPetPackValidationIssue["code"],
  field: string,
  message: string,
): DesktopPetPackValidationIssue {
  return { code, field, message };
}

function failure<T>(
  ...errors: readonly DesktopPetPackValidationIssue[]
): DesktopPetPackValidationResult<T> {
  return { ok: false, errors };
}

function parseJsonRecord(
  input: unknown,
  field: string,
  maximumLength: number,
): DesktopPetPackValidationResult<Record<string, unknown>> {
  try {
    if (typeof input === "string") {
      if (input.length === 0 || input.length > maximumLength) {
        return failure(
          issue(
            "invalid_document",
            field,
            `${field} must be non-empty and at most ${maximumLength} characters`,
          ),
        );
      }
      const parsed = JSON.parse(input) as unknown;
      return isRecord(parsed)
        ? { ok: true, value: parsed }
        : failure(
            issue(
              "invalid_document",
              field,
              `${field} must contain one JSON object`,
            ),
          );
    }
    return isRecord(input)
      ? { ok: true, value: input }
      : failure(
          issue(
            "invalid_document",
            field,
            `${field} must be a JSON object or JSON object string`,
          ),
        );
  } catch {
    return failure(
      issue("invalid_document", field, `${field} could not be read safely`),
    );
  }
}

function ownValue(source: Record<string, unknown>, key: string): unknown {
  return Object.hasOwn(source, key) ? source[key] : undefined;
}

function hasUnsafeDisplayCharacter(value: string): boolean {
  for (const character of value) {
    const codePoint = character.codePointAt(0);
    if (
      codePoint === undefined ||
      codePoint <= 0x1f ||
      codePoint === 0x7f ||
      (codePoint >= 0x202a && codePoint <= 0x202e) ||
      (codePoint >= 0x2066 && codePoint <= 0x2069)
    ) {
      return true;
    }
  }
  return false;
}

function normalizedDisplayText(
  value: unknown,
  maximumLength: number,
): string | null {
  if (typeof value !== "string") return null;
  const normalized = value.trim();
  return normalized.length > 0 &&
    normalized.length <= maximumLength &&
    !hasUnsafeDisplayCharacter(normalized)
    ? normalized
    : null;
}

function isCodexPetSpritesheetFile(
  value: unknown,
): value is CodexPetSpritesheetFile {
  return (
    value === CODEX_PET_WEBP_SPRITESHEET_FILE ||
    value === CODEX_PET_PNG_SPRITESHEET_FILE
  );
}

function isCodexPetStandardRow(value: unknown): value is CodexPetStandardRow {
  return CODEX_PET_STANDARD_ROW_NAMES.includes(value as CodexPetStandardRow);
}

function isDesktopPetActionCue(value: unknown): value is DesktopPetActionCue {
  return DESKTOP_PET_ACTION_CUES.includes(value as DesktopPetActionCue);
}

function isYichenDesktopActionMappingCue(
  value: unknown,
): value is YichenDesktopActionMappingCue {
  return YICHEN_DESKTOP_ACTION_MAPPING_CUES.includes(
    value as YichenDesktopActionMappingCue,
  );
}

export function validateCodexPetManifest(
  input: unknown,
): DesktopPetPackValidationResult<CodexPetManifest> {
  const parsed = parseJsonRecord(
    input,
    CODEX_PET_MANIFEST_FILE,
    MAX_MANIFEST_JSON_LENGTH,
  );
  if (!parsed.ok) return parsed;

  try {
    const idValue = ownValue(parsed.value, "id");
    const displayName = normalizedDisplayText(
      ownValue(parsed.value, "displayName"),
      80,
    );
    const description = normalizedDisplayText(
      ownValue(parsed.value, "description"),
      500,
    );
    const spriteVersionNumber = ownValue(parsed.value, "spriteVersionNumber");
    const spritesheetPath = ownValue(parsed.value, "spritesheetPath");
    const errors: DesktopPetPackValidationIssue[] = [];

    if (typeof idValue !== "string" || !SAFE_ID.test(idValue)) {
      errors.push(
        issue(
          "invalid_manifest",
          "pet.json.id",
          "id must be a lowercase alphanumeric, underscore, or hyphen identifier",
        ),
      );
    }
    if (displayName === null) {
      errors.push(
        issue(
          "invalid_manifest",
          "pet.json.displayName",
          "displayName must be safe text with 1 to 80 characters",
        ),
      );
    }
    if (description === null) {
      errors.push(
        issue(
          "invalid_manifest",
          "pet.json.description",
          "description must be safe text with 1 to 500 characters",
        ),
      );
    }
    if (spriteVersionNumber !== CODEX_PET_SPRITE_VERSION) {
      errors.push(
        issue(
          "invalid_manifest",
          "pet.json.spriteVersionNumber",
          "spriteVersionNumber must be 2",
        ),
      );
    }
    if (!isCodexPetSpritesheetFile(spritesheetPath)) {
      errors.push(
        issue(
          "invalid_manifest",
          "pet.json.spritesheetPath",
          "spritesheetPath must be spritesheet.webp or spritesheet.png",
        ),
      );
    }
    if (
      errors.length > 0 ||
      typeof idValue !== "string" ||
      displayName === null ||
      description === null ||
      !isCodexPetSpritesheetFile(spritesheetPath)
    ) {
      return { ok: false, errors };
    }
    return {
      ok: true,
      value: {
        id: idValue,
        displayName,
        description,
        spriteVersionNumber: CODEX_PET_SPRITE_VERSION,
        spritesheetPath,
      },
    };
  } catch {
    return failure(
      issue(
        "invalid_manifest",
        CODEX_PET_MANIFEST_FILE,
        "pet.json could not be read safely",
      ),
    );
  }
}

export function validateCodexPetSpritesheetDescriptor(
  input: unknown,
  expectedFileName?: CodexPetSpritesheetFile,
): DesktopPetPackValidationResult<CodexPetSpritesheetDescriptor> {
  if (!isRecord(input)) {
    return failure(
      issue(
        "invalid_spritesheet",
        "spritesheet",
        "spritesheet descriptor must be an object",
      ),
    );
  }

  try {
    const fileName = ownValue(input, "fileName");
    const width = ownValue(input, "width");
    const height = ownValue(input, "height");
    const mimeType = ownValue(input, "mimeType");
    const errors: DesktopPetPackValidationIssue[] = [];

    if (
      !isCodexPetSpritesheetFile(fileName) ||
      (expectedFileName !== undefined && fileName !== expectedFileName)
    ) {
      errors.push(
        issue(
          "invalid_spritesheet",
          "spritesheet.fileName",
          "fileName must exactly match the manifest spritesheet basename",
        ),
      );
    }
    if (width !== CODEX_PET_ATLAS_WIDTH) {
      errors.push(
        issue(
          "invalid_spritesheet",
          "spritesheet.width",
          `width must be ${CODEX_PET_ATLAS_WIDTH}`,
        ),
      );
    }
    if (height !== CODEX_PET_ATLAS_HEIGHT) {
      errors.push(
        issue(
          "invalid_spritesheet",
          "spritesheet.height",
          `height must be ${CODEX_PET_ATLAS_HEIGHT}`,
        ),
      );
    }

    const expectedMimeType =
      fileName === CODEX_PET_PNG_SPRITESHEET_FILE
        ? "image/png"
        : fileName === CODEX_PET_WEBP_SPRITESHEET_FILE
          ? "image/webp"
          : null;
    if (expectedMimeType === null || mimeType !== expectedMimeType) {
      errors.push(
        issue(
          "invalid_spritesheet",
          "spritesheet.mimeType",
          "mimeType must match the PNG or WebP spritesheet extension",
        ),
      );
    }

    if (
      errors.length > 0 ||
      !isCodexPetSpritesheetFile(fileName) ||
      expectedMimeType === null ||
      mimeType !== expectedMimeType
    ) {
      return { ok: false, errors };
    }
    return {
      ok: true,
      value: {
        fileName,
        width: CODEX_PET_ATLAS_WIDTH,
        height: CODEX_PET_ATLAS_HEIGHT,
        mimeType: expectedMimeType,
      },
    };
  } catch {
    return failure(
      issue(
        "invalid_spritesheet",
        "spritesheet",
        "spritesheet descriptor could not be read safely",
      ),
    );
  }
}

export function validateYichenDesktopActionsMetadata(
  input: unknown,
): DesktopPetPackValidationResult<YichenDesktopActionsMetadata> {
  if (input === undefined || input === null) {
    return { ok: true, value: DEFAULT_DESKTOP_ACTIONS };
  }

  const parsed = parseJsonRecord(
    input,
    YICHEN_DESKTOP_ACTIONS_FILE,
    MAX_ACTIONS_JSON_LENGTH,
  );
  if (!parsed.ok) return parsed;

  try {
    const allowedTopLevelKeys = new Set(["schemaVersion", "rowMappings"]);
    const unknownTopLevelKeys = Object.keys(parsed.value).filter(
      (key) => !allowedTopLevelKeys.has(key),
    );
    const schemaVersion = ownValue(parsed.value, "schemaVersion");
    const rowMappingsValue = ownValue(parsed.value, "rowMappings");
    const errors: DesktopPetPackValidationIssue[] = [];

    if (unknownTopLevelKeys.length > 0) {
      errors.push(
        issue(
          "invalid_desktop_actions",
          YICHEN_DESKTOP_ACTIONS_FILE,
          `unsupported metadata fields: ${unknownTopLevelKeys.join(", ")}`,
        ),
      );
    }
    if (schemaVersion !== YICHEN_DESKTOP_ACTIONS_SCHEMA_VERSION) {
      errors.push(
        issue(
          "invalid_desktop_actions",
          "desktop-actions.json.schemaVersion",
          "schemaVersion must be 1",
        ),
      );
    }
    if (!isRecord(rowMappingsValue)) {
      errors.push(
        issue(
          "invalid_desktop_actions",
          "desktop-actions.json.rowMappings",
          "rowMappings must be an object",
        ),
      );
      return { ok: false, errors };
    }

    const rowMappings: Partial<
      Record<YichenDesktopActionMappingCue, CodexPetStandardRow>
    > = {};
    for (const key of Object.keys(rowMappingsValue)) {
      if (!isYichenDesktopActionMappingCue(key)) {
        errors.push(
          issue(
            "invalid_desktop_actions",
            `desktop-actions.json.rowMappings.${key}`,
            "only fixed Yichen desktop action cues may be mapped",
          ),
        );
        continue;
      }
      const row = ownValue(rowMappingsValue, key);
      if (!isCodexPetStandardRow(row)) {
        errors.push(
          issue(
            "invalid_desktop_actions",
            `desktop-actions.json.rowMappings.${key}`,
            "an action may only map to one canonical Codex animation row",
          ),
        );
        continue;
      }
      rowMappings[key] = row;
    }

    if (errors.length > 0) return { ok: false, errors };
    return {
      ok: true,
      value: {
        schemaVersion: YICHEN_DESKTOP_ACTIONS_SCHEMA_VERSION,
        rowMappings,
      },
    };
  } catch {
    return failure(
      issue(
        "invalid_desktop_actions",
        YICHEN_DESKTOP_ACTIONS_FILE,
        "desktop-actions.json could not be read safely",
      ),
    );
  }
}

export function resolveCodexPetLookDirection(
  direction: unknown,
): CodexPetLookCell | null {
  if (
    !CODEX_PET_LOOK_DIRECTION_NAMES.includes(direction as CodexPetLookDirection)
  ) {
    return null;
  }
  return (
    CODEX_PET_LOOK_CELLS.find((cell) => cell.direction === direction) ?? null
  );
}

export function resolveDesktopPetAction(
  cue: unknown,
  desktopActionsInput?: unknown,
): ResolvedDesktopPetAction | null {
  if (!isDesktopPetActionCue(cue)) return null;
  const desktopActions =
    validateYichenDesktopActionsMetadata(desktopActionsInput);
  if (!desktopActions.ok) return null;

  const customRow = isYichenDesktopActionMappingCue(cue)
    ? desktopActions.value.rowMappings[cue]
    : undefined;
  const row = customRow ?? DEFAULT_ACTION_ROWS[cue];
  const definition = CODEX_PET_STANDARD_ROWS[row];
  return {
    cue,
    row,
    rowIndex: definition.rowIndex,
    usedColumns: definition.usedColumns,
    frameDurationsMs: definition.frameDurationsMs,
    playback: LOOPING_ACTIONS.has(cue) ? "loop" : "once",
    mouthMode: FIXED_OPEN_MOUTH_ACTIONS.has(cue) ? "fixed-open" : "atlas",
  };
}

export function validateDesktopPetPack(
  input: unknown,
): DesktopPetPackValidationResult<DesktopPetPack> {
  if (!isRecord(input)) {
    return failure(
      issue(
        "invalid_document",
        "pack",
        "desktop pet pack input must be an object",
      ),
    );
  }

  try {
    const petJson = ownValue(input, "petJson");
    const spritesheetInput = ownValue(input, "spritesheet");
    const desktopActionsInput = ownValue(input, "desktopActionsJson");
    const manifest = validateCodexPetManifest(petJson);
    const spritesheet = validateCodexPetSpritesheetDescriptor(
      spritesheetInput,
      manifest.ok ? manifest.value.spritesheetPath : undefined,
    );
    const desktopActions =
      validateYichenDesktopActionsMetadata(desktopActionsInput);
    const errors = [
      ...(manifest.ok ? [] : manifest.errors),
      ...(spritesheet.ok ? [] : spritesheet.errors),
      ...(desktopActions.ok ? [] : desktopActions.errors),
    ];
    if (
      errors.length > 0 ||
      !manifest.ok ||
      !spritesheet.ok ||
      !desktopActions.ok
    ) {
      return { ok: false, errors };
    }
    return {
      ok: true,
      value: {
        manifest: manifest.value,
        spritesheet: spritesheet.value,
        desktopActions: desktopActions.value,
        desktopActionsSource:
          desktopActionsInput === undefined || desktopActionsInput === null
            ? "codex-v2-fallback"
            : "desktop-actions.json",
      },
    };
  } catch {
    return failure(
      issue(
        "invalid_document",
        "pack",
        "desktop pet pack input could not be read safely",
      ),
    );
  }
}
