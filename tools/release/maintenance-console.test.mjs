import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { copyFile, mkdtemp, readFile, readdir, rmdir, unlink } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { promisify } from "node:util";
import { fileURLToPath } from "node:url";
import test from "node:test";

const run = promisify(execFile);
const assets = fileURLToPath(new URL("../../assets/maintenance/", import.meta.url));

test("BAT entrypoints preserve helper exit status and use the bilingual closing prompt", async () => {
  for (const [name, operation] of [["update-deps.bat", "update-deps"], ["update.bat", "update-online"], ["repair.bat", "repair-online"]]) {
    const source = await readFile(join(assets, name), "utf8");
    assert.match(source, new RegExp(`-Operation ${operation}`));
    assert.match(source, /set "result=%errorlevel%"\s+pause >nul\s+exit \/b %result%/);
  }
  const source = await readFile(join(assets, "maintenance.ps1"), "utf8");
  assert.match(source, /\[Console\]::OutputEncoding = \[Text.UTF8Encoding\]::new\(\$false\)/);
  assert.match(source, /\[Console\]::OutputEncoding = \$consoleEncoding/);
});

test("Windows PowerShell renders bilingual failures without running a helper", { skip: process.platform !== "win32" }, async () => {
  const root = await mkdtemp(join(tmpdir(), "yc-console-"));
  const script = join(root, "maintenance.ps1");
  const powershell = join(process.env.SystemRoot ?? "C:\\Windows", "System32", "WindowsPowerShell", "v1.0", "powershell.exe");
  try {
    await copyFile(join(assets, "maintenance.ps1"), script);
    for (const operation of ["update-deps", "update-online", "repair-online"]) {
      await assert.rejects(run(powershell, ["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File", script, "-Operation", operation],
        { windowsHide: true, encoding: "utf8", timeout: 15000 }), (error) => {
        assert.equal(error.code, 2);
        assert.ok(error.stdout.includes("\u7ef4\u62a4\u64cd\u4f5c\u5931\u8d25"));
        assert.ok(error.stdout.includes("Maintenance failed."));
        assert.ok(error.stdout.includes("\u6309\u4efb\u610f\u952e"));
        assert.ok(error.stdout.includes("press any key"));
        assert.ok(error.stderr.includes("yichen-release-manifest.json"));
        assert.ok(!error.stdout.includes("\ufffd"));
        if (operation === "repair-online") assert.ok(error.stdout.includes("installer bundle for the exact same build"));
        return true;
      });
    }
    await assert.rejects(run(powershell, ["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File", script, "-Operation", "update-deps", "-ResolveOnly"],
      { windowsHide: true, encoding: "utf8", timeout: 15000 }), (error) => {
      assert.equal(error.code, 2);
      assert.equal(error.stdout, "");
      return true;
    });
    assert.deepEqual(await readdir(root), ["maintenance.ps1"]);
  } finally {
    await unlink(script);
    await rmdir(root);
  }
});
