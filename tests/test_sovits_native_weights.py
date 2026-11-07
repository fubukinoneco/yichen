from __future__ import annotations

import io
from contextlib import contextmanager
from types import SimpleNamespace
import zipfile

import pytest

from core.llm_core.local_deploy import sovits_native_weights as weights


def archive(path, *, name="checkpoint/data.pkl", compression=zipfile.ZIP_STORED, header=False):
    stream = io.BytesIO()
    with zipfile.ZipFile(stream, "w", compression=compression) as output:
        output.writestr(name, b"synthetic, never unpickled")
    value = stream.getvalue()
    path.write_bytes(b"06" + value[2:] if header else value)
    return path.read_bytes()


@pytest.mark.parametrize("header", [False, True])
def test_actual_loader_is_always_restricted_and_header_is_memory_only(tmp_path, header):
    path = tmp_path / "SoVITS.pth"
    original = archive(path, header=header)
    calls, cleared, scopes = [], [], []
    def load(source, **kwargs):
        calls.append((source.read(4), kwargs))
        return {"safe": True}
    @contextmanager
    def safe_globals(values):
        scopes.append(values)
        yield
        scopes.append("closed")
    torch = SimpleNamespace(__version__="2.10.0+cpu", load=load,
                            serialization=SimpleNamespace(clear_safe_globals=lambda: cleared.append(True),
                                                          safe_globals=safe_globals))
    assert weights.read_weights(torch, path, sovits=True) == {"safe": True}
    assert calls == [(b"PK\x03\x04", {"map_location": "cpu", "weights_only": True})]
    assert cleared == [True, True]
    assert scopes == [[(weights._NativeHParams, "utils.HParams")], "closed"]
    assert path.read_bytes() == original
    assert list(tmp_path.iterdir()) == [path]
    if header:
        with pytest.raises(RuntimeError, match="native_weights_rejected"):
            weights.read_weights(torch, path)


@pytest.mark.parametrize("name,compression", [
    ("../data.pkl", zipfile.ZIP_STORED),
    ("checkpoint/constants.pkl", zipfile.ZIP_STORED),
    ("checkpoint/data.pkl", zipfile.ZIP_DEFLATED),
])
def test_unsafe_archive_never_reaches_torch_load(tmp_path, name, compression):
    path = tmp_path / "GPT.ckpt"
    archive(path, name=name, compression=compression)
    torch = SimpleNamespace(__version__="2.10.0", load=lambda *a, **kw: pytest.fail("unsafe read"))
    with pytest.raises(RuntimeError, match="native_weights_rejected"):
        weights.read_weights(torch, path)


@pytest.mark.parametrize("version", ["2.5.1+cpu", "2.9.0", "2.10.0.dev1", "2.10.1"])
def test_unreviewed_torch_rejected(version):
    with pytest.raises(RuntimeError, match="runtime_version_mismatch"):
        weights.safe_torch_version(version)


def test_state_must_be_exact_except_training_encoder():
    tensor = SimpleNamespace(shape=(2, 3))
    expected = {"decoder.weight": tensor, "enc_q.weight": tensor}
    weights.verify_sovits_state(expected, {"decoder.weight": tensor})
    for supplied in ({}, {"decoder.weight": tensor, "random.weight": tensor},
                     {"decoder.weight": SimpleNamespace(shape=(3, 2))}):
        with pytest.raises(RuntimeError, match="native_state_incomplete"):
            weights.verify_sovits_state(expected, supplied)
    with pytest.raises(RuntimeError, match="native_state_incomplete"):
        weights.verify_state(expected, {"decoder.weight": tensor})


def test_upstream_unsafe_arguments_cannot_bypass_actual_loader(tmp_path):
    from core.llm_core.local_deploy import sovits_worker as worker
    shared = tmp_path / "common"
    for relative in ("hubert/pytorch_model.bin", "bert/pytorch_model.bin",
                     "sv/pretrained_eres2netv2w24s4ep4.ckpt"):
        target = shared / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(b"synthetic")
    package = {"gpt": str(tmp_path / "GPT.ckpt"), "sovits": str(tmp_path / "SoVITS.pth"),
               "shared_root": str(shared)}
    calls = []
    original = lambda *a, **kw: pytest.fail("only read_weights may call original")
    torch = SimpleNamespace(load=original)
    def read(torch, path, **kwargs):
        assert kwargs["loader"] is original
        calls.append((path, kwargs.get("sovits", False)))
        return {"path": str(path)}
    safe = SimpleNamespace(read_weights=read, checkpoint=lambda value, *a, **kw: value,
                           validate_pair=lambda *a: None)
    _, restricted = worker.install_native_loaders(torch, safe, package)
    assert torch.load(package["gpt"], weights_only=False)["path"] == package["gpt"]
    assert len(calls) == 2
    torch.load(shared / "hubert/pytorch_model.bin", weights_only=False, map_location="cuda")
    assert len(calls) == 3
    with pytest.raises(RuntimeError, match="native_weights_rejected"):
        torch.load(tmp_path / "unknown.ckpt", weights_only=False)
    with pytest.raises(RuntimeError, match="native_weights_rejected"):
        torch.load(io.BytesIO(b"untrusted"), weights_only=False)
    restricted.release_pair()
    with pytest.raises(RuntimeError, match="native_weights_rejected"):
        torch.load(package["gpt"], weights_only=False)
