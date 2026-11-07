import {
  lstat,
  mkdir,
  mkdtemp,
  open,
  readdir,
  rename,
  rm,
  rmdir,
} from "node:fs/promises";
import {
  basename,
  dirname,
  isAbsolute,
  relative,
  resolve,
  sep,
} from "node:path";
import { setTimeout as delay } from "node:timers/promises";

const buildRoot = resolve(import.meta.dirname, "../../build");
const windowsRenameRetryDelays = [100, 200, 400, 800, 1500, 2000];
const fail = (message) => {
  throw new Error(`Frontend output: ${message}`);
};
const within = (parent, path) => {
  const child = relative(parent, path);
  return (
    child !== "" &&
    child !== ".." &&
    !child.startsWith(`..${sep}`) &&
    !isAbsolute(child)
  );
};

async function statIfPresent(path) {
  try {
    return await lstat(path);
  } catch (error) {
    if (error.code === "ENOENT") return null;
    throw error;
  }
}

function regularDirectory(info, path) {
  if (info === null || info.isSymbolicLink() || !info.isDirectory())
    fail(`not a regular directory: ${path}`);
}

async function directoryAncestry(path) {
  const parent = dirname(path);
  if (parent !== path) await directoryAncestry(parent);
  regularDirectory(await statIfPresent(path), path);
}

const sameIdentity = (a, b) => a.dev === b.dev && a.ino === b.ino;
const sameEntry = (a, b) =>
  sameIdentity(a, b) &&
  a.mode === b.mode &&
  a.size === b.size &&
  a.mtimeMs === b.mtimeMs &&
  a.ctimeMs === b.ctimeMs;

async function ownedDirectory(path, parent, expected) {
  if (dirname(path) !== parent || !within(buildRoot, path))
    fail(`directory escapes its owned parent: ${path}`);
  await directoryAncestry(parent);
  const info = await statIfPresent(path);
  regularDirectory(info, path);
  if (!sameIdentity(info, expected)) fail(`directory was replaced: ${path}`);
}

async function removeOwnedDirectory(path, parent, expected) {
  if ((await statIfPresent(path)) === null) return;
  await ownedDirectory(path, parent, expected);
  // The absolute root and its ancestry are checked above; rm unlinks child links.
  await rm(path, { recursive: true });
}

/** Production builds and the long-lived dev server share this fail-closed lock. */
export async function acquireFrontendOutputLock(outputRoot) {
  if (
    typeof outputRoot !== "string" ||
    !isAbsolute(outputRoot) ||
    !within(buildRoot, resolve(outputRoot))
  )
    fail(`output must be below the repository build directory: ${outputRoot}`);
  outputRoot = resolve(outputRoot);
  await directoryAncestry(dirname(buildRoot));
  try {
    await mkdir(buildRoot);
  } catch (error) {
    if (error.code !== "EEXIST") throw error;
  }
  const parent = dirname(outputRoot);
  await directoryAncestry(parent);
  const outputInfo = await statIfPresent(outputRoot);
  if (outputInfo !== null) regularDirectory(outputInfo, outputRoot);
  const lockRoot = resolve(parent, `.${basename(outputRoot)}.build-lock`);
  try {
    await mkdir(lockRoot);
  } catch (error) {
    if (error.code !== "EEXIST") throw error;
    fail(
      `build/dev lock already exists: ${lockRoot}. Stop its owner or inspect the stale lock; it is never removed automatically.`,
    );
  }
  const info = await lstat(lockRoot);
  let released = false;
  const assertHeld = () => ownedDirectory(lockRoot, parent, info);
  return {
    lockRoot,
    assertHeld,
    async release() {
      if (released) return;
      await assertHeld();
      await rmdir(lockRoot);
      released = true;
    },
  };
}

async function tree(root) {
  const entries = new Map();
  const rootInfo = await statIfPresent(root);
  if (rootInfo === null) return entries;
  const visit = async (path, info) => {
    if (info.isSymbolicLink() || (!info.isDirectory() && !info.isFile()))
      fail(`not a regular output path: ${path}`);
    entries.set(relative(root, path), info);
    if (info.isDirectory()) {
      for (const name of (await readdir(path)).sort()) {
        const child = resolve(path, name);
        if (dirname(child) !== path || !within(root, child))
          fail(`output path escapes its root: ${child}`);
        await visit(child, await lstat(child));
      }
    }
  };
  regularDirectory(rootInfo, root);
  await visit(root, rootInfo);
  return entries;
}

async function unchangedTree(root, expected) {
  const actual = await tree(root);
  if (
    actual.size !== expected.size ||
    [...expected].some(([path, info]) => {
      const current = actual.get(path);
      return current === undefined || !sameEntry(info, current);
    })
  )
    fail(`output changed during its build: ${root}`);
}

async function stableBytes(path, expected) {
  const handle = await open(path, "r");
  try {
    if (!sameEntry(await handle.stat(), expected))
      fail(`file changed before comparison: ${path}`);
    const bytes = await handle.readFile();
    const current = await lstat(path);
    if (
      current.isSymbolicLink() ||
      !sameEntry(current, expected) ||
      !sameEntry(await handle.stat(), expected)
    )
      fail(`file changed during comparison: ${path}`);
    return bytes;
  } finally {
    await handle.close();
  }
}

async function absent(path) {
  if ((await statIfPresent(path)) !== null)
    fail(`refusing to replace an unexpected path: ${path}`);
}

async function renameOwnedDirectory(source, parent, expected, target, lock) {
  const retryDelays =
    process.platform === "win32" ? windowsRenameRetryDelays : [];
  for (let attempt = 0; ; attempt++) {
    await lock.assertHeld();
    await ownedDirectory(source, parent, expected);
    await directoryAncestry(dirname(target));
    await absent(target);
    try {
      await rename(source, target);
      return;
    } catch (error) {
      if (
        attempt >= retryDelays.length ||
        !["EACCES", "EPERM", "EBUSY"].includes(error.code)
      )
        throw error;
      // Windows scanners may briefly hold newly written trees; never replace a
      // destination or reuse ownership checks across the bounded wait (5s total).
      await delay(retryDelays[attempt]);
    }
  }
}

/** Build every asset first, then retain the original files whose bytes match. */
export async function buildWithStableFrontendOutput(outputRoot, buildAssets) {
  const lock = await acquireFrontendOutputLock(outputRoot);
  outputRoot = resolve(outputRoot);
  const parent = dirname(outputRoot);
  const backup = resolve(lock.lockRoot, "previous");
  let staging;
  let stagingInfo;
  let backupInfo;
  let recoveryRequired = false;
  let failure;
  try {
    const previous = await tree(outputRoot);
    // A sibling keeps relative sourcemap source paths independent of the nonce.
    staging = await mkdtemp(resolve(parent, `.${basename(outputRoot)}.stage-`));
    stagingInfo = await lstat(staging);
    await buildAssets(staging);
    await ownedDirectory(staging, parent, stagingInfo);
    const built = await tree(staging);
    await unchangedTree(outputRoot, previous);
    const matching = new Set();
    for (const [path, info] of built) {
      const old = previous.get(path);
      if (info.isFile() && old?.isFile() && info.size === old.size) {
        if (
          (await stableBytes(resolve(staging, path), info)).equals(
            await stableBytes(resolve(outputRoot, path), old),
          )
        )
          matching.add(path);
      }
    }
    const sameTree =
      previous.size === built.size &&
      [...built].every(([path, info]) =>
        info.isDirectory()
          ? previous.get(path)?.isDirectory()
          : matching.has(path),
      );
    await lock.assertHeld();
    await unchangedTree(outputRoot, previous);
    if (!sameTree) {
      const reused = [];
      try {
        if (previous.size !== 0) {
          await renameOwnedDirectory(
            outputRoot,
            parent,
            previous.get(""),
            backup,
            lock,
          );
          backupInfo = previous.get("");
          for (const path of matching) {
            await rm(resolve(staging, path));
            await rename(resolve(backup, path), resolve(staging, path));
            reused.push(path);
          }
        }
        // Readers see a complete tree, never the partially generated staging tree.
        await renameOwnedDirectory(
          staging,
          parent,
          stagingInfo,
          outputRoot,
          lock,
        );
      } catch (error) {
        if (backupInfo !== undefined) {
          try {
            await lock.assertHeld();
            await ownedDirectory(staging, parent, stagingInfo);
            await ownedDirectory(backup, lock.lockRoot, backupInfo);
            await absent(outputRoot);
            for (const path of reused.reverse())
              await rename(resolve(staging, path), resolve(backup, path));
            await renameOwnedDirectory(
              backup,
              lock.lockRoot,
              backupInfo,
              outputRoot,
              lock,
            );
            backupInfo = undefined;
          } catch (rollbackError) {
            recoveryRequired = true;
            throw new AggregateError(
              [error, rollbackError],
              `Frontend publication needs manual recovery; previous output is at ${backup}. Lock and staging were retained.`,
            );
          }
        }
        throw error;
      }
      if (backupInfo !== undefined) {
        try {
          await lock.assertHeld();
          await removeOwnedDirectory(backup, lock.lockRoot, backupInfo);
          backupInfo = undefined;
        } catch (error) {
          recoveryRequired = true;
          throw new Error(
            `Frontend output was published, but backup cleanup failed at ${backup}; the lock was retained.`,
            { cause: error },
          );
        }
      }
    }
  } catch (error) {
    failure = error;
  }
  if (!recoveryRequired) {
    try {
      await lock.assertHeld();
      if (staging !== undefined)
        await removeOwnedDirectory(staging, parent, stagingInfo);
      await lock.release();
    } catch (error) {
      failure = new AggregateError(
        failure === undefined ? [error] : [failure, error],
        `Frontend cleanup failed; inspect the retained lock at ${lock.lockRoot}.`,
      );
    }
  }
  if (failure !== undefined) throw failure;
}
