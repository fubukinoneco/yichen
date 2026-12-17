"""Local converter adapters. Only their output, never an existing profile, is reused."""

from __future__ import annotations

import os
import re
import shutil
import subprocess
import tempfile
import time
import zipfile
from pathlib import Path

from .db_material_common import MaterialError


_OFFICE_PROFILE = """<?xml version="1.0" encoding="UTF-8"?>
<oor:items xmlns:oor="http://openoffice.org/2001/registry">
 <item oor:path="/org.openoffice.Office.Common/Security/Scripting">
  <prop oor:name="MacroSecurityLevel" oor:op="fuse"><value>3</value></prop>
  <prop oor:name="DisableMacrosExecution" oor:op="fuse"><value>true</value></prop>
  <prop oor:name="DisableActiveContent" oor:op="fuse"><value>true</value></prop>
  <prop oor:name="BlockUntrustedRefererLinks" oor:op="fuse"><value>true</value></prop>
 </item>
 <item oor:path="/org.openoffice.Office.Writer/Content/Update">
  <prop oor:name="Link" oor:op="fuse"><value>2</value></prop>
 </item>
</oor:items>
"""


def _program(family: str) -> Path:
    if family == "calibre":
        env_name, name, install = "YICHEN_CALIBRE_CONVERTER", "ebook-convert", "Calibre2/ebook-convert.exe"
        names = {"ebook-convert.exe"} if os.name == "nt" else {name}
    else:
        env_name, name, install = "YICHEN_LIBREOFFICE_CONVERTER", "soffice", "LibreOffice/program/soffice.com"
        names = {"soffice.com", "soffice.exe"} if os.name == "nt" else {name}
    override = os.environ.get(env_name)
    if override:
        explicit = Path(override)
        local = os.name != "nt" or re.fullmatch(r"[A-Za-z]:", explicit.drive)
        if local and explicit.is_absolute() and explicit.name.lower() in names and explicit.is_file():
            return explicit
        raise MaterialError("converter_unavailable", f"{env_name} must name a local {family} executable")
    if os.name == "nt":
        roots = dict.fromkeys(os.environ.get(key) for key in ("ProgramW6432", "ProgramFiles", "ProgramFiles(x86)"))
        for root in (*roots, r"C:\Program Files", r"C:\Program Files (x86)"):
            if not root:
                continue
            candidate = Path(root) / install
            if candidate.is_file():
                return candidate
    else:
        found = shutil.which(name)
        if found and Path(found).is_absolute():
            return Path(found)
    raise MaterialError(
        "converter_unavailable",
        f"{family} is required for this source format; install it locally or bind {env_name} at startup",
    )


def _run(args: list[str], work: Path, family: str, *, check_running=None) -> None:
    env = dict(os.environ)
    env.update(TMP=str(work), TEMP=str(work), TMPDIR=str(work),
               CALIBRE_CONFIG_DIRECTORY=str(work / "calibre-profile"),
               CALIBRE_CACHE_DIRECTORY=str(work / "calibre-cache"))
    if check_running is not None:
        check_running()
    try:
        with tempfile.TemporaryFile(dir=work) as output, subprocess.Popen(
            args, cwd=work, env=env, stdin=subprocess.DEVNULL, stdout=output, stderr=subprocess.STDOUT,
            creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0,
        ) as process:
            try:
                deadline = time.monotonic() + 600
                while True:
                    if check_running is not None:
                        check_running()
                    left = max(0., deadline - time.monotonic())
                    try:
                        status = process.wait(timeout=min(left, .5) if check_running is not None else left)
                        break
                    except subprocess.TimeoutExpired:
                        if time.monotonic() >= deadline:
                            raise
            except BaseException:
                if process.poll() is None:
                    process.kill()
                raise
            if status:
                length = output.seek(0, os.SEEK_END)
                output.seek(max(0, length - 1400))
                message = output.read(1400).decode("utf-8", errors="replace").strip()
                raise MaterialError("conversion_failed", f"{family} conversion failed: {message or status}")
    except subprocess.TimeoutExpired as exc:
        raise MaterialError("converter_timeout", f"{family} did not finish conversion") from exc
    except OSError as exc:
        raise MaterialError("converter_unavailable", f"{family} could not start: {exc}") from exc


def is_docx(source: Path) -> bool:
    try:
        with zipfile.ZipFile(source) as archive:
            return "word/document.xml" in archive.namelist() and "[Content_Types].xml" in archive.namelist()
    except zipfile.BadZipFile:
        return False


def converted_source(source: Path, work: Path, *, check_running=None) -> Path:
    ext = source.suffix.lower()
    if ext in {".wps", ".doc"} and is_docx(source):
        return source
    # RTF is a knowledge-reading input, not a database queue extension.
    if ext not in {".mobi", ".azw3", ".wps", ".doc", ".rtf"}:
        return source

    ebook = ext in {".mobi", ".azw3"}
    target = work / ("book.epub" if ebook else "document.docx")
    if target.is_file():
        return target
    family = "calibre" if ebook else "libreoffice"
    converter = _program(family)
    with tempfile.TemporaryDirectory(prefix="conversion-", dir=work) as scratch:
        temporary = Path(scratch)
        if ebook:
            output = temporary / target.name
            _run([str(converter), str(source), str(output), "--no-default-epub-cover"], temporary, family,
                 check_running=check_running)
            correct_format = output.is_file() and zipfile.is_zipfile(output)
        else:
            profile = temporary / "office-profile"
            (profile / "user").mkdir(parents=True)
            (profile / "user/registrymodifications.xcu").write_text(_OFFICE_PROFILE, encoding="utf-8")
            output = temporary / (source.stem + ".docx")
            _run([str(converter), f"-env:UserInstallation={profile.as_uri()}",
                  "--headless", "--norestore", "--convert-to", "docx", "--outdir", str(temporary),
                  str(source)], temporary, family, check_running=check_running)
            correct_format = output.is_file() and is_docx(output)
        if not correct_format:
            raise MaterialError("conversion_failed", f"{family} did not produce a readable {target.suffix} file")
        if check_running is not None:
            check_running()
        os.replace(output, target)
    return target
