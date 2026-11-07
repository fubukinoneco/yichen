"""Collect the existing MCP SDK runtime without unused optional extensions."""

from PyInstaller.utils.hooks import collect_all, copy_metadata, is_module_or_submodule


MCP_SDK_PACKAGES = ("mcp", "mcp_types", "httpx2", "httpcore2", "truststore")
# Pinned SDK extras that this stdio/HTTP/SSE runtime does not use. Do not
# derive exclusions from whichever dependencies happen to be installed.
UNUSED_OPTIONAL_MODULES = ("mcp.cli", "httpx2._main", "httpx2.websockets")


def is_mcp_runtime_module(name: str) -> bool:
    return not any(is_module_or_submodule(name, module) for module in UNUSED_OPTIONAL_MODULES)


def collect_mcp_sdk() -> tuple[list, list, list[str]]:
    datas, binaries, hiddenimports = [], [], []
    for package in MCP_SDK_PACKAGES:
        package_datas, package_binaries, package_imports = collect_all(
            package,
            filter_submodules=is_mcp_runtime_module,
            on_error="raise",
        )
        datas.extend(package_datas)
        binaries.extend(package_binaries)
        hiddenimports.extend(package_imports)
    datas.extend(copy_metadata("mcp", recursive=True))
    return datas, binaries, hiddenimports
