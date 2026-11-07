import assert from "node:assert/strict";
import { lstat, mkdir, mkdtemp, readFile, readdir, rm, writeFile } from "node:fs/promises";
import { basename, dirname, join, resolve } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

import { observeScopedCold, pathKey } from "./native-session.mjs";
import { MAINLINE_CURRENT_CANDIDATE_PROFILE, MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A01,
  MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A02,
  currentCandidateColdRoots } from "./mainline-current-candidate-profile.mjs";

const fixtureParent = fileURLToPath(new URL("../../.validation/cold-observer-fixture-20261030-a01/", import.meta.url));

async function treeSnapshot(root) {
  const result = [];
  async function visit(directory, prefix = "") {
    for (const name of (await readdir(directory)).sort()) {
      const path = join(directory, name);
      const relative = prefix ? `${prefix}/${name}` : name;
      const info = await lstat(path);
      assert.equal(info.isSymbolicLink(), false, "Fixtures must not contain aliases");
      if (info.isDirectory()) {
        result.push({ path: relative, type: "directory" });
        await visit(path, relative);
      } else {
        assert.equal(info.isFile(), true);
        result.push({ path: relative, type: "file", bytes: (await readFile(path)).toString("hex") });
      }
    }
  }
  await visit(root);
  return result;
}

async function fixture(t, { postgres = "directory", cluster = "directory", system = true } = {}) {
  await mkdir(fixtureParent, { recursive: true });
  const root = await mkdtemp(join(fixtureParent, "run-"));
  t.after(async () => {
    // Only this invocation's exact random child is eligible for recursive removal.
    assert.equal(resolve(dirname(root)), resolve(fixtureParent));
    assert.match(basename(root), /^run-[A-Za-z0-9]+$/u);
    const info = await lstat(root);
    assert.ok(info.isDirectory() && !info.isSymbolicLink());
    await rm(root, { recursive: true });
  });
  const installation = join(root, "installation");
  const data = join(root, "data");
  const oldWebview = join(root, "old-webview");
  for (const path of [installation, data, oldWebview]) await mkdir(path);
  if (system) {
    await mkdir(join(data, "system"));
    await writeFile(join(data, "system", "data-root-writer.lock"), "fixture-writer-metadata", { flag: "wx" });
  }
  if (postgres === "file") {
    await writeFile(join(data, "postgres"), "not-a-directory", { flag: "wx" });
  } else if (postgres === "directory") {
    await mkdir(join(data, "postgres"));
    if (cluster === "file") await writeFile(join(data, "postgres", "cluster"), "not-a-directory", { flag: "wx" });
    else if (cluster === "directory") await mkdir(join(data, "postgres", "cluster"));
  }
  const before = await treeSnapshot(root);
  return {
    options: { installation, data, oldWebview },
    unchanged: async () => assert.deepEqual(await treeSnapshot(root), before, "Read-only observation must not change fixture paths or bytes"),
  };
}

async function assertObserved(f, absent, allowUninitializedPostgres) {
  const result = await observeScopedCold({ ...f.options, ...(allowUninitializedPostgres === undefined ? {} : { allowUninitializedPostgres }) });
  assert.deepEqual(result.absent_uninitialized_postgres_directories, absent);
  assert.equal(pathKey(result.data_root), pathKey(f.options.data));
  assert.equal(pathKey(result.installation_root), pathKey(f.options.installation));
  assert.deepEqual(result.writer_lock, { exists: true, exclusive_read_open: true, bytes_read: 0 });
  assert.equal(result.postmaster_pid_exists, false);
  await f.unchanged();
}

const windows = { skip: process.platform !== "win32" };

test("neither exact reviewed Host profile can request an uninitialized-cluster observation", async () => {
  for (const p of [MAINLINE_CURRENT_CANDIDATE_PROFILE, MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A01,
    MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A02]) {
    await assert.rejects(observeScopedCold({ installation: p.host_program_root,
      data: resolve(p.source_session_root, "host-data"), oldWebview: resolve(p.preauth_control_root, "host-webview"),
      extraOwnedWebviews: [...currentCandidateColdRoots(p.kind)], ownedWebviewProfile: p.kind,
      allowUninitializedPostgres: true }), /initialized original cluster/);
  }
});

test("default cold observer accepts ordinary initialized directories", windows, async (t) => {
  await assertObserved(await fixture(t), []);
});

test("default cold observer rejects an absent cluster", windows, async (t) => {
  const f = await fixture(t, { cluster: "absent" });
  await assert.rejects(observeScopedCold(f.options), (error) => {
    assert.equal(typeof error.code, "number");
    assert.notEqual(error.code, 0);
    assert.match(error.stderr, /cluster/u);
    return true;
  });
  await f.unchanged();
});

test("explicit uninitialized flag reports an absent cluster without creating it", windows, async (t) => {
  await assertObserved(await fixture(t, { cluster: "absent" }), ["postgres/cluster"], true);
});

test("explicit uninitialized flag reports both absent postgres directories without creating them", windows, async (t) => {
  await assertObserved(await fixture(t, { postgres: "absent" }), ["postgres", "postgres/cluster"], true);
});

for (const target of ["postgres", "cluster"]) {
  test(`explicit uninitialized flag still rejects a file at ${target}`, windows, async (t) => {
    const f = await fixture(t, { [target]: "file" });
    await assert.rejects(observeScopedCold({ ...f.options, allowUninitializedPostgres: true }), (error) => {
      assert.match(error.stderr, /test\.readonly_scope_directory_alias_or_type_invalid/u);
      return true;
    });
    await f.unchanged();
  });
}

test("explicit uninitialized flag does not permit an absent system directory", windows, async (t) => {
  const f = await fixture(t, { system: false, postgres: "absent" });
  await assert.rejects(observeScopedCold({ ...f.options, allowUninitializedPostgres: true }), (error) => {
    assert.equal(typeof error.code, "number");
    assert.notEqual(error.code, 0);
    assert.match(error.stderr, /system/u);
    return true;
  });
  await f.unchanged();
});
