import assert from "node:assert/strict";
import { chmod, mkdir, mkdtemp, rm, stat, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import test from "node:test";

import {
  assertTempParentOutsideProject,
  removeVerifiedTempRoot,
  runWithCleanupPreservingFailure,
} from "./temp-root-cleanup.mjs";

test("rejects overlapping project and pytest temp roots in either direction", () => {
  const project = join(tmpdir(), "yichen-verify-project");
  for (const temp of [
    project,
    join(project, ".tmp", "pytest"),
    dirname(project),
  ]) {
    assert.throws(
      () => assertTempParentOutsideProject(temp, project),
      /must not overlap/u,
    );
  }
  assert.doesNotThrow(() =>
    assertTempParentOutsideProject(`${project}-temp`, project),
  );
});

test("removes a read-only credential snapshot below the verified root", async (t) => {
  const allowedRoot = await mkdtemp(join(tmpdir(), "yichen-verify-cleanup-"));
  t.after(() => rm(allowedRoot, { force: true, recursive: true }));
  const tempRoot = join(allowedRoot, "pytest-run");
  const credential = join(tempRoot, "ocr", "current", "credential.json");
  await mkdir(dirname(credential), { recursive: true });
  await writeFile(credential, "{}", "utf8");
  await chmod(credential, 0o400);
  await chmod(dirname(credential), 0o500);
  await chmod(dirname(dirname(credential)), 0o500);
  await chmod(tempRoot, 0o500);

  await removeVerifiedTempRoot(tempRoot, allowedRoot);

  await assert.rejects(stat(tempRoot), { code: "ENOENT" });
  assert.equal((await stat(allowedRoot)).isDirectory(), true);
  await removeVerifiedTempRoot(
    join(allowedRoot, "already-absent"),
    allowedRoot,
  );
});

test("refuses to remove the allowed root or a path outside it", async (t) => {
  const allowedRoot = await mkdtemp(join(tmpdir(), "yichen-verify-boundary-"));
  t.after(() => rm(allowedRoot, { force: true, recursive: true }));

  await assert.rejects(
    removeVerifiedTempRoot(allowedRoot, allowedRoot),
    /Refusing to use pytest temp directory/u,
  );
  await assert.rejects(
    removeVerifiedTempRoot(dirname(allowedRoot), allowedRoot),
    /Refusing to use pytest temp directory/u,
  );
});

test("keeps an operation failure primary when cleanup also fails", async () => {
  const primaryError = new Error("pytest failed");
  const cleanupError = new Error("cleanup failed");
  let reportedCleanupError;

  await assert.rejects(
    runWithCleanupPreservingFailure(
      async () => {
        throw primaryError;
      },
      async () => {
        throw cleanupError;
      },
      (error) => {
        reportedCleanupError = error;
      },
    ),
    (error) => error === primaryError,
  );
  assert.equal(reportedCleanupError, cleanupError);
});
