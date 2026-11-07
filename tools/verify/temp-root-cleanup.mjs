import { chmod, readdir, rm } from "node:fs/promises";
import { isAbsolute, relative, resolve, sep } from "node:path";

const REMOVE_OPTIONS = {
  force: true,
  maxRetries: 4,
  recursive: true,
  retryDelay: 100,
};

function errorCode(error) {
  return typeof error === "object" && error !== null ? error.code : undefined;
}

export function assertTempParentOutsideProject(allowedTempRoot, projectRoot) {
  const temp = resolve(allowedTempRoot);
  const project = resolve(projectRoot);
  for (const [parent, target] of [
    [project, temp],
    [temp, project],
  ]) {
    const child = relative(parent, target);
    if (
      child === "" ||
      (child !== ".." && !child.startsWith(`..${sep}`) && !isAbsolute(child))
    ) {
      throw new Error(
        "Pytest temp and project resource roots must not overlap",
      );
    }
  }
}

export function assertVerifiedTempRoot(tempRoot, allowedTempRoot) {
  const target = resolve(tempRoot);
  const allowedRoot = resolve(allowedTempRoot);
  const child = relative(allowedRoot, target);
  if (
    child === "" ||
    child === ".." ||
    child.startsWith(`..${sep}`) ||
    isAbsolute(child) ||
    resolve(allowedRoot, child) !== target
  ) {
    throw new Error(
      `Refusing to use pytest temp directory outside ${allowedRoot}`,
    );
  }
  return target;
}

async function makeTreeWritable(path) {
  let entries;
  try {
    entries = await readdir(path, { withFileTypes: true });
  } catch (error) {
    if (errorCode(error) === "ENOENT") return;
    if (errorCode(error) !== "ENOTDIR") throw error;
    await chmod(path, 0o600);
    return;
  }

  for (const entry of entries) {
    const child = resolve(path, entry.name);
    if (entry.isDirectory() && !entry.isSymbolicLink()) {
      await makeTreeWritable(child);
    } else if (!entry.isSymbolicLink()) {
      try {
        await chmod(child, 0o600);
      } catch (error) {
        if (errorCode(error) !== "ENOENT") throw error;
      }
    }
  }
  try {
    await chmod(path, 0o700);
  } catch (error) {
    if (errorCode(error) !== "ENOENT") throw error;
  }
}

export async function removeVerifiedTempRoot(tempRoot, allowedTempRoot) {
  const target = assertVerifiedTempRoot(tempRoot, allowedTempRoot);

  try {
    await rm(target, { force: true, recursive: true });
    return;
  } catch (error) {
    if (errorCode(error) !== "EPERM" && errorCode(error) !== "EACCES") {
      throw error;
    }
  }

  await makeTreeWritable(target);
  await rm(target, REMOVE_OPTIONS);
}

export async function runWithCleanupPreservingFailure(
  operation,
  cleanup,
  reportSecondaryCleanupFailure,
) {
  let result;
  try {
    result = await operation();
  } catch (primaryError) {
    try {
      await cleanup();
    } catch (cleanupError) {
      try {
        reportSecondaryCleanupFailure(cleanupError);
      } catch {
        // Reporting cleanup trouble must not replace the verification failure.
      }
    }
    throw primaryError;
  }
  await cleanup();
  return result;
}
