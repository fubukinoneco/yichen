import { readFile, realpath } from "node:fs/promises";
import {
  dirname,
  isAbsolute,
  relative,
  resolve as resolvePath,
  sep,
} from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const repositoryRoot = resolvePath(
  dirname(fileURLToPath(import.meta.url)),
  "../..",
);
const emittedTestOutputName =
  process.env.YICHEN_FRONTEND_TEST_OUTPUT_NAME ?? "yichen-desktop-ui-tests";
if (!/^yichen-[a-z0-9]+(?:-[a-z0-9]+)*$/u.test(emittedTestOutputName)) {
  throw new Error("Invalid emitted CSS test output directory name");
}
const emittedTestRoot = resolvePath(repositoryRoot, ".tmp", emittedTestOutputName);
const repositoryRealPath = realpath(repositoryRoot);
const INLINE_CSS_SCHEME = "yichen-css-inline:";
const PNG_DATA_SCHEME = "yichen-png-data:";
const AVATAR_CROP_SCHEME = "yichen-avatar-crop:";
const avatarCropRelativePath = "core/beichen_hub/native_ui/avatar-crop.js";
const avatarCropSourcePath = resolvePath(repositoryRoot, avatarCropRelativePath);

function isInside(root, target) {
  const suffix = relative(root, target);
  return suffix !== "" && suffix !== ".." &&
    !suffix.startsWith(`..${sep}`) && !isAbsolute(suffix);
}

export async function resolve(specifier, context, nextResolve) {
  const isPng = specifier.endsWith(".png");
  const isAvatarCrop = specifier.endsWith("/avatar-crop.js");
  const cssSpecifier = specifier.endsWith(".css?inline")
    ? specifier.slice(0, -"?inline".length)
    : specifier;
  if (
    (!cssSpecifier.endsWith(".css") && !isPng && !isAvatarCrop) ||
    context.parentURL === undefined ||
    !context.parentURL.startsWith("file:")
  ) {
    return nextResolve(specifier, context);
  }
  if (!isInside(emittedTestRoot, fileURLToPath(context.parentURL))) {
    return nextResolve(specifier, context);
  }
  const targetUrl = new URL(cssSpecifier, context.parentURL);
  if (targetUrl.protocol !== "file:" || targetUrl.search !== "" || targetUrl.hash !== "") {
    return nextResolve(specifier, context);
  }
  const emittedTarget = fileURLToPath(targetUrl);
  const sourceRelativePath = relative(emittedTestRoot, emittedTarget);
  if (!isInside(emittedTestRoot, emittedTarget)) {
    return nextResolve(specifier, context);
  }
  if (isAvatarCrop) {
    if (emittedTarget !== resolvePath(emittedTestRoot, avatarCropRelativePath)) {
      return nextResolve(specifier, context);
    }
    return { shortCircuit: true, url: `${AVATAR_CROP_SCHEME}${encodeURIComponent(pathToFileURL(avatarCropSourcePath).href)}` };
  }
  const sourceUrl = pathToFileURL(
    resolvePath(repositoryRoot, sourceRelativePath),
  );
  return {
    shortCircuit: true,
    url: `${isPng ? PNG_DATA_SCHEME : INLINE_CSS_SCHEME}${encodeURIComponent(sourceUrl.href)}`,
  };
}

export async function load(url, context, nextLoad) {
  const isPng = url.startsWith(PNG_DATA_SCHEME);
  const isAvatarCrop = url.startsWith(AVATAR_CROP_SCHEME);
  if (!isPng && !isAvatarCrop && !url.startsWith(INLINE_CSS_SCHEME)) return nextLoad(url, context);
  const scheme = isAvatarCrop ? AVATAR_CROP_SCHEME : isPng ? PNG_DATA_SCHEME : INLINE_CSS_SCHEME;
  const extension = isAvatarCrop ? ".js" : isPng ? ".png" : ".css";
  const sourceUrl = new URL(decodeURIComponent(url.slice(scheme.length)));
  if (sourceUrl.protocol !== "file:" || sourceUrl.search !== "" || sourceUrl.hash !== "") {
    throw new Error("Invalid source test asset URL");
  }
  const sourcePath = fileURLToPath(sourceUrl);
  if (!sourcePath.endsWith(extension) || !isInside(repositoryRoot, sourcePath)) {
    throw new Error("Source test asset path escaped its repository");
  }
  if (isAvatarCrop && sourcePath !== avatarCropSourcePath) {
    throw new Error("Invalid shared avatar crop source path");
  }
  const realSourcePath = await realpath(sourcePath);
  if (!realSourcePath.endsWith(extension) || !isInside(await repositoryRealPath, realSourcePath)) {
    throw new Error("Source test asset real path escaped its repository");
  }
  if (isAvatarCrop && realSourcePath !== await realpath(avatarCropSourcePath)) {
    throw new Error("Invalid shared avatar crop real source path");
  }
  const value = isPng
    ? `data:image/png;base64,${(await readFile(realSourcePath)).toString("base64")}`
    : await readFile(realSourcePath, "utf8");
  return {
    format: "module",
    shortCircuit: true,
    source: isAvatarCrop ? value : `export default ${JSON.stringify(value)};`,
  };
}
