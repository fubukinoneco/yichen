import sys


RESOURCE_DATABASE_WORKER = "--resource-database-worker-stdio"


def _resource_database_worker() -> int:
    from pathlib import Path
    import stat

    if not getattr(sys, "frozen", False):
        print("resource.database.worker_bundle_required", file=sys.stderr)
        return 2
    try:
        executable = Path(sys.executable).resolve(strict=True)
        ocr_runtime = executable.parent.parent / "ocr-runtime"
        python_runtime = ocr_runtime / "python-runtime"
        for directory in (ocr_runtime, python_runtime):
            info = directory.lstat()
            if not stat.S_ISDIR(info.st_mode) or getattr(info, "st_file_attributes", 0) & 0x400:
                raise ValueError("runtime directory is redirected")
        # Library imports use the ordinary Windows spelling when it still names
        # the same directory as an extended-length local drive path.
        drive = python_runtime.drive
        if sys.platform == "win32" and len(drive) == 6 and drive.startswith("\\\\?\\") and drive.endswith(":"):
            ordinary = Path(str(python_runtime)[4:])
            if not ordinary.samefile(python_runtime):
                raise ValueError("runtime directory changed")
            python_runtime = ordinary
    except (OSError, RuntimeError, ValueError):
        print("resource.database.ocr_runtime_unavailable", file=sys.stderr)
        return 2
    sys.path.insert(0, str(python_runtime))
    from core.resource_database.desktop_worker import main

    return main()


if __name__ == "__main__":
    from multiprocessing import freeze_support

    freeze_support()
    if sys.argv[1:] == [RESOURCE_DATABASE_WORKER]:
        raise SystemExit(_resource_database_worker())

    from core.yichen_llm_workbench.sidecar import main

    raise SystemExit(main())
