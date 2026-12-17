"""Bind and collect the same mandatory note inputs for both Windows workers."""
import hashlib
from importlib.metadata import distribution
import os
from pathlib import Path, PurePosixPath
import stat


SAMSUNG = PurePosixPath("third_party/note-conversion/samsung")
INKIMAGE = PurePosixPath("core/shared/note_conversion/inkimage")
VENDOR = INKIMAGE / "vendor"

# The cv2 hook discovers this source subpackage even without its Haar XMLs.
# Note rectification uses cv2 operators, not the classifier data helper.
NOTE_RUNTIME_EXCLUDES = ("cv2.data",)

# These unused legacy Type 1 files are excluded from the bundle, not the dependency.
_REPORTLAB_UNUSED_TYPE1_FONTS = {
    "_a______.pfb", "_ab_____.pfb", "_abi____.pfb", "_ai_____.pfb",
    "_er_____.pfb", "_eb_____.pfb", "_ei_____.pfb", "_ebi____.pfb",
    "com_____.pfb", "cob_____.pfb", "coo_____.pfb", "cobo____.pfb",
    "sy______.pfb", "zd______.pfb", "zx______.pfb", "zy______.pfb",
}

# These are the reviewed copies, not an instruction to accept another upstream revision.
SAMSUNG_PINS = {
    "sdocx-cli-x86_64-windows.exe": "71ae03512e33696529f7ced96ca72bf4ef8837a93593797c32bf52ecaf4d7af6",
    "sdocx-cli-1.0.1-source.zip": "0445861f257cad676a09184e66add1f7978b33d362a96142ca92db29f76d797e",
    "LICENSE": "3972dc9744f6499f0f9b2dbf76696f2ae7ad8af9b23dde66d6af86c9dfb36986",
}
NOTICE_PINS = {
    "Huawei-Notes-Exporter-LICENSE": "aa32d8d769dabb9af9875143b31e969e408bc8167701e21b178b2b0a9add0e6e",
    "Inkterop-LICENSE": "ff4e4ce398ff955624a273af05f84a04b7881cce60b12cdffc4c84caeb2c854a",
    "Inkterop-NOTICE": "f3d7394a76d5f00c9640bca2d2879fa303e39238c738be80221a95444e5345fa",
}
_EMPTY = hashlib.sha256(b"").hexdigest()
PYTHON_PINS = {
    "__init__.py": "c855d6670b4781aefd656f4ef22faf31498a0e9f3f83e131896e68641a67e127",
    "huawei_notes_exporter/__init__.py": _EMPTY,
    "huawei_notes_exporter/archive.py": "0677f54e13ba952c5d8b89b068b6d7937215978b5fcfa294cceb1b0665020016",
    "huawei_notes_exporter/errors.py": "9a22cd72ca84cb498d6bcdfb2ebb257692f1882705344aaa4c3bdde27836e23e",
    "huawei_notes_exporter/models.py": "87901a6fa7bfdc5366fd16c5bc8bb3cca903abf3e53ebe1d4ef318774dae458b",
    "huawei_notes_exporter/pencil.py": "ae373186b9e752a16dde19f23a0c8ec02ec05fc0bf4e70e8aba62b57031b1c16",
    "huawei_notes_exporter/render.py": "83e633c7bb282bdc4cd13525e720044bbe09ebde11ba86dcf5f6e606b2df777c",
    "inkterop/__init__.py": _EMPTY,
    "inkterop/formats/__init__.py": _EMPTY,
    "inkterop/formats/isf.py": "035ab5e4fa955e56d185aa935e487adac3c80e3ff32f74621c140b56d44e047f",
    "inkterop/formats/onenote/__init__.py": _EMPTY,
    "inkterop/formats/onenote/onestore.py": "ba8b19b4a1777bfaf5dcda6fd45091c1d389ab43b6f6eb1be93604a7ee6c91e3",
    "inkterop/formats/onenote/reader.py": "8c70c6f331dab78712422267eaff9bb74d92672e3a01053ff8665ea489c32fa6",
    "inkterop/ir/__init__.py": "2ac9ef2284f35407e95fff5e194b1693ac6c9c72ceb4fff78e5884845a732243",
    "inkterop/ir/channels.py": "7ff98a6125d5474f1388d447f30c732fdd9d945a3e41403b591472a8feb597e0",
    "inkterop/ir/model.py": "766f52c608c341e5bf3ab50c6adc4547e2cf3761b9c4ad06b265dbd979415382",
    "inkterop/ir/style.py": "9deb4fec6b0302c8989caaf8972ee9104a8ee8202a2014e1bcd963f09f33b90b",
    "inkterop/ir/tools.py": "91a0b0a10334539505aa77d0181876dc9293bbbbc1c28d216318abb4c5b34c66",
    "inkterop/render/__init__.py": _EMPTY,
    "inkterop/render/svg.py": "b0196f7c8e261f8d6620d83ce343a95713dd6c35d6f425a05caf4cd8ed0bc840",
}
NOTE_CONVERSION_PINS = {
    **{SAMSUNG / name: digest for name, digest in SAMSUNG_PINS.items()},
    **{INKIMAGE / "licenses" / name: digest for name, digest in NOTICE_PINS.items()},
    **{VENDOR / name: digest for name, digest in PYTHON_PINS.items()},
}


def _identity(info):
    return (info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns, info.st_nlink)


def collect_fixed_note_inputs(project_root):
    data, modules = [], []
    for relative, expected in NOTE_CONVERSION_PINS.items():
        for parent in reversed(relative.parents[:-1]):
            info = (project_root / parent).lstat()
            if not stat.S_ISDIR(info.st_mode) or getattr(info, "st_file_attributes", 0) & 0x400:
                raise ValueError(f"Fixed note input parent must be an ordinary directory: {parent}")
        source = project_root / relative
        before = source.lstat()
        if (not stat.S_ISREG(before.st_mode) or before.st_nlink != 1
                or getattr(before, "st_file_attributes", 0) & 0x400 or before.st_size > 16 * 1024**2):
            raise ValueError(f"Fixed note input must be an ordinary bounded file: {relative}")
        with source.open("rb") as stream:
            if _identity(os.fstat(stream.fileno())) != _identity(before):
                raise ValueError(f"Fixed note input changed during read: {relative}")
            content = stream.read(before.st_size + 1)
        if len(content) != before.st_size or _identity(source.lstat()) != _identity(before):
            raise ValueError(f"Fixed note input changed during read: {relative}")
        if hashlib.sha256(content).hexdigest() != expected:
            raise ValueError(f"Fixed note input digest mismatch: {relative}")
        if relative.is_relative_to(VENDOR):
            module = relative.parent if relative.name == "__init__.py" else relative.with_suffix("")
            modules.append(".".join(module.parts))
        else:
            destination = "note-conversion/samsung" if relative.parent == SAMSUNG else relative.parent.as_posix()
            data.append((str(source), destination))
    return data, modules


def collect_note_runtime(project_root):
    from PyInstaller.utils.hooks import collect_all, collect_submodules, copy_metadata

    data, imports = collect_fixed_note_inputs(Path(project_root))
    # ReportLab pulls in the compiled normalizer. Its MIT text is in dist-info.
    data.extend(copy_metadata("charset-normalizer"))
    vendor_package = ".".join(VENDOR.parts)
    imports.extend(collect_submodules("core.shared.note_conversion", filter=lambda name: not (
        name == vendor_package or name.startswith(vendor_package + ".")
    )))
    binaries = []
    for module, distribution_name in (
        ("cv2", "opencv-python-headless"), ("pymupdf", "PyMuPDF"),
        ("reportlab", "reportlab"), ("resvg_py", "resvg-py"),
        ("vtracer", "vtracer"), ("pillow_heif", "pillow-heif"),
    ):
        dist = distribution(distribution_name)  # Build fails here, not on a user's first import.
        data.extend(copy_metadata(distribution_name))
        imports.append(module)
        # Some repaired Windows wheels put runtime DLLs beside the top-level extension.
        for entry in dist.files or ():
            if entry.suffix.lower() == ".dll" and ".." not in entry.parts:
                binaries.append((str(dist.locate_file(entry)), str(entry.parent)))
        if module != "cv2":  # PyInstaller's cv2 hook handles the extension bootstrap.
            ds, bs, hs = collect_all(module, include_py_files=False)
            if module == "reportlab":
                ds = [
                    (source, destination) for source, destination in ds
                    if not (Path(destination).parts == ("reportlab", "fonts")
                            and Path(source).name in _REPORTLAB_UNUSED_TYPE1_FONTS)
                ]
            data.extend(ds)
            binaries.extend(bs)
            imports.extend(hs)
    return data, binaries, imports
