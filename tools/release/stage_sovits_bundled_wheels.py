"""Stage only the reviewed compatibility wheels and their original notices."""
from __future__ import annotations

import argparse
import hashlib
from io import BytesIO
from pathlib import Path
import stat
from zipfile import BadZipFile, ZipFile

from prepare_sovits_managed_lock import BUNDLED_WHEEL_PINS, read_record, require
from prepare_sovits_source_wheels import SOURCES, plain_path, verified_input, wheel_identity


WHEELHOUSE = "sovits-wheels"
NOTICES = "sovits-wheel-notices"
MAINTENANCE = "runtime/maintenance/"
NOTICE_PINS = {
    **{name: {"LICENSE": (SOURCES[name]["notice"]["size_bytes"], SOURCES[name]["notice"]["sha256"])}
       for name in ("jieba-fast", "jieba")},
    "g2p-en": {
        "LICENSE": (11_357, "b40930bbcf80744c86c46a12bc9da056641d722716c378f5659b9e555ef833e1"),
        "NOTICE.yichen": (758, "28579e25aa91d91f4ccf7431e464cdb8db80173ebcc7c88a931877b60f22eb53"),
    },
}
CUDA_DLL_PREFIXES = ("c10_cuda", "caffe2_nvrtc", "cublas", "cudart", "cudnn", "cufft", "cupti", "curand", "cusolver",
                     "cusparse", "nvjitlink", "nvrtc", "nvtoolsext", "nvperf_host", "torch_cuda")


def locked_bundles(lock):
    require(lock["schema_version"] == 1 and lock["platform"] == "windows-x86_64", "invalid maintenance dependency lock")
    expected = {wheel_identity(name)[0]: name for name in BUNDLED_WHEEL_PINS}
    families = lock["families"]
    require(len(families) == 2 and {family["family"] for family in families} == {"cpu", "shared-gpu"},
            "invalid maintenance dependency families")
    bundles, vendor = {}, set()
    for family in families:
        admitted = family["admission"] == "admitted"
        require(admitted or (family["admission"] == "blocked" and not family["wheels"] and family["python"] is None),
                "invalid maintenance dependency admission")
        if admitted:
            vendor.add(family["python"]["archive"]["name"].casefold())
        for wheel in family["wheels"]:
            artifact = wheel["artifact"]
            filename = artifact["name"]
            if set(artifact) == {"name", "size_bytes", "sha256", "url"} and filename not in expected:
                vendor.add(filename.casefold())
                continue
            distribution = expected.get(filename)
            require(set(artifact) == {"name", "size_bytes", "sha256", "bundled"} and artifact["bundled"] is True
                    and family["family"] == "shared-gpu" and admitted and distribution is not None and filename not in bundles
                    and wheel["distribution"] == distribution and wheel["version"] == SOURCES[distribution]["version"]
                    and (artifact["size_bytes"], artifact["sha256"]) == BUNDLED_WHEEL_PINS[distribution],
                    "only the exact reviewed compatibility wheels may be bundled; private release assets are unsupported")
            bundles[filename] = distribution
        if family["family"] == "shared-gpu" and admitted:
            require(bundles.keys() == expected.keys(), "the admitted SoVITS lock must declare all three bundled wheels")
    return bundles, vendor


def stage(lock_path, maintenance_root, wheelhouse):
    bundles, _ = locked_bundles(read_record(lock_path)[0])
    maintenance_root = plain_path(maintenance_root)
    require(maintenance_root.is_dir(), "stage the native maintenance helper first")
    require(not any(plain_path(maintenance_root / name).exists() for name in (WHEELHOUSE, NOTICES)),
            "refusing to overwrite existing SoVITS dependency payload")
    if not bundles:
        require(wheelhouse is None, "a blocked SoVITS lock does not accept a wheelhouse")
        return
    require(wheelhouse is not None, "the admitted SoVITS lock requires an explicit -SoVitsPublisherWheelhouse")
    wheelhouse = plain_path(wheelhouse)
    require(wheelhouse.is_dir() and not wheelhouse.is_relative_to(maintenance_root.parent.parent),
            "the SoVITS publisher wheelhouse must be an external directory")
    require({path.name for path in wheelhouse.iterdir()} == bundles.keys(),
            "the publisher wheelhouse must contain exactly the three reviewed files")

    payload = {}
    for filename, distribution in bundles.items():
        source = plain_path(wheelhouse / filename)
        info = source.lstat()
        require(stat.S_ISREG(info.st_mode) and info.st_nlink == 1, "a bundled wheel must be an ordinary unlinked file")
        size, digest = BUNDLED_WHEEL_PINS[distribution]
        data = verified_input(source, {"name": filename, "size_bytes": size, "sha256": digest})
        payload[maintenance_root / WHEELHOUSE / filename] = data
        with ZipFile(BytesIO(data)) as wheel:
            _, dist_info = wheel_identity(distribution)
            for name, (notice_size, notice_sha) in NOTICE_PINS[distribution].items():
                member = wheel.getinfo(f"{dist_info}/licenses/{name}")
                require(member.file_size == notice_size, f"bundled notice length mismatch: {distribution}/{name}")
                notice = wheel.read(member)
                require(hashlib.sha256(notice).hexdigest() == notice_sha, f"bundled notice mismatch: {distribution}/{name}")
                payload[maintenance_root / NOTICES / distribution / name] = notice

    # Preflight every input before creating the first payload member.
    for path, data in payload.items():
        path.parent.mkdir(parents=True, exist_ok=True)
        with path.open("xb") as stream:
            stream.write(data)


def verify_manifest(lock_path, manifest_path):
    lock, digest = read_record(lock_path)
    bundles, vendor = locked_bundles(lock)
    manifest, _ = read_record(manifest_path, 32 * 1024 * 1024)
    require(manifest["schema_version"] == 2, "SoVITS dependency payload requires a sealed program manifest")
    expected = {f"{MAINTENANCE}{WHEELHOUSE}/{filename}": BUNDLED_WHEEL_PINS[distribution]
                for filename, distribution in bundles.items()}
    for distribution in bundles.values():
        expected.update({f"{MAINTENANCE}{NOTICES}/{distribution}/{name}": pin
                         for name, pin in NOTICE_PINS[distribution].items()})
    expected[f"{MAINTENANCE}dependencies.json"] = (lock_path.stat().st_size, digest)
    bundled_filenames = {name.casefold() for name in bundles}
    found = set()
    for row in manifest["program_files"]:
        path = row["path"]
        normalized = path.casefold()
        if normalized.startswith((f"{MAINTENANCE}{WHEELHOUSE}/", f"{MAINTENANCE}{NOTICES}/")) or normalized == f"{MAINTENANCE}dependencies.json":
            require(path not in found and expected.get(path) == (row["size_bytes"], row["sha256"]),
                    f"unexpected or mismatched sealed SoVITS dependency payload member: {path}")
            found.add(path)
        filename = normalized.rsplit("/", 1)[-1]
        if bundles:
            require(filename not in bundled_filenames or path in expected, f"bundled wheel is outside its sealed wheelhouse: {path}")
            require(filename not in vendor and not (filename.endswith(".dll") and filename.startswith(CUDA_DLL_PREFIXES)),
                    f"vendor-download-only runtime found in program payload: {path}")
    require(found == expected.keys(), "missing sealed SoVITS wheel, notice or dependency lock")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--lock", type=Path, required=True)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--maintenance-root", type=Path)
    mode.add_argument("--manifest", type=Path)
    parser.add_argument("--wheelhouse", type=Path)
    args = parser.parse_args()
    try:
        if args.manifest is not None:
            require(args.wheelhouse is None, "manifest verification must not access the publisher wheelhouse")
            verify_manifest(args.lock, args.manifest)
        else:
            stage(args.lock, args.maintenance_root, args.wheelhouse)
    except (OSError, ValueError, BadZipFile, KeyError, TypeError, AttributeError) as error:
        parser.exit(2, f"SoVITS wheel payload rejected: {error}\n")


if __name__ == "__main__":
    main()
