import importlib.util
import io
import json
from pathlib import Path
import tarfile

import pytest

REPO = Path(__file__).resolve().parents[2]
SCRIPT = REPO / "tools/windows-command-sandbox/codex-mxc/collect_dependency_notice_review.py"
SPEC = importlib.util.spec_from_file_location("codex_dependency_notice_review", SCRIPT)
audit = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(audit)


MANIFEST = b'[package]\nname="bound"\nversion="1.0.0"\nlicense="MIT OR Apache-2.0"\n'


def registry(name):
    return dict(name=name, version="1.0.0", source=audit.CRATE_INDEX, checksum="a" * 64)


def crate(*entries):
    result = io.BytesIO()
    with tarfile.open(fileobj=result, mode="w:gz") as stream:
        for path, data in [("Cargo.toml", MANIFEST), *entries]:
            info = tarfile.TarInfo(f"bound-1.0.0/{path}")
            if data is None:
                info.type, info.linkname = tarfile.SYMTYPE, "../unrelated"
                stream.addfile(info)
            else:
                info.size = len(data)
                stream.addfile(info, io.BytesIO(data))
    return result.getvalue()


def record(raw):
    return {"name": "bound", "version": "1.0.0", "archive": "bound-1.0.0.crate", "archive_sha256": audit.sha(raw)}


def test_registry_selects_only_observed_and_explicitly_separate_candidates():
    packages = [registry(name) for name in ("observed", "candidate", "unrelated")]
    selected = audit.registry_rows(packages, {"observed-1.0.0"}, {"candidate-1.0.0": "native_review_candidate"})
    assert [(row["name"], row["selection"]) for row in selected] == [
        ("candidate", "native_review_candidate"), ("observed", "exe_registry_marker")]
    with pytest.raises(ValueError, match="registry_marker_missing_from_exact_lock"):
        audit.registry_rows(packages, {"observed-1.0.1"}, {})
    with pytest.raises(ValueError, match="invalid_registry_lock_identity"):
        audit.registry_rows([*packages, packages[0]], {"observed-1.0.0"}, {})


def test_byte_bound_archive_keeps_distinct_native_notices_and_license_alternatives():
    expected = {"LICENSE-MIT": b"first attribution\r\n", "native/NOTICE": b"second attribution\n",
                "native/licenses/widget.txt": b"third attribution\n"}
    raw = crate(*expected.items(), ("src/lib.rs", b"not a notice"))
    metadata, texts = audit.crate_notices(raw, record(raw))
    assert texts == expected
    assert metadata["declared_license"] == "MIT OR Apache-2.0"
    with pytest.raises(ValueError, match="crate_digest_mismatch"):
        audit.crate_notices(raw[:-1] + bytes([raw[-1] ^ 1]), record(raw))


@pytest.mark.parametrize(("files", "reason"), [
    ([("../LICENSE", b"outside")], "unsafe_crate_member_name"),
    ([("NOTICE", None)], "unsafe_crate_inventory"),
    ([("LICENSE", b"first"), ("LICENSE", b"other")], "unsafe_crate_inventory"),
])
def test_bound_archive_still_refuses_ambiguous_and_unsafe_members(files, reason):
    raw = crate(*files)
    with pytest.raises(ValueError, match=reason):
        audit.crate_notices(raw, record(raw))


def test_manifest_license_alone_does_not_fabricate_a_notice():
    raw = crate(("src/lib.rs", b"placeholder"))
    metadata, texts = audit.crate_notices(raw, record(raw))
    assert metadata["declared_license"] == "MIT OR Apache-2.0"
    assert texts == {}


def test_git_checkout_match_uses_repo_and_full_lock_commit():
    commit = "0" * 40
    packages = [dict(name="widget", version="1.0.0", source=f"git+https://github.com/owner/pkg?rev={commit}#{commit}")]
    rows = audit.git_rows(packages, {("pkg-1234567890abcdef", "0" * 7)})
    assert len(rows) == 1 and rows[0]["commit"] == commit
    with pytest.raises(ValueError, match="git_marker_not_uniquely_bound"):
        audit.git_rows(packages, {("different-1234567890abcdef", "0" * 7)})


def test_git_blob_identity_not_url_or_size_alone(monkeypatch):
    original = b"upstream notice\n"
    tree = {"truncated": False, "tree": [
        {"path": "NOTICE", "mode": "100644", "type": "blob", "size": len(original), "sha": audit.git_blob(original)}]}
    url = {"repository": "owner/pkg", "commit": "a" * 40}
    monkeypatch.setattr(audit, "fetch", lambda source, limit: json.dumps(tree).encode() if "api.github.com" in source else original)
    details, texts = audit.git_notices(url)
    assert texts == {"NOTICE": original} and details["git_blobs"]["NOTICE"] == audit.git_blob(original)
    audit.git_text.cache_clear()
    monkeypatch.setattr(audit, "fetch", lambda source, limit: json.dumps(tree).encode() if "api.github.com" in source else b"changed notice!\n")
    with pytest.raises(ValueError, match="git_notice_blob_mismatch"):
        audit.git_notices(url)


def test_supplement_uses_exact_lock_not_an_index_supplied_download_link():
    program = {"sha256": "b" * 64}
    packages = [registry("observed"), registry("existing")]
    exact = audit.registry_rows(packages, {"observed-1.0.0", "existing-1.0.0"}, {})
    existing, observed = exact
    index = {"kind": "exact_app_server_notice_review_inputs", "codex_commit": audit.COMMIT,
             "executable": program, "redistribution_admitted": False,
             "components": [{**existing, "notice_status": "candidates_recovered"},
                            {**observed, "notice_status": "no_candidate_text_in_source"}]}
    assert audit.supplement_rows(index, packages, {"program_files": [program]}) == [observed]
    with pytest.raises(ValueError, match="requested_crate_not_missing_from_base_review"):
        audit.supplement_rows(index, packages, {"program_files": [program]}, ["existing-1.0.0"])
    index["components"][1]["url"] = "https://static.crates.io/crates/wrong/wrong-1.0.0.crate"
    with pytest.raises(ValueError, match="base_review_archive_disagrees_with_exact_lock"):
        audit.supplement_rows(index, packages, {"program_files": [program]})


def test_crate_tree_needs_exact_package_manifest_and_keeps_only_relevant_candidates(monkeypatch):
    record = {"repository": "https://github.com/facebook/starlark-rust/tree/main/replaced-branch-path"}
    commit = "b" * 40
    vcs = {"git": {"sha1": commit}, "path_in_vcs": "workspace/target"}
    provenance = {".cargo_vcs_info.json": json.dumps(vcs).encode(), "Cargo.toml.orig": MANIFEST}
    contents = {"workspace/target/Cargo.toml": MANIFEST, "LICENSE": b"root license\n",
                "workspace/NOTICE": b"workspace notice\n", "workspace/target/LICENSE": b"package license\n",
                "workspace/other/COPYING": b"unrelated subpackage\n"}
    tree = [{"path": path, "type": "blob", "mode": "100644", "sha": audit.git_blob(raw), "size": len(raw)}
            for path, raw in contents.items()]

    def read(url, _):
        assert url.startswith(f"https://raw.githubusercontent.com/meta/starlark-rust/{commit}/")
        return contents[url.split(f"/{commit}/", 1)[1]]

    monkeypatch.setattr(audit, "git_tree", lambda repo, actual: ("c" * 40, tree) if (repo, actual) == ("meta/starlark-rust", commit) else None)
    monkeypatch.setattr(audit, "fetch", read)
    metadata, texts = audit.crate_tree_notices(record, provenance)
    assert metadata["source_commit"] == commit and metadata["original_manifest_git_blob"] == audit.git_blob(MANIFEST)
    assert list(texts) == ["LICENSE", "workspace/NOTICE", "workspace/target/LICENSE"]
    with pytest.raises(ValueError, match="crate_release_commit_not_recorded"):
        audit.crate_tree_notices(record, {"Cargo.toml.orig": MANIFEST})
    with pytest.raises(ValueError, match="crate_original_manifest_not_at_claimed_revision"):
        audit.crate_tree_notices(record, {**provenance, "Cargo.toml.orig": MANIFEST.replace(b"bound", b"other")})
    vcs["git"]["dirty"] = True
    with pytest.raises(ValueError, match="crate_source_revision_not_bound"):
        audit.crate_tree_notices(record, {**provenance, ".cargo_vcs_info.json": json.dumps(vcs).encode()})
