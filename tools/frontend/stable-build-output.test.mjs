import assert from "node:assert/strict";
import fs, {
  cp,
  lstat,
  mkdir,
  mkdtemp,
  readdir,
  readFile,
  realpath,
  rm,
  rmdir,
  symlink,
  unlink,
  utimes,
  writeFile,
} from "node:fs/promises";
import { syncBuiltinESMExports } from "node:module";
import { basename, dirname, relative, resolve } from "node:path";
import test from "node:test";
import timers from "node:timers/promises";
import { build } from "esbuild";
import {
  acquireFrontendOutputLock,
  buildWithStableFrontendOutput,
} from "./stable-build-output.mjs";

const buildRoot = resolve(import.meta.dirname, "../../build");
const oldTime = new Date("2001-02-03T04:05:06.000Z");

async function fixture(t) {
  try {
    await mkdir(buildRoot);
  } catch (error) {
    if (error.code !== "EEXIST") throw error;
  }
  assert.equal((await lstat(buildRoot)).isSymbolicLink(), false);
  assert.equal(relative(buildRoot, await realpath(buildRoot)), "");
  const parent = await mkdtemp(resolve(buildRoot, ".frontend-stable-test-"));
  const identity = await lstat(parent);
  t.after(async () => {
    assert.equal(dirname(parent), buildRoot);
    assert.match(basename(parent), /^\.frontend-stable-test-[A-Za-z0-9]+$/u);
    const current = await lstat(parent);
    assert.equal(current.isSymbolicLink(), false);
    assert.equal(current.isDirectory(), true);
    assert.equal(current.dev, identity.dev);
    assert.equal(current.ino, identity.ino);
    assert.equal(relative(parent, await realpath(parent)), "");
    await rm(parent, { recursive: true });
  });
  return { parent, output: resolve(parent, "yichen-desktop-ui") };
}

async function put(root, path, content) {
  const target = resolve(root, path);
  await mkdir(dirname(target), { recursive: true });
  await writeFile(target, content);
}

async function snapshot(root) {
  const files = {};
  const directories = [];
  const visit = async (path) => {
    const info = await lstat(path);
    const key = relative(root, path).replaceAll("\\", "/");
    if (info.isDirectory()) {
      directories.push(key);
      for (const name of (await readdir(path)).sort())
        await visit(resolve(path, name));
    } else {
      assert.equal(info.isFile(), true);
      assert.equal(info.isSymbolicLink(), false);
      files[key] = {
        bytes: await readFile(path),
        mtimeMs: info.mtimeMs,
        ino: info.ino,
      };
    }
  };
  await visit(root);
  return { files, directories };
}

async function ageOutput(root) {
  const { files } = await snapshot(root);
  for (const path of Object.keys(files))
    await utimes(resolve(root, path), oldTime, oldTime);
  return snapshot(root);
}

function contents(state) {
  return Object.fromEntries(
    Object.entries(state.files).map(([path, file]) => [path, file.bytes]),
  );
}

async function noTransactions(parent) {
  assert.deepEqual(
    (await readdir(parent)).filter((name) =>
      name.startsWith(".yichen-desktop-ui."),
    ),
    [],
  );
}

function publicationFaults(t, { platform = "win32", rename, pause } = {}) {
  const originalRename = fs.rename;
  const originalPlatform = Object.getOwnPropertyDescriptor(process, "platform");
  const waits = [];
  const renameMock = t.mock.method(fs, "rename", (source, target) =>
    rename(source, target, originalRename),
  );
  const delayMock = t.mock.method(
    timers,
    "setTimeout",
    async (milliseconds) => {
      waits.push(milliseconds);
      await pause?.();
    },
  );
  Object.defineProperty(process, "platform", { value: platform });
  syncBuiltinESMExports();
  t.after(() => {
    renameMock.mock.restore();
    delayMock.mock.restore();
    Object.defineProperty(process, "platform", originalPlatform);
    syncBuiltinESMExports();
  });
  return waits;
}

function renameError(code, source, target) {
  return Object.assign(new Error(`injected ${code}: rename`), {
    code,
    syscall: "rename",
    path: source,
    dest: target,
  });
}

test("stable frontend rebuilds real bundles without changing identical files, and publishes the complete changed tree", async (t) => {
  const { parent, output } = await fixture(t);
  const source = resolve(parent, "src");
  const publicRoot = resolve(parent, "public");
  await put(
    source,
    "main.ts",
    'import "./main.css"; export const value = "first";',
  );
  await put(source, "main.css", "body { color: red; }");
  for (const [path, bytes] of Object.entries({
    "preserved.txt": "untouched",
    "changed.txt": "before",
    "stale/old.txt": "stale",
    "switch-file": "file",
    "switch-dir/old.txt": "directory",
  }))
    await put(publicRoot, path, bytes);
  await mkdir(resolve(publicRoot, "empty-kept"));
  await mkdir(resolve(publicRoot, "empty-removed"));
  let builds = 0;
  let expected;
  const compile = async (staging) => {
    builds++;
    await build({
      stdin: {
        contents: "self.onmessage = () => postMessage(42);",
        loader: "js",
      },
      outfile: resolve(staging, "assets/worker.js"),
      bundle: true,
      sourcemap: true,
      logLevel: "silent",
    });
    const result = await build({
      entryPoints: { main: resolve(source, "main.ts") },
      outdir: resolve(staging, "assets"),
      entryNames: "[name]-[hash]",
      bundle: true,
      format: "esm",
      minify: true,
      sourcemap: true,
      metafile: true,
      logLevel: "silent",
    });
    await cp(publicRoot, staging, { recursive: true });
    await put(
      staging,
      "assets/private-tool-workers/catalog.json",
      '{"modules":[]}',
    );
    await put(
      staging,
      "assets/pdf.worker.mjs",
      "export const pdfWorker = true;",
    );
    const script = Object.keys(result.metafile.outputs).find((path) =>
      path.endsWith(".js"),
    );
    await put(
      staging,
      "index.html",
      `<script src="./${relative(staging, resolve(script)).replaceAll("\\", "/")}"></script>`,
    );
    expected = await snapshot(staging);
  };
  await buildWithStableFrontendOutput(output, compile);
  const originalRoot = await lstat(output);
  const original = await ageOutput(output);
  await buildWithStableFrontendOutput(output, compile);
  assert.equal(builds, 2, "unchanged output must not skip the actual builds");
  assert.deepEqual(await snapshot(output), original);
  assert.equal((await lstat(output)).ino, originalRoot.ino);

  await put(
    source,
    "main.ts",
    'import "./main.css"; export const value = "second";',
  );
  await put(publicRoot, "changed.txt", "after!");
  await unlink(resolve(publicRoot, "stale/old.txt"));
  await rmdir(resolve(publicRoot, "stale"));
  await unlink(resolve(publicRoot, "switch-file"));
  await put(publicRoot, "switch-file/new.txt", "now a directory");
  await unlink(resolve(publicRoot, "switch-dir/old.txt"));
  await rmdir(resolve(publicRoot, "switch-dir"));
  await put(publicRoot, "switch-dir", "now a file");
  await rmdir(resolve(publicRoot, "empty-removed"));
  await put(publicRoot, "new.txt", "new");
  await buildWithStableFrontendOutput(output, compile);
  const changed = await snapshot(output);
  assert.equal(builds, 3);
  assert.deepEqual(contents(changed), contents(expected));
  assert.deepEqual(changed.directories, expected.directories);
  assert.equal(changed.files["changed.txt"].bytes.toString(), "after!");
  assert.notEqual(
    changed.files["changed.txt"].mtimeMs,
    original.files["changed.txt"].mtimeMs,
  );
  assert.equal(changed.files["stale/old.txt"], undefined);
  for (const [path, info] of Object.entries(original.files)) {
    if (changed.files[path]?.bytes.equals(info.bytes))
      assert.deepEqual(
        changed.files[path],
        info,
        `must retain the original file: ${path}`,
      );
  }
  const oldMain = Object.keys(original.files).find((path) =>
    /^assets\/main-.*\.js$/u.test(path),
  );
  assert.equal(
    changed.files[oldMain],
    undefined,
    "obsolete hashed entries must be removed",
  );
  await noTransactions(parent);
});

test("stable frontend leaves the old complete output untouched when a later build phase fails", async (t) => {
  const { parent, output } = await fixture(t);
  await buildWithStableFrontendOutput(output, async (staging) => {
    await put(staging, "index.html", "old index");
    await put(staging, "assets/main.js", "old main");
  });
  const previous = await ageOutput(output);
  const rootInfo = await lstat(output);
  await assert.rejects(
    buildWithStableFrontendOutput(output, async (staging) => {
      await put(staging, "assets/worker.js", "completed first phase");
      await build({
        stdin: { contents: "export const = ;", loader: "js" },
        outfile: resolve(staging, "assets/main.js"),
        logLevel: "silent",
      });
    }),
    /Build failed/u,
  );
  assert.deepEqual(await snapshot(output), previous);
  assert.equal((await lstat(output)).ino, rootInfo.ino);
  await noTransactions(parent);
});

test("stable frontend build and dev locks exclude each other and never guess that a stale lock is disposable", async (t) => {
  const { parent, output } = await fixture(t);
  let enter;
  let resume;
  const entered = new Promise((resolve) => {
    enter = resolve;
  });
  const gate = new Promise((resolve) => {
    resume = resolve;
  });
  const active = buildWithStableFrontendOutput(output, async (staging) => {
    enter();
    await gate;
    await put(staging, "index.html", "first");
  });
  await entered;
  try {
    await assert.rejects(
      acquireFrontendOutputLock(output),
      /build\/dev lock already exists/u,
    );
    await assert.rejects(
      buildWithStableFrontendOutput(output, () =>
        assert.fail("must not build concurrently"),
      ),
      /build\/dev lock already exists/u,
    );
  } finally {
    resume();
    await active;
  }
  const dev = await acquireFrontendOutputLock(output);
  try {
    await assert.rejects(
      buildWithStableFrontendOutput(output, () =>
        assert.fail("must not build during dev"),
      ),
      /build\/dev lock already exists/u,
    );
  } finally {
    await dev.release();
  }
  const lockRoot = resolve(parent, ".yichen-desktop-ui.build-lock");
  await mkdir(lockRoot);
  await put(lockRoot, "owner.json", '{"pid":-1}');
  await assert.rejects(
    acquireFrontendOutputLock(output),
    /never removed automatically/u,
  );
  assert.equal(
    await readFile(resolve(lockRoot, "owner.json"), "utf8"),
    '{"pid":-1}',
  );
});

test("stable frontend rejects file roots, linked parents, and linked output paths without touching their targets", async (t) => {
  const { parent, output } = await fixture(t);
  const outside = resolve(parent, "outside");
  await put(outside, "sentinel.txt", "do not touch");
  const untouched = await ageOutput(outside);
  const notCalled = () =>
    assert.fail("unsafe output must be rejected before building");
  await writeFile(output, "not a directory");
  await assert.rejects(
    buildWithStableFrontendOutput(output, notCalled),
    /not a regular directory/u,
  );
  assert.equal(await readFile(output, "utf8"), "not a directory");
  await unlink(output);
  await symlink(outside, output, "junction");
  await assert.rejects(
    buildWithStableFrontendOutput(output, notCalled),
    /not a regular directory/u,
  );
  await unlink(output);
  await mkdir(output);
  await symlink(outside, resolve(output, "nested"), "junction");
  await assert.rejects(
    buildWithStableFrontendOutput(output, notCalled),
    /not a regular output path/u,
  );
  const linkParent = resolve(parent, "linked-parent");
  await symlink(outside, linkParent, "junction");
  await assert.rejects(
    buildWithStableFrontendOutput(
      resolve(linkParent, "yichen-desktop-ui"),
      notCalled,
    ),
    /not a regular directory/u,
  );
  await assert.rejects(
    buildWithStableFrontendOutput(
      resolve(buildRoot, "../not-build-output"),
      notCalled,
    ),
    /must be below the repository build directory/u,
  );
  assert.deepEqual(await snapshot(outside), untouched);
  await noTransactions(parent);
});

test("stable frontend rejects staged links and preserves the old output on validation failure", async (t) => {
  const { parent, output } = await fixture(t);
  const outside = resolve(parent, "outside");
  await put(outside, "sentinel.txt", "external");
  await buildWithStableFrontendOutput(output, (staging) =>
    put(staging, "index.html", "previous"),
  );
  const previous = await ageOutput(output);
  const untouched = await ageOutput(outside);
  await assert.rejects(
    buildWithStableFrontendOutput(output, async (staging) => {
      await put(staging, "index.html", "partial");
      await symlink(outside, resolve(staging, "linked-asset"), "junction");
    }),
    /not a regular output path/u,
  );
  assert.deepEqual(await snapshot(output), previous);
  assert.deepEqual(await snapshot(outside), untouched);
  await noTransactions(parent);
});

test("stable frontend refuses to delete a staging root replaced by a link and retains its lock for inspection", async (t) => {
  const { parent, output } = await fixture(t);
  const outside = resolve(parent, "outside");
  await put(outside, "sentinel.txt", "external");
  const untouched = await ageOutput(outside);
  let stagingPath;
  await assert.rejects(
    buildWithStableFrontendOutput(output, async (staging) => {
      stagingPath = staging;
      assert.equal(dirname(staging), parent);
      assert.match(
        basename(staging),
        /^\.yichen-desktop-ui\.stage-[A-Za-z0-9]+$/u,
      );
      await rmdir(staging);
      await symlink(outside, staging, "junction");
    }),
    /cleanup failed/u,
  );
  assert.equal((await lstat(stagingPath)).isSymbolicLink(), true);
  assert.equal(
    (
      await lstat(resolve(parent, ".yichen-desktop-ui.build-lock"))
    ).isDirectory(),
    true,
  );
  assert.deepEqual(await snapshot(outside), untouched);
});

test("stable frontend detects an output changed outside the lock instead of overwriting it", async (t) => {
  const { parent, output } = await fixture(t);
  await buildWithStableFrontendOutput(output, (staging) =>
    put(staging, "index.html", "previous"),
  );
  await assert.rejects(
    buildWithStableFrontendOutput(output, async (staging) => {
      await put(staging, "index.html", "new build");
      await put(output, "index.html", "outside writer changed this");
    }),
    /output changed during its build/u,
  );
  assert.equal(
    await readFile(resolve(output, "index.html"), "utf8"),
    "outside writer changed this",
  );
  await noTransactions(parent);
});

test("stable frontend retries transient Windows directory moves and retains matching files", async (t) => {
  const { parent, output } = await fixture(t);
  await buildWithStableFrontendOutput(output, async (staging) => {
    await put(staging, "index.html", "previous");
    await put(staging, "assets/kept.js", "identical");
  });
  const previous = await ageOutput(output);
  const backup = resolve(parent, ".yichen-desktop-ui.build-lock/previous");
  let retiring = 0;
  let publishing = 0;
  let builds = 0;
  const waits = publicationFaults(t, {
    async rename(source, target, move) {
      if (source === output && target === backup && retiring++ === 0)
        throw renameError("EPERM", source, target);
      if (target === output) {
        const code = ["EACCES", "EBUSY"][publishing++];
        if (code) throw renameError(code, source, target);
      }
      return move(source, target);
    },
    async pause() {
      await assert.rejects(
        acquireFrontendOutputLock(output),
        /build\/dev lock already exists/u,
      );
    },
  });
  await buildWithStableFrontendOutput(output, async (staging) => {
    builds++;
    await put(staging, "index.html", "published");
    await put(staging, "assets/kept.js", "identical");
    await put(staging, "assets/new.js", "new");
  });
  const published = await snapshot(output);
  assert.equal(builds, 1);
  assert.equal(retiring, 2);
  assert.equal(publishing, 3);
  assert.deepEqual(waits, [100, 100, 200]);
  assert.equal(published.files["index.html"].bytes.toString(), "published");
  assert.equal(published.files["assets/new.js"].bytes.toString(), "new");
  assert.deepEqual(
    published.files["assets/kept.js"],
    previous.files["assets/kept.js"],
  );
  await noTransactions(parent);
});

test("stable frontend exhausts bounded Windows publication retries then restores the complete original output", async (t) => {
  const { parent, output } = await fixture(t);
  await buildWithStableFrontendOutput(output, async (staging) => {
    await put(staging, "index.html", "previous");
    await put(staging, "assets/kept.js", "identical");
  });
  const previous = await ageOutput(output);
  const rootInfo = await lstat(output);
  const backup = resolve(parent, ".yichen-desktop-ui.build-lock/previous");
  let publishing = 0;
  let restoring = 0;
  let failure;
  const waits = publicationFaults(t, {
    async rename(source, target, move) {
      if (target === output) {
        if (source === backup) {
          if (restoring++ === 0) throw renameError("EBUSY", source, target);
        } else {
          publishing++;
          failure ??= renameError("EPERM", source, target);
          throw failure;
        }
      }
      return move(source, target);
    },
  });
  await assert.rejects(
    buildWithStableFrontendOutput(output, async (staging) => {
      await put(staging, "index.html", "unpublished");
      await put(staging, "assets/kept.js", "identical");
    }),
    (error) => error === failure,
  );
  assert.equal(publishing, 7);
  assert.equal(restoring, 2);
  assert.deepEqual(waits, [100, 200, 400, 800, 1500, 2000, 100]);
  assert.deepEqual(await snapshot(output), previous);
  assert.equal((await lstat(output)).ino, rootInfo.ino);
  await noTransactions(parent);
});

test("stable frontend does not retry non-Windows or non-transient publication errors", async (t) => {
  for (const [platform, code] of [
    ["linux", "EPERM"],
    ["darwin", "EACCES"],
    ["win32", "ENOENT"],
    ["win32", "EXDEV"],
    ["win32", "ENOTEMPTY"],
  ]) {
    await t.test(`${platform} ${code}`, async (t) => {
      const { parent, output } = await fixture(t);
      await buildWithStableFrontendOutput(output, (staging) =>
        put(staging, "index.html", "previous"),
      );
      const previous = await ageOutput(output);
      let attempts = 0;
      let failure;
      const waits = publicationFaults(t, {
        platform,
        async rename(source, target, move) {
          if (target === output && dirname(source) === parent) {
            attempts++;
            failure = renameError(code, source, target);
            throw failure;
          }
          return move(source, target);
        },
      });
      await assert.rejects(
        buildWithStableFrontendOutput(output, (staging) =>
          put(staging, "index.html", "unpublished"),
        ),
        (error) => error === failure,
      );
      assert.equal(attempts, 1);
      assert.deepEqual(waits, []);
      assert.deepEqual(await snapshot(output), previous);
      await noTransactions(parent);
    });
  }
});

test("stable frontend rechecks transaction identities and target absence before retrying", async (t) => {
  for (const changed of ["staging", "lock", "target"]) {
    await t.test(changed, async (t) => {
      const { parent, output } = await fixture(t);
      await buildWithStableFrontendOutput(output, (staging) =>
        put(staging, "index.html", "previous"),
      );
      const lock = resolve(parent, ".yichen-desktop-ui.build-lock");
      const saved = resolve(parent, "saved-owned-directory");
      let stagingPath;
      let attempts = 0;
      let changedPath;
      const waits = publicationFaults(t, {
        async rename(source, target, move) {
          if (target === output && dirname(source) === parent) {
            attempts++;
            throw renameError("EPERM", source, target);
          }
          return move(source, target);
        },
        async pause() {
          changedPath =
            changed === "staging"
              ? stagingPath
              : changed === "lock"
                ? lock
                : output;
          if (changed !== "target") await fs.rename(changedPath, saved);
          await put(changedPath, "sentinel.txt", "outside writer");
        },
      });
      await assert.rejects(
        buildWithStableFrontendOutput(output, async (staging) => {
          stagingPath = staging;
          await put(staging, "index.html", "unpublished");
        }),
        /needs manual recovery/u,
      );
      assert.equal(
        attempts,
        1,
        "must not rename after a failed safety recheck",
      );
      assert.deepEqual(waits, [100]);
      assert.equal(
        await readFile(resolve(changedPath, "sentinel.txt"), "utf8"),
        "outside writer",
      );
      assert.equal((await lstat(lock)).isDirectory(), true);
      assert.equal((await lstat(stagingPath)).isDirectory(), true);
      assert.equal(
        await readFile(
          resolve(changed === "lock" ? saved : lock, "previous/index.html"),
          "utf8",
        ),
        "previous",
      );
    });
  }
});

test("stable frontend retains recovery data when Windows rollback rename retries also exhaust", async (t) => {
  const { parent, output } = await fixture(t);
  await buildWithStableFrontendOutput(output, async (staging) => {
    await put(staging, "index.html", "previous");
    await put(staging, "assets/kept.js", "identical");
  });
  const previous = await ageOutput(output);
  const lock = resolve(parent, ".yichen-desktop-ui.build-lock");
  const backup = resolve(lock, "previous");
  let stagingPath;
  let publishing = 0;
  let restoring = 0;
  const waits = publicationFaults(t, {
    async rename(source, target, move) {
      if (target === output) {
        if (source === backup) restoring++;
        else publishing++;
        throw renameError("EPERM", source, target);
      }
      return move(source, target);
    },
  });
  await assert.rejects(
    buildWithStableFrontendOutput(output, async (staging) => {
      stagingPath = staging;
      await put(staging, "index.html", "unpublished");
      await put(staging, "assets/kept.js", "identical");
    }),
    (error) =>
      error instanceof AggregateError &&
      /needs manual recovery/u.test(error.message) &&
      error.errors.length === 2 &&
      error.errors.every((failure) => failure.code === "EPERM"),
  );
  assert.equal(publishing, 7);
  assert.equal(restoring, 7);
  assert.deepEqual(
    waits,
    [100, 200, 400, 800, 1500, 2000, 100, 200, 400, 800, 1500, 2000],
  );
  await assert.rejects(lstat(output), { code: "ENOENT" });
  assert.equal((await lstat(lock)).isDirectory(), true);
  assert.equal((await lstat(stagingPath)).isDirectory(), true);
  assert.deepEqual(await snapshot(backup), previous);
});

test("stable frontend does not replay a rename whose source and target changed despite an error", async (t) => {
  const { parent, output } = await fixture(t);
  await buildWithStableFrontendOutput(output, (staging) =>
    put(staging, "index.html", "previous"),
  );
  const previous = await ageOutput(output);
  const lock = resolve(parent, ".yichen-desktop-ui.build-lock");
  let stagingPath;
  let attempts = 0;
  const waits = publicationFaults(t, {
    async rename(source, target, move) {
      await move(source, target);
      if (target === output) {
        attempts++;
        throw renameError("EPERM", source, target);
      }
    },
  });
  await assert.rejects(
    buildWithStableFrontendOutput(output, async (staging) => {
      stagingPath = staging;
      await put(staging, "index.html", "published but outcome was uncertain");
    }),
    /needs manual recovery/u,
  );
  assert.equal(attempts, 1);
  assert.deepEqual(waits, [100]);
  assert.equal(
    await readFile(resolve(output, "index.html"), "utf8"),
    "published but outcome was uncertain",
  );
  assert.deepEqual(await snapshot(resolve(lock, "previous")), previous);
  assert.equal((await lstat(lock)).isDirectory(), true);
  await assert.rejects(lstat(stagingPath), { code: "ENOENT" });
});
