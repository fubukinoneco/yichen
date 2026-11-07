import {
  lstat,
  readdir,
  readFile,
  realpath,
  writeFile,
} from "node:fs/promises";
import { basename, dirname, isAbsolute, relative, resolve, sep } from "node:path";
import { pathToFileURL } from "node:url";

import ts from "typescript";

export const repositoryRoot = resolve(import.meta.dirname, "../..");
export const defaultSystemRoot = resolve(repositoryRoot, "components/system");
export const defaultGeneratedPath = resolve(
  repositoryRoot,
  "apps/yichen-desktop-ui/src/components/generated-author-renderers.ts",
);
export const defaultGeneratedLimitsPath = resolve(
  repositoryRoot,
  "apps/yichen-desktop-ui/src/components/component-authoring-limits.generated.ts",
);
export const defaultModuleRoot = resolve(
  repositoryRoot,
  "apps/yichen-desktop-ui/src/modules",
);
export const defaultGeneratedModuleLifecyclePath = resolve(
  defaultModuleRoot,
  "generated-module-lifecycle-registrations.ts",
);
const authoringLimitsPath = resolve(
  repositoryRoot,
  "components/COMPONENT_AUTHORING_LIMITS.json",
);
const authoringLimits = JSON.parse(await readFile(authoringLimitsPath, "utf8"));
if (
  authoringLimits === null ||
  typeof authoringLimits !== "object" ||
  Array.isArray(authoringLimits) ||
  Object.keys(authoringLimits).length !== 1 ||
  !Number.isSafeInteger(authoringLimits.style_max_bytes) ||
  authoringLimits.style_max_bytes < 1
) {
  throw new Error(`${authoringLimitsPath} is not a valid authoring limit set`);
}
export const componentStyleMaxBytes = authoringLimits.style_max_bytes;

const standardToolCatalog = JSON.parse(
  await readFile(
    resolve(repositoryRoot, "components/STANDARD_TOOL_CATALOG.json"),
    "utf8",
  ),
);
const knownStandardToolFeatureSlicesByPackage = new Map(
  standardToolCatalog.availability.map((entry) => [
    entry.dependency_id,
    new Set(entry.feature_slices),
  ]),
);

const COMPONENT_ID_PATTERN = /^[a-z0-9]+(?:[._-][a-z0-9]+)*$/u;
const COMPONENT_FEATURE_SLICE_PATTERN = /^[a-z0-9_]+(?:\.[a-z0-9_]+)+$/u;
const MODULE_RENDERER_ID_PATTERN = /^[a-z][a-z0-9_]{1,63}$/u;
const COMPONENT_STYLE_SCOPE_PATTERN = /^\.[a-z][a-z0-9-]{2,95}$/u;
const ALLOWED_COMPONENT_BARE_MODULES = new Set(["lucide-react", "react"]);
const FORBIDDEN_REACT_RUNTIME_IMPORTS = new Set([
  "cloneElement",
  "createElement",
]);
const FORBIDDEN_COMPONENT_RUNTIME_IDENTIFIERS = new Set([
  "Audio",
  "Blob",
  "BroadcastChannel",
  "Buffer",
  "EventSource",
  "File",
  "FileReader",
  "Function",
  "Image",
  "MediaSource",
  "Notification",
  "Proxy",
  "RTCPeerConnection",
  "Reflect",
  "SharedArrayBuffer",
  "SharedWorker",
  "URL",
  "WebAssembly",
  "WebSocket",
  "Worker",
  "XMLHttpRequest",
  "alert",
  "caches",
  "cancelAnimationFrame",
  "clearInterval",
  "clearTimeout",
  "confirm",
  "console",
  "createElement",
  "crypto",
  "document",
  "eval",
  "fetch",
  "frames",
  "globalThis",
  "history",
  "indexedDB",
  "localStorage",
  "location",
  "navigator",
  "open",
  "opener",
  "parent",
  "postMessage",
  "process",
  "prompt",
  "requestAnimationFrame",
  "require",
  "self",
  "sessionStorage",
  "setInterval",
  "setTimeout",
  "top",
  "window",
]);
const FORBIDDEN_COMPONENT_RUNTIME_PROPERTIES = new Set([
  "__TAURI_INTERNALS__",
  "__proto__",
  "adoptedStyleSheets",
  "after",
  "append",
  "appendChild",
  "assignedSlot",
  "attachShadow",
  "attributes",
  "before",
  "childNodes",
  "classList",
  "closest",
  "composedPath",
  "constructor",
  "contentDocument",
  "contentWindow",
  "createElement",
  "dangerouslySetInnerHTML",
  "defaultView",
  "defineProperties",
  "defineProperty",
  "getOwnPropertyDescriptor",
  "getOwnPropertyDescriptors",
  "getPrototypeOf",
  "getRootNode",
  "getElementsByClassName",
  "getElementsByName",
  "getElementsByTagName",
  "getElementsByTagNameNS",
  "elements",
  "firstChild",
  "firstElementChild",
  "files",
  "form",
  "innerHTML",
  "insertAdjacentElement",
  "insertAdjacentHTML",
  "insertAdjacentText",
  "insertBefore",
  "lastChild",
  "lastElementChild",
  "nativeEvent",
  "nextElementSibling",
  "nextSibling",
  "offsetParent",
  "outerHTML",
  "ownerDocument",
  "ownerSVGElement",
  "parentElement",
  "parentNode",
  "path",
  "prepend",
  "previousElementSibling",
  "previousSibling",
  "prototype",
  "querySelector",
  "querySelectorAll",
  "remove",
  "removeAttribute",
  "removeAttributeNS",
  "removeChild",
  "replaceChildren",
  "replaceWith",
  "sendBeacon",
  "src",
  "setAttribute",
  "setAttributeNS",
  "setPrototypeOf",
  "shadowRoot",
  "sheet",
  "srcElement",
  "style",
  "toggleAttribute",
  "view",
  "write",
  "writeln",
  "href",
]);
const FORBIDDEN_COMPONENT_JSX_ELEMENTS = new Set([
  "embed",
  "iframe",
  "link",
  "object",
  "script",
  "style",
]);
const FORBIDDEN_COMPONENT_JSX_ATTRIBUTES = new Set([
  "dangerouslySetInnerHTML",
  "ref",
  "style",
]);
const FORBIDDEN_COMPONENT_URL_ATTRIBUTES = new Set([
  "action",
  "download",
  "formAction",
  "href",
  "poster",
  "src",
  "srcDoc",
  "srcSet",
]);
const ALLOWED_COMPONENT_EFFECTS = new Set([
  "none",
  "fade_in",
  "corner_pop",
  "press_feedback",
]);
const COMPONENT_STANDARD_TOOL_MODULES = new Map(
  [
    [
      "annotation-store",
      "requireStandardAnnotationStoreTool",
      "yichen.annotation_store",
      ["annotation.records"],
    ],
    ["collection", "requireStandardCollectionTool", "yichen.collection", []],
    [
      "component-user-data",
      "requireStandardComponentUserDataTool",
      "yichen.component_user_data",
      [
        "user_data.atomic_replace",
        "user_data.delete",
        "user_data.list",
        "user_data.read",
      ],
      [
        "collectUserDataDocumentOperationGarbage",
        "componentUserDataDocumentRelativePath",
        "createComponentUserDataDocumentStore",
        "userDataDocumentSha256",
        "withComponentUserDataDocumentOperation",
      ],
    ],
    ["document-io", "requireStandardDocumentIoTool", "yichen.document_io", []],
    [
      "document-reader",
      "requireStandardDocumentReaderTool",
      "yichen.document_reader",
      ["reader.lifecycle", "reader.open"],
      ["inheritSelectedDocumentSource"],
    ],
    [
      "llm-workbench",
      "requireStandardLlmWorkbenchTool",
      "yichen.workbench",
      [],
      ["projectLlmWorkbenchRunActivity"],
    ],
    [
      "llm-workbench-recovery",
      "ComponentWorkbenchRecoveryView",
      "yichen.workbench",
      [
        "llm.task.list",
        "llm.task.get",
        "llm.task.cancel",
        "llm.task.terminal_report.pull",
        "llm.task.terminal_report.ack",
      ],
    ],
    [
      "task-image",
      "requireComponentTaskImageReader",
      "yichen.workbench",
      ["llm.task.terminal_report.pull"],
      ["inspectComponentTaskPng", "MAX_COMPONENT_TASK_IMAGE_BYTES"],
    ],
    [
      "media-player",
      "requireStandardMediaPlayerTool",
      "yichen.media_player",
      [],
    ],
    [
      "music",
      "requireStandardMusicTool",
      "yichen.music",
      [
        "music.lyrics.parse",
        "music.lyrics.sync",
        "music.playback",
        "music.source.local",
        "music.source.network",
      ],
      ["canonicalFileOpenFailure"],
    ],
    [
      "operation-feedback",
      "requireStandardFeedbackTool",
      "yichen.operation_feedback",
      [],
    ],
    [
      "system-file-picker",
      "requireStandardFilePickerTool",
      "yichen.system_file_picker",
      [],
    ],
    ["text-editor", "requireStandardTextEditorTool", "yichen.text_editor", []],
    [
      "timed-text",
      "requireStandardTimedTextTool",
      "yichen.timed_text",
      ["timed_text.parse"],
    ],
    [
      "video",
      "requireStandardVideoTool",
      "yichen.video",
      [
        "video.danmaku.fetch",
        "video.danmaku.overlay",
        "video.danmaku.parse",
        "video.playback",
        "video.source.local",
        "video.source.network",
        "video.subtitle.overlay",
        "video.subtitle.parse",
      ],
      ["canonicalFileOpenFailure"],
    ],
    [
      "spreadsheet-io",
      "requireStandardSpreadsheetIoTool",
      "yichen.spreadsheet_io",
      ["spreadsheet.export.xlsx"],
    ],
  ].map(
    ([
      moduleName,
      helperName,
      packageId,
      requiredFeatureSlices,
      additionalRuntimeValues = [],
    ]) => [
      resolve(
        repositoryRoot,
        `apps/yichen-desktop-ui/src/components/component-standard-tools/${moduleName}`,
      ),
      Object.freeze({
        helperName,
        packageId,
        requiredFeatureSlices: Object.freeze(requiredFeatureSlices),
        runtimeValueNames: Object.freeze([
          helperName,
          ...additionalRuntimeValues,
        ]),
      }),
    ],
  ),
);
const PUBLIC_FRONTEND_MODULES = new Set([
  resolve(
    repositoryRoot,
    "apps/yichen-desktop-ui/src/components/component-authoring-api",
  ),
  resolve(
    repositoryRoot,
    "apps/yichen-desktop-ui/src/components/component-host-api",
  ),
  ...COMPONENT_STANDARD_TOOL_MODULES.keys(),
]);
const COMPONENT_HOST_API_PATH = resolve(
  repositoryRoot,
  "apps/yichen-desktop-ui/src/components/component-host-api",
);
const COMPONENT_HOST_API_SOURCE_PATH = `${COMPONENT_HOST_API_PATH}.ts`;
const COMPONENT_HOST_API_TYPE_EXPORTS = new Set([
  "ComponentAuthorTimeoutHandle",
  "NotificationInput",
  "NotificationLevel",
  "StandardEffect",
]);
const COMPONENT_HOST_API_VALUE_EXPORTS = new Set([
  "cancelComponentTimeout",
  "createComponentRequestId",
  "effectAttributes",
  "publishNotification",
  "scheduleComponentTimeout",
]);
const COMPONENT_AUTHOR_SDK_MODULES = new Map([
  ["@yichen/component-sdk", resolve(repositoryRoot, "apps/yichen-desktop-ui/src/components/component-authoring-api.ts")],
  ["@yichen/component-sdk/host", `${COMPONENT_HOST_API_PATH}.ts`],
  ...[...COMPONENT_STANDARD_TOOL_MODULES.keys()].map((path) => [
    `@yichen/component-sdk/tools/${basename(path)}`, `${path}.ts`,
  ]),
]);

/** Fixed shared SDK sources only; packages cannot supply their own replacement. */
export function resolveComponentAuthorSdkImport(specifier) {
  return COMPONENT_AUTHOR_SDK_MODULES.get(specifier);
}

function componentPublicSpecifier(specifier) {
  return specifier.startsWith(".") || COMPONENT_AUTHOR_SDK_MODULES.has(specifier);
}

function fail(message) {
  throw new Error(`Component renderer generation failed: ${message}`);
}

export function assertPathWithin(parentPath, candidatePath, label) {
  const childPath = relative(parentPath, candidatePath);
  if (
    childPath === "" ||
    childPath === ".." ||
    childPath.startsWith(`..${sep}`) ||
    isAbsolute(childPath)
  ) {
    fail(`${label} escapes ${parentPath}: ${candidatePath}`);
  }
}

export async function resolveRegularFileWithin(
  parentRealPath,
  candidatePath,
  label,
) {
  let stats;
  try {
    stats = await lstat(candidatePath);
  } catch (error) {
    if (error?.code === "ENOENT") {
      fail(`${label} is missing: ${candidatePath}`);
    }
    throw error;
  }
  if (stats.isSymbolicLink()) {
    fail(`${label} must not be a symbolic link: ${candidatePath}`);
  }
  if (!stats.isFile()) {
    fail(`${label} must be a regular file: ${candidatePath}`);
  }
  const candidateRealPath = await realpath(candidatePath);
  assertPathWithin(parentRealPath, candidateRealPath, label);
  return candidateRealPath;
}

function requireObject(value, label) {
  if (value === null || typeof value !== "object" || Array.isArray(value)) {
    fail(`${label} must be an object`);
  }
  return value;
}

function requireString(value, label) {
  if (typeof value !== "string" || value.length === 0) {
    fail(`${label} must be a non-empty string`);
  }
  return value;
}

function requireInteger(value, label, minimum, maximum) {
  if (!Number.isSafeInteger(value) || value < minimum || value > maximum) {
    fail(`${label} must be an integer from ${minimum} through ${maximum}`);
  }
  return value;
}

function requireEnum(value, allowed, label) {
  const result = requireString(value, label);
  if (!allowed.has(result)) {
    fail(`${label} contains unsupported value ${result}`);
  }
  return result;
}

function unwrapExpression(expression) {
  let current = expression;
  while (
    ts.isParenthesizedExpression(current) ||
    ts.isAsExpression(current) ||
    ts.isTypeAssertionExpression(current) ||
    ts.isSatisfiesExpression(current)
  ) {
    current = current.expression;
  }
  return current;
}

function sourceLocation(sourceFile, node) {
  const location = sourceFile.getLineAndCharacterOfPosition(node.getStart());
  return `${location.line + 1}:${location.character + 1}`;
}

function failForbiddenRuntimeAccess(sourceFile, sourcePath, node, name) {
  fail(
    `${sourcePath}:${sourceLocation(
      sourceFile,
      node,
    )} accesses forbidden browser/runtime capability ${name}; use a declared standard-tool or named host API port`,
  );
}

function isWithinTypePosition(node) {
  let current = node.parent;
  while (current !== undefined && !ts.isSourceFile(current)) {
    if (ts.isTypeNode(current)) return true;
    if (
      ts.isExpression(current) ||
      ts.isStatement(current) ||
      ts.isClassElement(current)
    ) {
      return false;
    }
    current = current.parent;
  }
  return false;
}

function isNonRuntimeIdentifier(identifier) {
  const parent = identifier.parent;
  if (parent === undefined || isWithinTypePosition(identifier)) return true;
  if (
    (ts.isPropertyAccessExpression(parent) && parent.name === identifier) ||
    (ts.isPropertyAssignment(parent) && parent.name === identifier) ||
    (ts.isMethodDeclaration(parent) && parent.name === identifier) ||
    (ts.isPropertyDeclaration(parent) && parent.name === identifier) ||
    (ts.isGetAccessorDeclaration(parent) && parent.name === identifier) ||
    (ts.isSetAccessorDeclaration(parent) && parent.name === identifier) ||
    (ts.isPropertySignature(parent) && parent.name === identifier) ||
    (ts.isMethodSignature(parent) && parent.name === identifier) ||
    (ts.isEnumMember(parent) && parent.name === identifier) ||
    (ts.isLabeledStatement(parent) && parent.label === identifier) ||
    (ts.isBreakOrContinueStatement(parent) && parent.label === identifier) ||
    ts.isImportClause(parent) ||
    ts.isImportSpecifier(parent) ||
    ts.isImportEqualsDeclaration(parent) ||
    ts.isNamespaceImport(parent) ||
    ts.isExportSpecifier(parent) ||
    ts.isJsxAttribute(parent) ||
    ts.isJsxOpeningElement(parent) ||
    ts.isJsxClosingElement(parent) ||
    ts.isJsxSelfClosingElement(parent)
  ) {
    return true;
  }
  if (
    (ts.isVariableDeclaration(parent) ||
      ts.isParameter(parent) ||
      ts.isFunctionDeclaration(parent) ||
      ts.isFunctionExpression(parent) ||
      ts.isClassDeclaration(parent) ||
      ts.isClassExpression(parent) ||
      ts.isInterfaceDeclaration(parent) ||
      ts.isTypeAliasDeclaration(parent) ||
      ts.isEnumDeclaration(parent) ||
      ts.isModuleDeclaration(parent) ||
      ts.isTypeParameterDeclaration(parent)) &&
    parent.name === identifier
  ) {
    return true;
  }
  if (ts.isBindingElement(parent) && parent.name === identifier) return true;
  return false;
}

function jsxElementName(node) {
  if (
    ts.isJsxOpeningElement(node) ||
    ts.isJsxClosingElement(node) ||
    ts.isJsxSelfClosingElement(node)
  ) {
    return ts.isIdentifier(node.tagName) ? node.tagName.text : null;
  }
  return null;
}

function staticStringValue(expression) {
  const current = unwrapExpression(expression);
  if (
    ts.isStringLiteral(current) ||
    ts.isNoSubstitutionTemplateLiteral(current)
  ) {
    return current.text;
  }
  if (
    ts.isBinaryExpression(current) &&
    current.operatorToken.kind === ts.SyntaxKind.PlusToken
  ) {
    const left = staticStringValue(current.left);
    const right = staticStringValue(current.right);
    return left === null || right === null ? null : left + right;
  }
  return null;
}

function sourceDeclaresStyleScopeRoot(sourceFile, styleScope) {
  const expectedClass = styleScope.slice(1);
  let found = false;
  const visit = (node) => {
    if (found) return;
    if (
      ts.isJsxAttribute(node) &&
      ts.isIdentifier(node.name) &&
      node.name.text === "className" &&
      node.initializer !== undefined
    ) {
      let value = null;
      if (ts.isStringLiteral(node.initializer)) {
        value = node.initializer.text;
      } else if (
        ts.isJsxExpression(node.initializer) &&
        node.initializer.expression !== undefined &&
        (ts.isStringLiteral(node.initializer.expression) ||
          ts.isNoSubstitutionTemplateLiteral(node.initializer.expression))
      ) {
        value = node.initializer.expression.text;
      }
      if (value?.split(/\s+/u).includes(expectedClass)) found = true;
    }
    ts.forEachChild(node, visit);
  };
  visit(sourceFile);
  return found;
}

function validateBareModuleSyntax(sourceFile, sourcePath) {
  for (const statement of sourceFile.statements) {
    if (
      (ts.isImportDeclaration(statement) ||
        ts.isExportDeclaration(statement)) &&
      statement.moduleSpecifier !== undefined &&
      ts.isStringLiteral(statement.moduleSpecifier) &&
      !statement.moduleSpecifier.text.startsWith(".")
    ) {
      if (ts.isExportDeclaration(statement)) {
        fail(`${sourcePath} must not re-export a bare module`);
      }
      const clause = statement.importClause;
      if (clause?.name !== undefined) {
        fail(`${sourcePath} must not default-import a bare module`);
      }
      if (clause?.namedBindings !== undefined) {
        if (ts.isNamespaceImport(clause.namedBindings)) {
          fail(`${sourcePath} must not namespace-import a bare module`);
        }
        if (statement.moduleSpecifier.text === "react") {
          for (const element of clause.namedBindings.elements) {
            const importedName = (element.propertyName ?? element.name).text;
            if (
              !element.isTypeOnly &&
              !clause.isTypeOnly &&
              FORBIDDEN_REACT_RUNTIME_IMPORTS.has(importedName)
            ) {
              fail(
                `${sourcePath} imports forbidden React runtime helper ${importedName}`,
              );
            }
          }
        }
      }
    }
  }

  const visit = (node) => {
    if (
      ts.isCallExpression(node) &&
      node.expression.kind === ts.SyntaxKind.ImportKeyword &&
      node.arguments.length === 1 &&
      ts.isStringLiteral(node.arguments[0]) &&
      !node.arguments[0].text.startsWith(".")
    ) {
      fail(`${sourcePath} must not dynamically import a bare module`);
    }
    ts.forEachChild(node, visit);
  };
  visit(sourceFile);
}

export function validateForbiddenFrontendRuntimeAccess(sourceFile, sourcePath) {
  const effectAttributeHelpers = new Set();
  for (const statement of sourceFile.statements) {
    if (
      !ts.isImportDeclaration(statement) ||
      !ts.isStringLiteral(statement.moduleSpecifier) ||
      !componentPublicSpecifier(statement.moduleSpecifier.text) ||
      resolvedModulePath(sourcePath, statement.moduleSpecifier.text) !==
        COMPONENT_HOST_API_PATH ||
      statement.importClause?.isTypeOnly === true ||
      statement.importClause?.namedBindings === undefined ||
      !ts.isNamedImports(statement.importClause.namedBindings)
    ) {
      continue;
    }
    for (const element of statement.importClause.namedBindings.elements) {
      if (
        !element.isTypeOnly &&
        (element.propertyName ?? element.name).text === "effectAttributes"
      ) {
        effectAttributeHelpers.add(element.name.text);
      }
    }
  }

  const visit = (node) => {
    if (
      ts.isIdentifier(node) &&
      FORBIDDEN_COMPONENT_RUNTIME_IDENTIFIERS.has(node.text) &&
      !isNonRuntimeIdentifier(node)
    ) {
      failForbiddenRuntimeAccess(sourceFile, sourcePath, node, node.text);
    }

    if (
      ts.isVariableDeclaration(node) &&
      ts.isIdentifier(node.name) &&
      /^[A-Z]/u.test(node.name.text) &&
      node.initializer !== undefined
    ) {
      const value = staticStringValue(node.initializer);
      if (value !== null && /^[a-z][a-z0-9-]*$/u.test(value)) {
        failForbiddenRuntimeAccess(
          sourceFile,
          sourcePath,
          node.initializer,
          `dynamic intrinsic ${value}`,
        );
      }
    }

    if (ts.isPropertyAccessExpression(node)) {
      const propertyName = node.name.text;
      if (FORBIDDEN_COMPONENT_RUNTIME_PROPERTIES.has(propertyName)) {
        failForbiddenRuntimeAccess(
          sourceFile,
          sourcePath,
          node.name,
          propertyName,
        );
      }
    }

    if (
      ts.isBinaryExpression(node) &&
      node.operatorToken.kind >= ts.SyntaxKind.FirstAssignment &&
      node.operatorToken.kind <= ts.SyntaxKind.LastAssignment &&
      ts.isPropertyAccessExpression(node.left) &&
      node.left.name.text === "type"
    ) {
      failForbiddenRuntimeAccess(
        sourceFile,
        sourcePath,
        node.left.name,
        "imperative type mutation",
      );
    }

    if (
      ts.isElementAccessExpression(node) &&
      node.argumentExpression !== undefined &&
      !ts.isNumericLiteral(node.argumentExpression)
    ) {
      const propertyName =
        ts.isStringLiteral(node.argumentExpression) ||
        ts.isNoSubstitutionTemplateLiteral(node.argumentExpression)
          ? node.argumentExpression.text
          : "dynamic member access";
      failForbiddenRuntimeAccess(
        sourceFile,
        sourcePath,
        node.argumentExpression,
        propertyName,
      );
    }

    if (ts.isBindingElement(node)) {
      const propertyName = node.propertyName ?? node.name;
      if (
        ts.isIdentifier(propertyName) &&
        FORBIDDEN_COMPONENT_RUNTIME_PROPERTIES.has(propertyName.text)
      ) {
        failForbiddenRuntimeAccess(
          sourceFile,
          sourcePath,
          propertyName,
          propertyName.text,
        );
      }
    }

    const tagName = jsxElementName(node);
    if (
      tagName !== null &&
      tagName === tagName.toLowerCase() &&
      FORBIDDEN_COMPONENT_JSX_ELEMENTS.has(tagName)
    ) {
      failForbiddenRuntimeAccess(sourceFile, sourcePath, node, `<${tagName}>`);
    }

    if (ts.isJsxSpreadAttribute(node)) {
      const openingElement = node.parent?.parent;
      const intrinsicTag =
        openingElement === undefined ? null : jsxElementName(openingElement);
      if (
        intrinsicTag !== null &&
        intrinsicTag === intrinsicTag.toLowerCase()
      ) {
        const expression = unwrapExpression(node.expression);
        const allowed =
          ts.isCallExpression(expression) &&
          ts.isIdentifier(expression.expression) &&
          effectAttributeHelpers.has(expression.expression.text) &&
          expression.arguments.length === 1 &&
          staticStringValue(expression.arguments[0]) !== null &&
          ALLOWED_COMPONENT_EFFECTS.has(
            staticStringValue(expression.arguments[0]),
          );
        if (!allowed) {
          failForbiddenRuntimeAccess(
            sourceFile,
            sourcePath,
            node,
            "JSX spread",
          );
        }
      }
    }

    if (ts.isJsxAttribute(node) && ts.isIdentifier(node.name)) {
      const openingElement = node.parent?.parent;
      const intrinsicTag =
        openingElement === undefined ? null : jsxElementName(openingElement);
      if (
        intrinsicTag !== null &&
        intrinsicTag === intrinsicTag.toLowerCase()
      ) {
        if (
          FORBIDDEN_COMPONENT_JSX_ATTRIBUTES.has(node.name.text) ||
          FORBIDDEN_COMPONENT_URL_ATTRIBUTES.has(node.name.text)
        ) {
          failForbiddenRuntimeAccess(
            sourceFile,
            sourcePath,
            node,
            `JSX ${node.name.text}`,
          );
        }
        if (intrinsicTag === "input" && node.name.text === "type") {
          const type =
            node.initializer !== undefined &&
            (ts.isStringLiteral(node.initializer) ||
              (ts.isJsxExpression(node.initializer) &&
                node.initializer.expression !== undefined))
              ? staticStringValue(
                  ts.isJsxExpression(node.initializer)
                    ? node.initializer.expression
                    : node.initializer,
                )
              : null;
          if (type === null) {
            failForbiddenRuntimeAccess(
              sourceFile,
              sourcePath,
              node,
              "non-literal JSX input type",
            );
          }
          if (type === "file" || type === "image") {
            failForbiddenRuntimeAccess(
              sourceFile,
              sourcePath,
              node,
              `JSX ${type} input`,
            );
          }
        }
      }
    }

    ts.forEachChild(node, visit);
  };
  visit(sourceFile);
}

function stripCssComments(source, sourcePath) {
  let output = "";
  let index = 0;
  let quote = null;
  while (index < source.length) {
    const character = source[index];
    if (quote !== null) {
      output += character;
      if (character === "\\") {
        index += 1;
        if (index < source.length) output += source[index];
      } else if (character === quote) {
        quote = null;
      }
      index += 1;
      continue;
    }
    if (character === '"' || character === "'") {
      quote = character;
      output += character;
      index += 1;
      continue;
    }
    if (character === "/" && source[index + 1] === "*") {
      const end = source.indexOf("*/", index + 2);
      if (end === -1)
        fail(`${sourcePath} contains an unterminated CSS comment`);
      output += " ".repeat(end + 2 - index);
      index = end + 2;
      continue;
    }
    output += character;
    index += 1;
  }
  if (quote !== null) fail(`${sourcePath} contains an unterminated CSS string`);
  return output;
}

function splitCssSelectorList(prelude) {
  const selectors = [];
  let start = 0;
  let quote = null;
  let parentheses = 0;
  let brackets = 0;
  for (let index = 0; index < prelude.length; index += 1) {
    const character = prelude[index];
    if (quote !== null) {
      if (character === "\\") index += 1;
      else if (character === quote) quote = null;
      continue;
    }
    if (character === '"' || character === "'") quote = character;
    else if (character === "(") parentheses += 1;
    else if (character === ")") parentheses -= 1;
    else if (character === "[") brackets += 1;
    else if (character === "]") brackets -= 1;
    else if (character === "," && parentheses === 0 && brackets === 0) {
      selectors.push(prelude.slice(start, index).trim());
      start = index + 1;
    }
  }
  selectors.push(prelude.slice(start).trim());
  return selectors;
}

function validateScopedCssSelector(prelude, styleScope, sourcePath) {
  for (const selector of splitCssSelectorList(prelude)) {
    if (!selector.startsWith(styleScope)) {
      fail(
        `${sourcePath} selector ${JSON.stringify(
          selector,
        )} is not anchored to declared style scope ${styleScope}`,
      );
    }
    const suffix = selector.slice(styleScope.length);
    if (suffix.length > 0 && !/^(?:__|--|[\s:[.#>])/u.test(suffix)) {
      fail(
        `${sourcePath} selector ${JSON.stringify(
          selector,
        )} crosses the ${styleScope} namespace boundary`,
      );
    }
  }
}

function styleScopesOverlap(left, right) {
  if (left === right) return true;
  const [shorter, longer] =
    left.length < right.length ? [left, right] : [right, left];
  return longer.startsWith(`${shorter}--`);
}

function validateCssNoSiblingCombinator(prelude, sourcePath) {
  for (const selector of splitCssSelectorList(prelude)) {
    if (/(?:^|[^\\])[+~]/u.test(selector)) {
      fail(
        `${sourcePath} selector ${JSON.stringify(
          selector,
        )} may not escape its style scope through a sibling combinator`,
      );
    }
  }
}

function selectorSuffixTargetsStyleRoot(suffix) {
  if (suffix.length === 0) return true;
  if (suffix.startsWith("__") || !/^(?:--|[:[.#])/u.test(suffix)) {
    return false;
  }
  let quote = null;
  let parentheses = 0;
  let brackets = 0;
  for (let index = 0; index < suffix.length; index += 1) {
    const character = suffix[index];
    if (quote !== null) {
      if (character === quote) quote = null;
      continue;
    }
    if (character === '"' || character === "'") quote = character;
    else if (character === "(") parentheses += 1;
    else if (character === ")") parentheses -= 1;
    else if (character === "[") brackets += 1;
    else if (character === "]") brackets -= 1;
    else if (
      parentheses === 0 &&
      brackets === 0 &&
      (character === ">" || /\s/u.test(character))
    ) {
      return false;
    }
  }
  return true;
}

function selectorTargetsStyleRoot(selector, styleScope) {
  return (
    selector.startsWith(styleScope) &&
    selectorSuffixTargetsStyleRoot(selector.slice(styleScope.length))
  );
}

function nestedSelectorTargetsStyleRoot(selector) {
  return (
    selector.startsWith("&") &&
    selectorSuffixTargetsStyleRoot(selector.slice(1))
  );
}

function cssDeclarationParts(declaration) {
  const separator = declaration.indexOf(":");
  if (separator < 1) return null;
  const property = declaration.slice(0, separator).trim().toLowerCase();
  const value = declaration.slice(separator + 1).trim();
  if (property.length === 0 || value.length === 0) return null;
  return { property, value };
}

function cssValueWithoutStrings(value) {
  let output = "";
  let quote = null;
  for (let index = 0; index < value.length; index += 1) {
    const character = value[index];
    if (quote !== null) {
      if (character === quote) quote = null;
      output += " ";
      continue;
    }
    if (character === '"' || character === "'") {
      quote = character;
      output += " ";
      continue;
    }
    output += character;
  }
  return output;
}

function validateComponentCssDeclaration(
  declaration,
  sourcePath,
  rule,
  visualBase,
) {
  const parts = cssDeclarationParts(declaration);
  if (parts === null) return;
  const { property, value } = parts;
  const inspectedValue = cssValueWithoutStrings(value);

  if (
    /(?:#[0-9a-f]{3,8}\b|\b(?:rgb|rgba|hsl|hsla|hwb|lab|lch|oklab|oklch|color)\s*\()/iu.test(
      inspectedValue,
    )
  ) {
    fail(
      `${sourcePath} must use host semantic color tokens instead of hard-coded color values`,
    );
  }
  if (
    /^(?:background-image|border-image(?:-source)?|(?:-webkit-)?mask(?:-image)?)$/u.test(
      property,
    ) ||
    /\b(?:linear-gradient|radial-gradient|conic-gradient|image-set|cross-fade|element|paint)\s*\(/iu.test(
      inspectedValue,
    )
  ) {
    fail(
      `${sourcePath} must not manage background images; viewport imagery belongs to the host`,
    );
  }

  if (rule?.targetsStyleRoot === true) {
    if (
      (property === "background" || property === "background-color") &&
      value.toLowerCase() !== "transparent"
    ) {
      fail(
        `${sourcePath} style root background must remain transparent for host composition`,
      );
    }
    if (property === "color" && value.toLowerCase() !== "inherit") {
      fail(
        `${sourcePath} style root color must remain inherit for host text customization`,
      );
    }
    if (
      property === "opacity" ||
      property === "filter" ||
      property === "backdrop-filter"
    ) {
      fail(
        `${sourcePath} style root must not own opacity or filters; viewport composition belongs to the host`,
      );
    }
  }

  if (rule?.standardVisualBase === true) {
    if (property === "background" && value.toLowerCase() === "transparent") {
      visualBase.transparentBackground = true;
    }
    if (property === "color" && value.toLowerCase() === "inherit") {
      visualBase.inheritedColor = true;
    }
  }
}

export function validateComponentStyleSource(source, sourcePath, styleScope) {
  if (Buffer.byteLength(source, "utf8") > componentStyleMaxBytes) {
    fail(`${sourcePath} exceeds the component stylesheet byte limit`);
  }
  const css = stripCssComments(source, sourcePath);
  if (/@import\b/iu.test(css)) {
    fail(`${sourcePath} must not use CSS @import`);
  }
  if (/\burl\s*\(/iu.test(css)) {
    fail(
      `${sourcePath} must not load URLs; assets require a declared host port`,
    );
  }
  if (/\bposition\s*:\s*fixed\b/iu.test(css)) {
    fail(`${sourcePath} must not create a viewport-fixed author overlay`);
  }
  if (/(?:^|[;{])\s*(?:behavior|-moz-binding)\s*:/iu.test(css)) {
    fail(`${sourcePath} contains a forbidden CSS execution primitive`);
  }

  const scopeName = styleScope.slice(1);
  const stack = [];
  const visualBase = {
    inheritedColor: false,
    transparentBackground: false,
  };
  let buffer = "";
  let quote = null;
  let parentheses = 0;
  let brackets = 0;
  for (let index = 0; index < css.length; index += 1) {
    const character = css[index];
    if (quote !== null) {
      buffer += character;
      if (character === "\\") {
        index += 1;
        if (index < css.length) buffer += css[index];
      } else if (character === quote) {
        quote = null;
      }
      continue;
    }
    if (character === '"' || character === "'") {
      quote = character;
      buffer += character;
      continue;
    }
    if (character === "\\") {
      fail(
        `${sourcePath} must not use CSS escapes; author CSS is an audited static surface`,
      );
    }
    if (character === "(") parentheses += 1;
    else if (character === ")") parentheses -= 1;
    else if (character === "[") brackets += 1;
    else if (character === "]") brackets -= 1;
    if (parentheses < 0 || brackets < 0) {
      fail(`${sourcePath} contains unbalanced CSS delimiters`);
    }
    if (parentheses !== 0 || brackets !== 0) {
      buffer += character;
      continue;
    }
    if (character === ";") {
      if (buffer.trimStart().startsWith("@")) {
        fail(`${sourcePath} must not use statement CSS at-rules`);
      }
      validateComponentCssDeclaration(
        buffer,
        sourcePath,
        stack.at(-1),
        visualBase,
      );
      buffer = "";
      continue;
    }
    if (character === "}") {
      const current = stack.at(-1);
      validateComponentCssDeclaration(buffer, sourcePath, current, visualBase);
      if (stack.pop() === undefined) {
        fail(`${sourcePath} contains an unmatched CSS closing brace`);
      }
      buffer = "";
      continue;
    }
    if (character !== "{") {
      buffer += character;
      continue;
    }

    const prelude = buffer.trim();
    buffer = "";
    if (prelude.length === 0) fail(`${sourcePath} contains an empty CSS rule`);
    const parent = stack.at(-1);
    if (/^@keyframes\b/iu.test(prelude)) {
      const keyframeName = prelude.replace(/^@keyframes\s+/iu, "").trim();
      if (!keyframeName.startsWith(`${scopeName}-`)) {
        fail(
          `${sourcePath} keyframes ${keyframeName} must use the ${scopeName}- namespace`,
        );
      }
      stack.push({ kind: "keyframes", scoped: true });
      continue;
    }
    if (prelude.startsWith("@")) {
      if (!/^@(media|container|supports)\b/iu.test(prelude)) {
        fail(`${sourcePath} uses unsupported CSS at-rule ${prelude}`);
      }
      stack.push({ kind: "group", scoped: parent?.scoped === true });
      continue;
    }
    if (parent?.kind === "keyframes") {
      if (
        !/^(?:from|to|\d+(?:\.\d+)?%)(?:\s*,\s*(?:from|to|\d+(?:\.\d+)?%))*$/u.test(
          prelude,
        )
      ) {
        fail(`${sourcePath} contains an invalid keyframe selector ${prelude}`);
      }
      stack.push({ kind: "keyframe-step", scoped: true });
      continue;
    }
    const inheritedScope = parent?.scoped === true;
    validateCssNoSiblingCombinator(prelude, sourcePath);
    if (!inheritedScope) {
      validateScopedCssSelector(prelude, styleScope, sourcePath);
    }
    const targetsStyleRoot = inheritedScope
      ? parent?.targetsStyleRoot === true &&
        splitCssSelectorList(prelude).some((selector) =>
          nestedSelectorTargetsStyleRoot(selector),
        )
      : splitCssSelectorList(prelude).some((selector) =>
          selectorTargetsStyleRoot(selector, styleScope),
        );
    stack.push({
      kind: "style",
      scoped: true,
      standardVisualBase: parent === undefined && prelude === styleScope,
      targetsStyleRoot,
    });
  }
  if (
    quote !== null ||
    parentheses !== 0 ||
    brackets !== 0 ||
    stack.length !== 0
  ) {
    fail(`${sourcePath} contains unbalanced CSS syntax`);
  }
  if (!visualBase.transparentBackground || !visualBase.inheritedColor) {
    fail(
      `${sourcePath} must declare a top-level ${styleScope} visual base with background: transparent and color: inherit`,
    );
  }
}

function sourceModulePath(path) {
  return path.split("?")[0].replace(/\.(?:js|jsx|ts|tsx)$/u, "");
}

function moduleSpecifiers(sourceFile, sourcePath) {
  const specifiers = [];
  const visit = (node) => {
    if (
      ts.isImportEqualsDeclaration(node) &&
      ts.isExternalModuleReference(node.moduleReference)
    ) {
      fail(`${sourcePath} must not use TypeScript import-equals/require`);
    } else if (
      (ts.isImportDeclaration(node) || ts.isExportDeclaration(node)) &&
      node.moduleSpecifier !== undefined &&
      ts.isStringLiteral(node.moduleSpecifier)
    ) {
      specifiers.push(node.moduleSpecifier.text);
    } else if (
      ts.isCallExpression(node) &&
      ts.isIdentifier(node.expression) &&
      node.expression.text === "require"
    ) {
      fail(`${sourcePath} must not use CommonJS require`);
    } else if (
      ts.isCallExpression(node) &&
      node.expression.kind === ts.SyntaxKind.ImportKeyword
    ) {
      if (
        node.arguments.length !== 1 ||
        !ts.isStringLiteral(node.arguments[0])
      ) {
        fail(`${sourcePath} must not use non-literal dynamic module access`);
      }
      specifiers.push(node.arguments[0].text);
    }
    ts.forEachChild(node, visit);
  };
  visit(sourceFile);
  return specifiers;
}

function resolvedModulePath(sourcePath, specifier) {
  return sourceModulePath(
    resolveComponentAuthorSdkImport(specifier) ?? resolve(dirname(sourcePath), specifier),
  );
}

function assertDeclaredToolPackage(
  sourcePath,
  packageId,
  declaredToolFeatureSlicesByPackage,
) {
  if (!declaredToolFeatureSlicesByPackage.has(packageId)) {
    fail(
      `${sourcePath} imports from the ${packageId} public tool module but its manifest does not declare ${packageId} in content.tool_requirements`,
    );
  }
}

function assertComponentHostApiImport(sourcePath, importedName, typeOnly) {
  const allowed = typeOnly
    ? COMPONENT_HOST_API_TYPE_EXPORTS
    : COMPONENT_HOST_API_VALUE_EXPORTS;
  if (!allowed.has(importedName)) {
    fail(
      `${sourcePath} imports unsupported ${typeOnly ? "type" : "runtime value"} ${importedName} from the non-tool component host API`,
    );
  }
}

function assertStandardToolModuleImport(
  sourcePath,
  importedName,
  moduleDefinition,
  declaredToolFeatureSlicesByPackage,
) {
  assertDeclaredToolPackage(
    sourcePath,
    moduleDefinition.packageId,
    declaredToolFeatureSlicesByPackage,
  );
  if (!moduleDefinition.runtimeValueNames.includes(importedName)) {
    fail(
      `${sourcePath} imports unsupported runtime value ${importedName} from the ${moduleDefinition.packageId} public tool module`,
    );
  }
  const declaredSlices =
    declaredToolFeatureSlicesByPackage.get(moduleDefinition.packageId) ??
    new Set();
  const missingSlice = moduleDefinition.requiredFeatureSlices.find(
    (featureSlice) => !declaredSlices.has(featureSlice),
  );
  if (missingSlice !== undefined) {
    fail(
      `${sourcePath} imports ${moduleDefinition.helperName} but ${moduleDefinition.packageId} does not declare required feature slice ${missingSlice}`,
    );
  }
}

function validateComponentHostApiAccess(
  sourceFile,
  sourcePath,
  declaredToolFeatureSlicesByPackage,
) {
  for (const statement of sourceFile.statements) {
    if (
      ts.isImportDeclaration(statement) &&
      ts.isStringLiteral(statement.moduleSpecifier) &&
      componentPublicSpecifier(statement.moduleSpecifier.text)
    ) {
      const publicModulePath = resolvedModulePath(
        sourcePath,
        statement.moduleSpecifier.text,
      );
      const standardToolModule =
        COMPONENT_STANDARD_TOOL_MODULES.get(publicModulePath);
      if (
        publicModulePath !== COMPONENT_HOST_API_PATH &&
        standardToolModule === undefined
      ) {
        continue;
      }
      const clause = statement.importClause;
      if (clause?.name !== undefined) {
        fail(`${sourcePath} must not default-import a component public API`);
      }
      if (clause?.namedBindings === undefined) continue;
      if (ts.isNamespaceImport(clause.namedBindings)) {
        fail(
          `${sourcePath} must use named component public API imports so tool declarations can be verified`,
        );
      }
      for (const element of clause.namedBindings.elements) {
        const typeOnly = element.isTypeOnly || clause.isTypeOnly;
        const importedName = (element.propertyName ?? element.name).text;
        if (standardToolModule === undefined) {
          assertComponentHostApiImport(sourcePath, importedName, typeOnly);
        } else if (typeOnly) {
          assertDeclaredToolPackage(
            sourcePath,
            standardToolModule.packageId,
            declaredToolFeatureSlicesByPackage,
          );
        } else {
          assertStandardToolModuleImport(
            sourcePath,
            importedName,
            standardToolModule,
            declaredToolFeatureSlicesByPackage,
          );
        }
      }
    }

    if (
      ts.isExportDeclaration(statement) &&
      statement.moduleSpecifier !== undefined &&
      ts.isStringLiteral(statement.moduleSpecifier) &&
      componentPublicSpecifier(statement.moduleSpecifier.text)
    ) {
      const publicModulePath = resolvedModulePath(
        sourcePath,
        statement.moduleSpecifier.text,
      );
      const standardToolModule =
        COMPONENT_STANDARD_TOOL_MODULES.get(publicModulePath);
      if (
        publicModulePath !== COMPONENT_HOST_API_PATH &&
        standardToolModule === undefined
      ) {
        continue;
      }
      if (
        statement.exportClause === undefined ||
        ts.isNamespaceExport(statement.exportClause)
      ) {
        fail(
          `${sourcePath} must not re-export a component public API as a namespace or wildcard`,
        );
      }
      for (const element of statement.exportClause.elements) {
        const typeOnly = element.isTypeOnly || statement.isTypeOnly;
        const importedName = (element.propertyName ?? element.name).text;
        if (standardToolModule === undefined) {
          assertComponentHostApiImport(sourcePath, importedName, typeOnly);
        } else if (typeOnly) {
          assertDeclaredToolPackage(
            sourcePath,
            standardToolModule.packageId,
            declaredToolFeatureSlicesByPackage,
          );
        } else {
          assertStandardToolModuleImport(
            sourcePath,
            importedName,
            standardToolModule,
            declaredToolFeatureSlicesByPackage,
          );
        }
      }
    }
  }

  const visit = (node) => {
    if (
      ts.isCallExpression(node) &&
      (node.expression.kind === ts.SyntaxKind.ImportKeyword ||
        (ts.isIdentifier(node.expression) &&
          node.expression.text === "require")) &&
      node.arguments.length === 1 &&
      ts.isStringLiteral(node.arguments[0]) &&
      componentPublicSpecifier(node.arguments[0].text) &&
      PUBLIC_FRONTEND_MODULES.has(
        resolvedModulePath(sourcePath, node.arguments[0].text),
      )
    ) {
      fail(
        `${sourcePath} must not dynamically load a component public API; use verifiable named imports`,
      );
    }
    ts.forEachChild(node, visit);
  };
  visit(sourceFile);
}

export function validateComponentHostApiSource(
  source,
  sourcePath = COMPONENT_HOST_API_SOURCE_PATH,
) {
  const sourceFile = ts.createSourceFile(
    sourcePath,
    source,
    ts.ScriptTarget.Latest,
    true,
    ts.ScriptKind.TS,
  );
  if (sourceFile.parseDiagnostics.length > 0) {
    fail(`${sourcePath} is not valid TypeScript`);
  }
  const typeExports = new Set();
  const valueExports = new Set();
  for (const statement of sourceFile.statements) {
    if (!ts.isExportDeclaration(statement)) {
      const exported = statement.modifiers?.some(
        (modifier) => modifier.kind === ts.SyntaxKind.ExportKeyword,
      );
      if (exported) {
        fail(`${sourcePath} must expose only explicit named re-exports`);
      }
      continue;
    }
    if (
      statement.exportClause === undefined ||
      ts.isNamespaceExport(statement.exportClause)
    ) {
      fail(`${sourcePath} must not use wildcard or namespace exports`);
    }
    for (const element of statement.exportClause.elements) {
      const exportedName = element.name.text;
      const typeOnly = statement.isTypeOnly || element.isTypeOnly;
      assertComponentHostApiImport(sourcePath, exportedName, typeOnly);
      (typeOnly ? typeExports : valueExports).add(exportedName);
    }
  }
  for (const expected of COMPONENT_HOST_API_TYPE_EXPORTS) {
    if (!typeExports.has(expected)) {
      fail(`${sourcePath} is missing public host type ${expected}`);
    }
  }
  for (const expected of COMPONENT_HOST_API_VALUE_EXPORTS) {
    if (!valueExports.has(expected)) {
      fail(`${sourcePath} is missing public host value ${expected}`);
    }
  }
}

async function frontendFiles(directoryPath, packageRealPath, filePattern) {
  const files = [];
  const entries = await readdir(directoryPath, { withFileTypes: true });
  entries.sort((left, right) => left.name.localeCompare(right.name));
  for (const entry of entries) {
    const path = resolve(directoryPath, entry.name);
    if (entry.isSymbolicLink()) {
      fail(`component frontend source must not be a symbolic link: ${path}`);
    }
    if (entry.isDirectory()) {
      const directoryRealPath = await realpath(path);
      assertPathWithin(
        packageRealPath,
        directoryRealPath,
        "frontend directory",
      );
      files.push(...(await frontendFiles(path, packageRealPath, filePattern)));
    } else if (entry.isFile() && filePattern.test(entry.name)) {
      files.push(path);
    }
  }
  return files;
}

async function validateFrontendImports(
  packageRealPath,
  frontendPath,
  declaredToolFeatureSlicesByPackage,
  styleScope,
) {
  const inventory = await frontendFiles(frontendPath, packageRealPath, /./u);
  const privateToolMetadataPath = resolve(frontendPath, "tool-workers.json");
  for (const sourcePath of inventory) {
    if (sourcePath === privateToolMetadataPath) {
      continue;
    }
    if (sourcePath.endsWith(".png")) {
      const bytes = await readFile(sourcePath);
      if (bytes.length > 4 * 1024 * 1024 || bytes.length < 24 ||
          !bytes.subarray(0, 8).equals(Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]))) {
        fail(`${sourcePath} must be a bounded PNG image`);
      }
      continue;
    }
    if (!/\.(?:css|ts|tsx)$/u.test(sourcePath)) {
      fail(
        `${sourcePath} uses an unsupported frontend file type; executable author sources must be TypeScript/TSX and styles must use the single validated CSS file`,
      );
    }
  }
  let declaresStyleScopeRoot = false;
  for (const sourcePath of await frontendFiles(
    frontendPath,
    packageRealPath,
    /\.(?:ts|tsx)$/u,
  )) {
    const source = await readFile(sourcePath, "utf8");
    const sourceFile = ts.createSourceFile(
      sourcePath,
      source,
      ts.ScriptTarget.Latest,
      true,
      sourcePath.endsWith(".tsx") ? ts.ScriptKind.TSX : ts.ScriptKind.TS,
    );
    declaresStyleScopeRoot ||= sourceDeclaresStyleScopeRoot(
      sourceFile,
      styleScope,
    );
    validateBareModuleSyntax(sourceFile, sourcePath);
    validateForbiddenFrontendRuntimeAccess(sourceFile, sourcePath);
    validateComponentHostApiAccess(
      sourceFile,
      sourcePath,
      declaredToolFeatureSlicesByPackage,
    );
    for (const specifier of moduleSpecifiers(sourceFile, sourcePath)) {
      if (/\.css(?:\?|$)/iu.test(specifier)) {
        fail(
          `${sourcePath} must not import CSS directly; the generated host renderer owns the single validated package stylesheet`,
        );
      }
      if (resolveComponentAuthorSdkImport(specifier) !== undefined) continue;
      if (!specifier.startsWith(".") && !isAbsolute(specifier)) {
        if (!ALLOWED_COMPONENT_BARE_MODULES.has(specifier)) {
          fail(
            `${sourcePath} imports non-public bare module ${specifier}; component capabilities must use declared standard-tool or host API ports`,
          );
        }
        continue;
      }
      if (isAbsolute(specifier)) {
        fail(`${sourcePath} imports an absolute path: ${specifier}`);
      }
      const resolvedModule = sourceModulePath(
        resolve(dirname(sourcePath), specifier),
      );
      const packageRelative = relative(packageRealPath, resolvedModule);
      const insidePackage =
        packageRelative !== ".." &&
        !packageRelative.startsWith(`..${sep}`) &&
        !isAbsolute(packageRelative);
      const frontendRelative = relative(frontendPath, resolvedModule);
      const insideFrontend =
        frontendRelative !== ".." &&
        !frontendRelative.startsWith(`..${sep}`) &&
        !isAbsolute(frontendRelative);
      if (!insideFrontend && !PUBLIC_FRONTEND_MODULES.has(resolvedModule)) {
        fail(
          `${sourcePath} imports outside its frontend through non-public module ${specifier}`,
        );
      }
      if (!insidePackage && insideFrontend) {
        fail(`${sourcePath} resolves through an invalid frontend path`);
      }
    }
  }
  if (!declaresStyleScopeRoot) {
    fail(
      `${frontendPath} must render declared style scope ${styleScope} as a static className token`,
    );
  }
  for (const sourcePath of await frontendFiles(
    frontendPath,
    packageRealPath,
    /\.css$/u,
  )) {
    validateComponentStyleSource(
      await readFile(sourcePath, "utf8"),
      sourcePath,
      styleScope,
    );
  }
}

export function extractRendererMapKeys(source, sourcePath) {
  const sourceFile = ts.createSourceFile(
    sourcePath,
    source,
    ts.ScriptTarget.Latest,
    true,
    ts.ScriptKind.TSX,
  );
  if (sourceFile.parseDiagnostics.length > 0) {
    const diagnostic = sourceFile.parseDiagnostics[0];
    fail(
      `${sourcePath} is not valid TSX: ${ts.flattenDiagnosticMessageText(
        diagnostic.messageText,
        " ",
      )}`,
    );
  }

  const declarations = [];
  for (const statement of sourceFile.statements) {
    if (!ts.isVariableStatement(statement)) {
      continue;
    }
    const exported = statement.modifiers?.some(
      (modifier) => modifier.kind === ts.SyntaxKind.ExportKeyword,
    );
    if (!exported) {
      continue;
    }
    for (const declaration of statement.declarationList.declarations) {
      if (
        ts.isIdentifier(declaration.name) &&
        declaration.name.text === "componentRenderers"
      ) {
        declarations.push(declaration);
      }
    }
  }

  if (declarations.length !== 1) {
    fail(
      `${sourcePath} must export exactly one const componentRenderers object literal`,
    );
  }
  const declaration = declarations[0];
  if (declaration.initializer === undefined) {
    fail(`${sourcePath} componentRenderers must have an initializer`);
  }
  const initializer = unwrapExpression(declaration.initializer);
  if (!ts.isObjectLiteralExpression(initializer)) {
    fail(`${sourcePath} componentRenderers must be an object literal`);
  }

  const keys = [];
  const seen = new Set();
  for (const property of initializer.properties) {
    if (!ts.isPropertyAssignment(property)) {
      fail(
        `${sourcePath} componentRenderers may contain only explicit property assignments`,
      );
    }
    if (!ts.isStringLiteral(property.name)) {
      fail(`${sourcePath} componentRenderers keys must be quoted renderer ids`);
    }
    const key = property.name.text;
    if (seen.has(key)) {
      fail(`${sourcePath} exports duplicate renderer id ${key}`);
    }
    seen.add(key);
    keys.push(key);
  }
  return keys;
}

function sameMembers(left, right) {
  return (
    left.length === right.length &&
    left.every((value, index) => value === right[index])
  );
}

function parseManifest(manifestText, manifestPath, directoryName, renderTargetKind = "host_builtin") {
  let parsed;
  try {
    parsed = JSON.parse(manifestText);
  } catch (error) {
    fail(`${manifestPath} is not strict JSON: ${error.message}`);
  }
  const manifest = requireObject(parsed, manifestPath);
  const componentId = requireString(
    manifest.component_id,
    `${manifestPath} component_id`,
  );
  if (!COMPONENT_ID_PATTERN.test(componentId)) {
    fail(`${manifestPath} component_id is not a stable namespace id`);
  }
  if (componentId !== directoryName) {
    fail(
      `${manifestPath} component_id ${componentId} does not match directory ${directoryName}`,
    );
  }
  const label = requireString(
    manifest.display_name,
    `${manifestPath} display_name`,
  );
  const content = requireObject(manifest.content, `${manifestPath} content`);
  if (renderTargetKind === "trusted_local_bundle" && manifest.trust_level !== "trusted_local") {
    fail(`${manifestPath} runtime package must declare trusted_local author content`);
  }
  const styleScope = requireString(
    content.style_scope,
    `${manifestPath} content.style_scope`,
  );
  if (!COMPONENT_STYLE_SCOPE_PATTERN.test(styleScope)) {
    fail(
      `${manifestPath} content.style_scope must be one bounded lowercase CSS class selector`,
    );
  }
  if (!Array.isArray(content.render_targets)) {
    fail(`${manifestPath} content.render_targets must be an array`);
  }

  const renderTargetIds = new Set();
  const rendererIdByRenderTarget = new Map();
  const rendererIds = [];
  for (const [index, candidate] of content.render_targets.entries()) {
    const target = requireObject(
      candidate,
      `${manifestPath} render_targets[${index}]`,
    );
    const targetId = requireString(
      target.render_target_id,
      `${manifestPath} render_targets[${index}].render_target_id`,
    );
    if (renderTargetIds.has(targetId)) {
      fail(`${manifestPath} contains duplicate render target ${targetId}`);
    }
    renderTargetIds.add(targetId);
    if (target.kind === renderTargetKind) {
      const rendererId = requireString(
        renderTargetKind === "host_builtin" ? target.renderer_id : target.export_id,
        `${manifestPath} render_targets[${index}] renderer export`,
      );
      rendererIds.push(rendererId);
      rendererIdByRenderTarget.set(targetId, rendererId);
    } else if (renderTargetKind === "trusted_local_bundle") {
      fail(`${manifestPath} runtime package must use only trusted_local_bundle render targets`);
    }
  }

  if (rendererIds.length === 0) {
    fail(`${manifestPath} must declare at least one ${renderTargetKind} renderer`);
  }
  if (new Set(rendererIds).size !== rendererIds.length) {
    fail(`${manifestPath} contains duplicate ${renderTargetKind} renderer ids`);
  }
  if (!Array.isArray(content.surfaces) || content.surfaces.length === 0) {
    fail(`${manifestPath} content.surfaces must be a non-empty array`);
  }
  const featureSlicesByRenderer = new Map();
  const surfaceFeatureSlices = new Set();
  for (const [index, candidate] of content.surfaces.entries()) {
    const surface = requireObject(
      candidate,
      `${manifestPath} surfaces[${index}]`,
    );
    const targetId = requireString(
      surface.render_target_id,
      `${manifestPath} surfaces[${index}].render_target_id`,
    );
    if (!renderTargetIds.has(targetId)) {
      fail(
        `${manifestPath} surface references unknown render target ${targetId}`,
      );
    }
    if (!Array.isArray(surface.tool_feature_slices)) {
      fail(
        `${manifestPath} surfaces[${index}].tool_feature_slices must be an array`,
      );
    }
    const rendererId = rendererIdByRenderTarget.get(targetId);
    const currentRendererSlices = [];
    let previousSlice = null;
    for (const [
      sliceIndex,
      candidateSlice,
    ] of surface.tool_feature_slices.entries()) {
      const featureSlice = requireString(
        candidateSlice,
        `${manifestPath} surfaces[${index}].tool_feature_slices[${sliceIndex}]`,
      );
      if (previousSlice !== null && previousSlice >= featureSlice) {
        fail(
          `${manifestPath} surfaces[${index}].tool_feature_slices must be sorted and unique`,
        );
      }
      previousSlice = featureSlice;
      surfaceFeatureSlices.add(featureSlice);
      currentRendererSlices.push(featureSlice);
    }
    if (rendererId !== undefined) {
      const existingRendererSlices = featureSlicesByRenderer.get(rendererId);
      if (
        existingRendererSlices !== undefined &&
        !sameMembers([...existingRendererSlices], currentRendererSlices)
      ) {
        fail(
          `${manifestPath} surfaces sharing renderer ${rendererId} must declare identical tool_feature_slices`,
        );
      }
      featureSlicesByRenderer.set(rendererId, new Set(currentRendererSlices));
    }
  }

  const declaredToolPackageIds = new Set();
  const declaredToolFeatureSlicesByPackage = new Map();
  const packageIdByFeatureSlice = new Map();
  if (content.tool_requirements !== undefined) {
    if (!Array.isArray(content.tool_requirements)) {
      fail(`${manifestPath} content.tool_requirements must be an array`);
    }
    for (const [index, candidate] of content.tool_requirements.entries()) {
      const requirement = requireObject(
        candidate,
        `${manifestPath} tool_requirements[${index}]`,
      );
      const packageId = requireString(
        requirement.package_id,
        `${manifestPath} tool_requirements[${index}].package_id`,
      );
      if (declaredToolPackageIds.has(packageId)) {
        fail(
          `${manifestPath} contains duplicate tool requirement ${packageId}`,
        );
      }
      declaredToolPackageIds.add(packageId);
      if (
        !Array.isArray(requirement.feature_slices) ||
        requirement.feature_slices.length === 0
      ) {
        fail(
          `${manifestPath} tool_requirements[${index}].feature_slices must be a non-empty array`,
        );
      }
      const declaredFeatureSlices = new Set();
      const optionalFeatureSlices = requirement.optional_feature_slices ?? [];
      if (
        requirement.optional_feature_slices !== undefined &&
        !Array.isArray(requirement.optional_feature_slices)
      ) {
        fail(
          `${manifestPath} tool_requirements[${index}].optional_feature_slices must be an array`,
        );
      }
      const knownFeatureSlices =
        knownStandardToolFeatureSlicesByPackage.get(packageId);
      for (const [field, slices] of [
        ["feature_slices", requirement.feature_slices],
        ["optional_feature_slices", optionalFeatureSlices],
      ]) {
        let previousSlice = null;
        for (const [sliceIndex, candidateSlice] of slices.entries()) {
          const featureSlice = requireString(
            candidateSlice,
            `${manifestPath} tool_requirements[${index}].${field}[${sliceIndex}]`,
          );
          if (
            featureSlice.length > 128 ||
            !COMPONENT_FEATURE_SLICE_PATTERN.test(featureSlice)
          ) {
            fail(
              `${manifestPath} tool_requirements[${index}].${field} must contain bounded lowercase namespaces`,
            );
          }
          if (previousSlice !== null && previousSlice >= featureSlice) {
            fail(
              `${manifestPath} tool_requirements[${index}].${field} must be sorted and unique`,
            );
          }
          previousSlice = featureSlice;
          if (declaredFeatureSlices.has(featureSlice)) {
            fail(
              `${manifestPath} tool_requirements[${index}].optional_feature_slices must not overlap feature_slices`,
            );
          }
          if (!knownFeatureSlices?.has(featureSlice)) {
            fail(
              `${manifestPath} tool_requirements[${index}].${field} contains unknown tool feature slice ${featureSlice} for ${packageId}`,
            );
          }
          declaredFeatureSlices.add(featureSlice);
          if (packageIdByFeatureSlice.has(featureSlice)) {
            fail(
              `${manifestPath} declares tool feature slice ${featureSlice} more than once`,
            );
          }
          packageIdByFeatureSlice.set(featureSlice, packageId);
        }
      }
      declaredToolFeatureSlicesByPackage.set(packageId, declaredFeatureSlices);
    }
  }
  for (const featureSlice of surfaceFeatureSlices) {
    if (!packageIdByFeatureSlice.has(featureSlice)) {
      fail(
        `${manifestPath} surface tool feature slice ${featureSlice} is not declared by content.tool_requirements`,
      );
    }
  }

  const toolRequirementsByRenderer = new Map();
  for (const rendererId of rendererIds) {
    const requirements = new Map();
    for (const featureSlice of featureSlicesByRenderer.get(rendererId) ?? []) {
      const packageId = packageIdByFeatureSlice.get(featureSlice);
      if (packageId === undefined) continue;
      const slices = requirements.get(packageId) ?? [];
      slices.push(featureSlice);
      requirements.set(packageId, slices);
    }
    toolRequirementsByRenderer.set(
      rendererId,
      [...requirements]
        .sort(([left], [right]) => left.localeCompare(right))
        .map(([packageId, featureSlices]) => ({
          packageId,
          featureSlices: featureSlices.sort((left, right) =>
            left.localeCompare(right),
          ),
        })),
    );
  }

  return {
    componentId,
    declaredToolPackageIds,
    declaredToolFeatureSlicesByPackage,
    label,
    rendererIds: rendererIds.sort((left, right) => left.localeCompare(right)),
    styleScope,
    toolRequirementsByRenderer,
  };
}

export async function discoverAuthorRenderers({
  systemRoot = defaultSystemRoot,
} = {}) {
  const systemRootRealPath = await realpath(systemRoot);
  const entries = await readdir(systemRoot, { withFileTypes: true });
  entries.sort((left, right) => left.name.localeCompare(right.name));
  const packages = entries.map((entry) => {
    const packagePath = resolve(systemRoot, entry.name);
    if (entry.isSymbolicLink()) {
      fail(
        `system component package must not be a symbolic link: ${packagePath}`,
      );
    }
    if (!entry.isDirectory()) {
      fail(`unexpected file in components/system: ${packagePath}`);
    }
    return { name: entry.name, packagePath, parentRealPath: systemRootRealPath };
  });
  return discoverAuthorRendererPackages(packages, "host_builtin");
}

/** Explicit offline author root; it never enters the builtin registry scan. */
export async function discoverAuthorPackageRenderers({ packageRoot } = {}) {
  if (typeof packageRoot !== "string") fail("missing explicit author package root");
  const packagePath = resolve(packageRoot);
  let cursor = packagePath;
  for (;;) {
    const info = await lstat(cursor);
    if (info.isSymbolicLink() || !info.isDirectory()) {
      fail(`author package ancestry must be regular directories: ${cursor}`);
    }
    const parent = dirname(cursor);
    if (parent === cursor) break;
    cursor = parent;
  }
  const packageRealPath = await realpath(packagePath);
  const manifestPath = await resolveRegularFileWithin(
    packageRealPath, resolve(packagePath, "component.json"), "author package manifest",
  );
  if ((await lstat(manifestPath)).size > 256 * 1024) fail("author manifest exceeds source metadata bound");
  return discoverAuthorRendererPackages([{
    name: basename(packagePath), packagePath, parentRealPath: dirname(packageRealPath),
  }], "trusted_local_bundle");
}

async function discoverAuthorRendererPackages(packages, renderTargetKind) {
  validateComponentHostApiSource(
    await readFile(COMPONENT_HOST_API_SOURCE_PATH, "utf8"),
  );
  const descriptors = [];
  const rendererOwners = new Map();
  const styleScopeOwners = new Map();
  for (const entry of packages) {
    const { packagePath, parentRealPath } = entry;
    const packageRealPath = await realpath(packagePath);
    assertPathWithin(parentRealPath, packageRealPath, "component package");
    const manifestPath = await resolveRegularFileWithin(
      packageRealPath,
      resolve(packagePath, "component.json"),
      `${entry.name} author manifest`,
    );
    const frontendEntryPath = await resolveRegularFileWithin(
      packageRealPath,
      resolve(packagePath, "frontend/index.tsx"),
      `${entry.name} frontend entry`,
    );
    const manifest = parseManifest(
      await readFile(manifestPath, "utf8"),
      manifestPath,
      entry.name,
      renderTargetKind,
    );
    const stylePaths = await frontendFiles(
      resolve(packagePath, "frontend"),
      packageRealPath,
      /\.css$/u,
    );
    if (stylePaths.length !== 1) {
      fail(
        `${entry.name} frontend must provide exactly one generator-owned CSS stylesheet`,
      );
    }
    for (const [registeredScope, registeredOwner] of styleScopeOwners) {
      if (styleScopesOverlap(registeredScope, manifest.styleScope)) {
        fail(
          `style scope ${manifest.styleScope} overlaps ${registeredScope} owned by ${registeredOwner}`,
        );
      }
    }
    styleScopeOwners.set(manifest.styleScope, manifest.componentId);
    await validateFrontendImports(
      packageRealPath,
      resolve(packagePath, "frontend"),
      manifest.declaredToolFeatureSlicesByPackage,
      manifest.styleScope,
    );
    const exportedRendererIds = extractRendererMapKeys(
      await readFile(frontendEntryPath, "utf8"),
      frontendEntryPath,
    ).sort((left, right) => left.localeCompare(right));
    if (!sameMembers(exportedRendererIds, manifest.rendererIds)) {
      fail(
        `${entry.name} frontend renderer ids [${exportedRendererIds.join(
          ", ",
        )}] do not match manifest ${renderTargetKind} renderer ids [${manifest.rendererIds.join(
          ", ",
        )}]`,
      );
    }

    for (const rendererId of manifest.rendererIds) {
      const owner = rendererOwners.get(rendererId);
      if (owner !== undefined) {
        fail(
          `renderer id ${rendererId} is owned by both ${owner} and ${manifest.componentId}`,
        );
      }
      rendererOwners.set(rendererId, manifest.componentId);
      descriptors.push({
        componentId: manifest.componentId,
        entryPath: frontendEntryPath,
        manifestPath,
        label: manifest.label,
        rendererId,
        styleId: `${manifest.componentId}.frontend`,
        stylePath: stylePaths[0],
        styleScope: manifest.styleScope,
        toolRequirements:
          manifest.toolRequirementsByRenderer.get(rendererId) ?? [],
        ...(renderTargetKind === "trusted_local_bundle" ? { renderTargetKind } : {}),
      });
    }
  }

  descriptors.sort((left, right) => {
    const componentOrder = left.componentId.localeCompare(right.componentId);
    return componentOrder !== 0
      ? componentOrder
      : left.rendererId.localeCompare(right.rendererId);
  });
  return descriptors;
}

const MODULE_EXECUTION_OWNERS = new Set([
  "projection_leases",
  "application",
  "module",
]);
const MODULE_CLOSE_BEHAVIORS = new Set([
  "freeze_retain",
  "freeze_reload_surface",
  "continue",
  "module_controlled",
]);
const MODULE_INACTIVE_DESKTOP_BEHAVIORS = new Set([
  "freeze_retain",
  "continue",
  "module_controlled",
]);

function requireExactKeys(value, allowedKeys, label) {
  const unexpected = Object.keys(value).filter((key) => !allowedKeys.has(key));
  if (unexpected.length > 0) {
    fail(`${label} contains unsupported keys: ${unexpected.join(", ")}`);
  }
}

function requireModuleId(value, label) {
  const moduleId = requireString(value, label);
  if (!COMPONENT_ID_PATTERN.test(moduleId)) {
    fail(`${label} is not a stable namespace id`);
  }
  return moduleId;
}

function parseModuleLifecycleManifest(manifestText, manifestPath) {
  let parsed;
  try {
    parsed = JSON.parse(manifestText);
  } catch (error) {
    fail(`${manifestPath} is not strict JSON: ${error.message}`);
  }
  const manifest = requireObject(parsed, manifestPath);
  requireExactKeys(
    manifest,
    new Set([
      "manifest_version",
      "module_id",
      "aliases",
      "window_kinds",
      "display_name",
      "lifecycle",
      "fixed_window",
    ]),
    manifestPath,
  );
  if (manifest.manifest_version !== 1) {
    fail(`${manifestPath} manifest_version must be 1`);
  }
  const moduleId = requireModuleId(
    manifest.module_id,
    `${manifestPath} module_id`,
  );
  if (!Array.isArray(manifest.aliases)) {
    fail(`${manifestPath} aliases must be an array`);
  }
  const aliases = [];
  let previousAlias = null;
  for (const [index, value] of manifest.aliases.entries()) {
    const alias = requireModuleId(value, `${manifestPath} aliases[${index}]`);
    if (alias === moduleId) {
      fail(`${manifestPath} aliases must not repeat module_id`);
    }
    if (previousAlias !== null && previousAlias.localeCompare(alias) >= 0) {
      fail(`${manifestPath} aliases must be sorted and unique`);
    }
    previousAlias = alias;
    aliases.push(alias);
  }
  if (!Array.isArray(manifest.window_kinds)) {
    fail(`${manifestPath} window_kinds must be an array`);
  }
  const windowKinds = [];
  let previousWindowKind = null;
  for (const [index, value] of manifest.window_kinds.entries()) {
    const windowKind = requireString(
      value,
      `${manifestPath} window_kinds[${index}]`,
    );
    if (!MODULE_RENDERER_ID_PATTERN.test(windowKind)) {
      fail(`${manifestPath} window_kinds[${index}] is not stable`);
    }
    if (
      previousWindowKind !== null &&
      previousWindowKind.localeCompare(windowKind) >= 0
    ) {
      fail(`${manifestPath} window_kinds must be sorted and unique`);
    }
    previousWindowKind = windowKind;
    windowKinds.push(windowKind);
  }

  const displayName = requireString(
    manifest.display_name,
    `${manifestPath} display_name`,
  );
  const lifecycle = requireObject(
    manifest.lifecycle,
    `${manifestPath} lifecycle`,
  );
  requireExactKeys(
    lifecycle,
    new Set([
      "execution_owner",
      "close_behavior",
      "inactive_desktop_behavior",
      "minimized_behavior",
    ]),
    `${manifestPath} lifecycle`,
  );
  const executionOwner = requireEnum(
    lifecycle.execution_owner,
    MODULE_EXECUTION_OWNERS,
    `${manifestPath} lifecycle.execution_owner`,
  );
  const closeBehavior = requireEnum(
    lifecycle.close_behavior,
    MODULE_CLOSE_BEHAVIORS,
    `${manifestPath} lifecycle.close_behavior`,
  );
  const inactiveDesktopBehavior = requireEnum(
    lifecycle.inactive_desktop_behavior,
    MODULE_INACTIVE_DESKTOP_BEHAVIORS,
    `${manifestPath} lifecycle.inactive_desktop_behavior`,
  );
  if (lifecycle.minimized_behavior !== "continue") {
    fail(`${manifestPath} lifecycle.minimized_behavior must be continue`);
  }

  if (
    (executionOwner === "projection_leases" &&
      (!new Set(["freeze_retain", "freeze_reload_surface"]).has(
        closeBehavior,
      ) ||
        inactiveDesktopBehavior !== "freeze_retain")) ||
    (executionOwner === "application" &&
      (closeBehavior !== "continue" ||
        inactiveDesktopBehavior !== "continue")) ||
    (executionOwner === "module" &&
      (closeBehavior !== "module_controlled" ||
        inactiveDesktopBehavior !== "module_controlled"))
  ) {
    fail(
      `${manifestPath} lifecycle behaviors do not match execution_owner ${executionOwner}`,
    );
  }

  let fixedWindow = null;
  if (manifest.fixed_window !== undefined) {
    const value = requireObject(
      manifest.fixed_window,
      `${manifestPath} fixed_window`,
    );
    requireExactKeys(
      value,
      new Set(["renderer_id", "title", "min_width", "min_height", "instance_projection"]),
      `${manifestPath} fixed_window`,
    );
    const rendererId = requireString(
      value.renderer_id,
      `${manifestPath} fixed_window.renderer_id`,
    );
    if (!MODULE_RENDERER_ID_PATTERN.test(rendererId)) {
      fail(`${manifestPath} fixed_window.renderer_id is not stable`);
    }
    fixedWindow = {
      rendererId,
      title: requireString(value.title, `${manifestPath} fixed_window.title`),
      minWidth: requireInteger(
        value.min_width,
        `${manifestPath} fixed_window.min_width`,
        160,
        4096,
      ),
      minHeight: requireInteger(
        value.min_height,
        `${manifestPath} fixed_window.min_height`,
        120,
        4096,
      ),
    };
    if (value.instance_projection !== undefined) {
      const projection = requireObject(value.instance_projection, `${manifestPath} fixed_window.instance_projection`);
      requireExactKeys(projection, new Set(["binding_kinds", "styles", "full_page"]), `${manifestPath} fixed_window.instance_projection`);
      const instanceModule = moduleId === "system.notebook" && rendererId === "notebook" ? {
        bindings: ["library", "document", "source"], styles: ["read", "quick", "full"],
      } : moduleId === "system.multimedia" && rendererId === "multimedia" ? {
        bindings: ["session"], styles: ["page", "compact", "audio", "study"],
      } : null;
      if (instanceModule === null) {
        fail(`${manifestPath} instance_projection is only supported by system.notebook or system.multimedia with its registered renderer`);
      }
      if (!Array.isArray(projection.binding_kinds) || projection.binding_kinds.length === 0 ||
          new Set(projection.binding_kinds).size !== projection.binding_kinds.length ||
          projection.binding_kinds.some(kind => !instanceModule.bindings.includes(kind))) {
        fail(`${manifestPath} instance_projection.binding_kinds must be unique supported bindings`);
      }
      if (!Array.isArray(projection.styles) || projection.styles.length === 0 || typeof projection.full_page !== "boolean") {
        fail(`${manifestPath} instance_projection requires styles and a boolean full_page`);
      }
      const styleIds = new Set();
      const styles = projection.styles.map((entry, index) => {
        const style = requireObject(entry, `${manifestPath} instance_projection.styles[${index}]`);
        requireExactKeys(style, new Set(["id", "label", "min_width", "min_height"]), `${manifestPath} instance_projection style`);
        const id = requireEnum(style.id, new Set(instanceModule.styles), `${manifestPath} instance_projection style.id`);
        if (styleIds.has(id)) fail(`${manifestPath} instance_projection style ids must be unique`);
        styleIds.add(id);
        return {
          id,
          label: requireString(style.label, `${manifestPath} instance_projection style.label`),
          minWidth: requireInteger(style.min_width, `${manifestPath} instance_projection style.min_width`, 160, 4096),
          minHeight: requireInteger(style.min_height, `${manifestPath} instance_projection style.min_height`, 120, 4096),
        };
      });
      fixedWindow.instanceProjection = { bindingKinds: projection.binding_kinds, styles, fullPage: projection.full_page };
    }
  }

  return {
    moduleId,
    aliases,
    windowKinds,
    displayName,
    policy: {
      executionOwner,
      closeBehavior,
      inactiveDesktopBehavior,
      minimizedBehavior: "continue",
    },
    fixedWindow,
  };
}

export async function discoverModuleLifecycleDeclarations({
  moduleRoot = defaultModuleRoot,
} = {}) {
  const moduleRootRealPath = await realpath(moduleRoot);
  const entries = await readdir(moduleRoot, { withFileTypes: true });
  entries.sort((left, right) => left.name.localeCompare(right.name));
  const descriptors = [];
  const subjectOwners = new Map();
  const windowKindOwners = new Map();

  for (const entry of entries) {
    if (entry.isSymbolicLink()) {
      fail(
        `module package must not be a symbolic link: ${resolve(
          moduleRoot,
          entry.name,
        )}`,
      );
    }
    if (!entry.isDirectory()) continue;
    const packagePath = resolve(moduleRoot, entry.name);
    const packageRealPath = await realpath(packagePath);
    assertPathWithin(moduleRootRealPath, packageRealPath, "module package");
    const manifestPath = await resolveRegularFileWithin(
      packageRealPath,
      resolve(packagePath, "module.lifecycle.json"),
      `${entry.name} module lifecycle manifest`,
    );
    const descriptor = parseModuleLifecycleManifest(
      await readFile(manifestPath, "utf8"),
      manifestPath,
    );
    for (const subjectId of [descriptor.moduleId, ...descriptor.aliases]) {
      const owner = subjectOwners.get(subjectId);
      if (owner !== undefined) {
        fail(
          `module lifecycle subject ${subjectId} is owned by both ${owner} and ${descriptor.moduleId}`,
        );
      }
      subjectOwners.set(subjectId, descriptor.moduleId);
    }
    for (const windowKind of descriptor.windowKinds) {
      const owner = windowKindOwners.get(windowKind);
      if (owner !== undefined) {
        fail(
          `module lifecycle window kind ${windowKind} is owned by both ${owner} and ${descriptor.moduleId}`,
        );
      }
      windowKindOwners.set(windowKind, descriptor.moduleId);
    }
    descriptors.push(descriptor);
  }

  descriptors.sort((left, right) =>
    left.moduleId.localeCompare(right.moduleId),
  );
  return descriptors;
}

function moduleSpecifier(fromPath, toPath) {
  let specifier = relative(dirname(fromPath), toPath).replaceAll("\\", "/");
  specifier = specifier.replace(/\.(?:tsx|ts)$/u, ".js");
  if (!specifier.startsWith(".")) {
    specifier = `./${specifier}`;
  }
  return specifier;
}

function renderFeatureSliceProperty(featureSlices) {
  const compact = `          featureSlices: Object.freeze([${featureSlices
    .map((featureSlice) => JSON.stringify(featureSlice))
    .join(", ")}]),`;
  if (compact.length <= 80) return [compact];
  return [
    "          featureSlices: Object.freeze([",
    ...featureSlices.map(
      (featureSlice) => `            ${JSON.stringify(featureSlice)},`,
    ),
    "          ]),",
  ];
}

export function renderGeneratedSource(descriptors, generatedPath) {
  const lines = [
    "// @generated by tools/frontend/generate-component-renderers.mjs. Do not edit.",
    'import type { GeneratedAuthorRendererDescriptor } from "./component-authoring-api.js";',
    "",
    "export const generatedAuthorRendererDescriptors: ReadonlyArray<GeneratedAuthorRendererDescriptor> =",
    "  Object.freeze([",
  ];
  for (const descriptor of descriptors) {
    const specifier = moduleSpecifier(generatedPath, descriptor.entryPath);
    const styleSpecifier = `${moduleSpecifier(
      generatedPath,
      descriptor.stylePath,
    )}?inline`;
    const loaderExpression = `module.componentRenderers[${JSON.stringify(
      descriptor.rendererId,
    )}]`;
    const loaderStatement = `        const loader = ${loaderExpression};`;
    const wrappedLoaderExpression = `          ${loaderExpression};`;
    const loaderLines =
      loaderStatement.length <= 80
        ? [loaderStatement]
        : wrappedLoaderExpression.length <= 80
          ? ["        const loader =", wrappedLoaderExpression]
          : [
              "        const loader =",
              "          module.componentRenderers[",
              `            ${JSON.stringify(descriptor.rendererId)}`,
              "          ];",
            ];
    lines.push(
      "    Object.freeze({",
      `      componentId: ${JSON.stringify(descriptor.componentId)},`,
      `      rendererId: ${JSON.stringify(descriptor.rendererId)},`,
      `      label: ${JSON.stringify(descriptor.label)},`,
      `      styleId: ${JSON.stringify(descriptor.styleId)},`,
      `      styleScope: ${JSON.stringify(descriptor.styleScope)},`,
      "      toolRequirements: Object.freeze([",
      ...descriptor.toolRequirements.flatMap((requirement) => [
        "        Object.freeze({",
        `          packageId: ${JSON.stringify(requirement.packageId)},`,
        ...renderFeatureSliceProperty(requirement.featureSlices),
        "        }),",
      ]),
      "      ]),",
      '      inputs: Object.freeze(["instance_id", "viewport_style_id"] as const),',
      "      loadStyle: async () => {",
      "        const module = await import(",
      `          ${JSON.stringify(styleSpecifier)}`,
      "        );",
      "        return module.default;",
      "      },",
      "      load: async () => {",
      "        const module = await import(",
      `          ${JSON.stringify(specifier)}`,
      "        );",
      ...loaderLines,
      '        if (typeof loader !== "function") {',
      "          throw new Error(",
      `            ${JSON.stringify(
        `Component frontend entry did not provide ${descriptor.rendererId}`,
      )},`,
      "          );",
      "        }",
      "        return loader();",
      "      },",
      "    }),",
    );
  }
  lines.push("  ]);", "");
  return lines.join("\n");
}

function renderGeneratedFrozenStringArray(property, values) {
  const compact = `      ${property}: Object.freeze([${values
    .map((value) => JSON.stringify(value))
    .join(", ")}]),`;
  if (compact.length <= 80) return [compact];
  return [
    `      ${property}: Object.freeze([`,
    ...values.map((value) => `        ${JSON.stringify(value)},`),
    "      ]),",
  ];
}

export function renderGeneratedModuleLifecycleSource(descriptors) {
  const lines = [
    "// @generated by tools/frontend/generate-component-renderers.mjs. Do not edit.",
    'import type { GeneratedModuleLifecycleDescriptor } from "../windows/runtime-lifecycle-registry.js";',
    "",
    "export const generatedModuleLifecycleDescriptors: ReadonlyArray<GeneratedModuleLifecycleDescriptor> =",
    "  Object.freeze([",
  ];
  for (const descriptor of descriptors) {
    lines.push(
      "    Object.freeze({",
      `      moduleId: ${JSON.stringify(descriptor.moduleId)},`,
      ...renderGeneratedFrozenStringArray("aliases", descriptor.aliases),
      ...renderGeneratedFrozenStringArray(
        "windowKinds",
        descriptor.windowKinds,
      ),
    );
    lines.push(
      `      displayName: ${JSON.stringify(descriptor.displayName)},`,
      "      policy: Object.freeze({",
      `        executionOwner: ${JSON.stringify(
        descriptor.policy.executionOwner,
      )},`,
      `        closeBehavior: ${JSON.stringify(
        descriptor.policy.closeBehavior,
      )},`,
      `        inactiveDesktopBehavior: ${JSON.stringify(
        descriptor.policy.inactiveDesktopBehavior,
      )},`,
      '        minimizedBehavior: "continue",',
      "      }),",
    );
    if (descriptor.fixedWindow === null) {
      lines.push("      fixedWindow: null,");
    } else {
      lines.push(
        "      fixedWindow: Object.freeze({",
        `        rendererId: ${JSON.stringify(
          descriptor.fixedWindow.rendererId,
        )},`,
        `        title: ${JSON.stringify(descriptor.fixedWindow.title)},`,
        `        minWidth: ${descriptor.fixedWindow.minWidth},`,
        `        minHeight: ${descriptor.fixedWindow.minHeight},`,
      );
      const projection = descriptor.fixedWindow.instanceProjection;
      if (projection !== undefined) {
        lines.push(
          "        instanceProjection: Object.freeze({",
          `          bindingKinds: Object.freeze(${JSON.stringify(projection.bindingKinds)} as const),`,
          "          styles: Object.freeze([",
          ...projection.styles.map(style => `            Object.freeze({ id: ${JSON.stringify(style.id)} as const, label: ${JSON.stringify(style.label)}, minWidth: ${style.minWidth}, minHeight: ${style.minHeight} }),`),
          "          ]),",
          `          fullPage: ${projection.fullPage},`,
          "        }),",
        );
      }
      lines.push("      }),");
    }
    lines.push("    }),");
  }
  lines.push("  ]);", "");
  return lines.join("\n");
}

export function renderGeneratedLimitsSource() {
  return [
    "// @generated by tools/frontend/generate-component-renderers.mjs. Do not edit.",
    `export const COMPONENT_STYLE_MAX_BYTES = ${componentStyleMaxBytes};`,
    "",
  ].join("\n");
}

async function writeOrCheckGeneratedFile(path, source, check) {
  if (!check) {
    await writeFile(path, source, "utf8");
    return;
  }
  let existing;
  try {
    existing = await readFile(path, "utf8");
  } catch (error) {
    if (error?.code === "ENOENT") {
      fail(`${path} is missing; run npm run component-renderers:generate`);
    }
    throw error;
  }
  if (existing !== source) {
    fail(`${path} is stale; run npm run component-renderers:generate`);
  }
}

export async function generateAuthorRendererRegistry({
  check = false,
  generatedPath = defaultGeneratedPath,
  generatedLimitsPath = generatedPath === defaultGeneratedPath
    ? defaultGeneratedLimitsPath
    : resolve(
        dirname(generatedPath),
        "component-authoring-limits.generated.ts",
      ),
  systemRoot = defaultSystemRoot,
} = {}) {
  const descriptors = await discoverAuthorRenderers({ systemRoot });
  const source = renderGeneratedSource(descriptors, generatedPath);
  const limitsSource = renderGeneratedLimitsSource();
  await writeOrCheckGeneratedFile(generatedPath, source, check);
  await writeOrCheckGeneratedFile(generatedLimitsPath, limitsSource, check);
  return { descriptors, source };
}

export async function generateModuleLifecycleRegistry({
  check = false,
  generatedPath = defaultGeneratedModuleLifecyclePath,
  moduleRoot = defaultModuleRoot,
} = {}) {
  const descriptors = await discoverModuleLifecycleDeclarations({
    moduleRoot,
  });
  const source = renderGeneratedModuleLifecycleSource(descriptors);
  await writeOrCheckGeneratedFile(generatedPath, source, check);
  return { descriptors, source };
}

async function main() {
  const arguments_ = process.argv.slice(2);
  const unexpected = arguments_.filter((argument) => argument !== "--check");
  if (unexpected.length > 0) {
    fail(`unknown arguments: ${unexpected.join(", ")}`);
  }
  const check = arguments_.includes("--check");
  const [rendererResult, moduleResult] = await Promise.all([
    generateAuthorRendererRegistry({ check }),
    generateModuleLifecycleRegistry({ check }),
  ]);
  process.stdout.write(
    `${check ? "Checked" : "Generated"} ${
      rendererResult.descriptors.length
    } author renderer registration(s) and ${
      moduleResult.descriptors.length
    } module lifecycle registration(s).\n`,
  );
}

if (
  process.argv[1] !== undefined &&
  pathToFileURL(resolve(process.argv[1])).href === import.meta.url
) {
  await main();
}
