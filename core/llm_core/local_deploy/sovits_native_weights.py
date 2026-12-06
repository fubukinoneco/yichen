"""Restricted native checkpoint reads; no conversion or optional host imports."""
from __future__ import annotations

from collections import OrderedDict
import io
from pathlib import Path
import re
import stat
import zipfile

MAX_BYTES = 1024 ** 3


class _NativeHParams:
    """Passive state receiver for one legacy configuration pickle name."""

    __slots__ = ("_state",)

    def __new__(cls, *args, **kwargs):
        if cls is not _NativeHParams or args or kwargs:
            raise RuntimeError("native_weights_rejected")
        value = object.__new__(cls)
        object.__setattr__(value, "_state", None)
        return value

    def __init__(self, *args, **kwargs):
        # The supported pickle form is NEWOBJ/BUILD, never a REDUCE call.
        raise RuntimeError("native_weights_rejected")

    def __setstate__(self, state):
        if (object.__getattribute__(self, "_state") is not None or type(state) is not dict
                or len(state) > 20000 or any(type(key) is not str or len(key) > 256
                                            or key.startswith("__") for key in state)):
            raise RuntimeError("native_weights_rejected")
        object.__setattr__(self, "_state", state)


def safe_torch_version(version):
    if re.fullmatch(r"2\.10\.0(?:\+(?:cpu|cu[0-9]+))?", str(version)) is None:
        raise RuntimeError("runtime_version_mismatch")


def plain_config(value, depth=0, budget=None):
    budget = [0] if budget is None else budget
    budget[0] += 1
    if depth > 24 or budget[0] > 20000:
        raise RuntimeError("native_weights_rejected")
    if value is None or type(value) in {str, int, bool}:
        if isinstance(value, str) and len(value) > 8192:
            raise RuntimeError("native_weights_rejected")
        return value
    if type(value) is float:
        import math
        if not math.isfinite(value):
            raise RuntimeError("native_weights_rejected")
        return value
    if type(value) is _NativeHParams:
        state = object.__getattribute__(value, "_state")
        value = {} if state is None else state
    if type(value) in {dict, OrderedDict}:
        result = {}
        for key, item in value.items():
            if type(key) is not str or len(key) > 256 or key.startswith("__"):
                raise RuntimeError("native_weights_rejected")
            result[key] = plain_config(item, depth + 1, budget)
        return result
    if type(value) in {list, tuple}:
        result = [plain_config(item, depth + 1, budget) for item in value]
        return tuple(result) if type(value) is tuple else result
    raise RuntimeError("native_weights_rejected")


def checkpoint(value, torch, *, paired=True):
    if type(value) not in {dict, OrderedDict}:
        raise RuntimeError("native_weights_rejected")
    weights = value.get("weight") if paired else value
    if type(weights) not in {dict, OrderedDict} or not 1 <= len(weights) <= 30000:
        raise RuntimeError("native_weights_rejected")
    total = 0
    for key, tensor in weights.items():
        if (type(key) is not str or not key or len(key) > 512 or type(tensor) is not torch.Tensor
                or tensor.device.type != "cpu" or tensor.layout != torch.strided or tensor.ndim > 6):
            raise RuntimeError("native_weights_rejected")
        total += tensor.numel() * tensor.element_size()
        if total > MAX_BYTES:
            raise RuntimeError("native_weights_rejected")
    if paired:
        if "config" not in value:
            raise RuntimeError("native_weights_rejected")
        value["config"] = plain_config(value["config"])
        if value.get("lora_rank"):
            raise RuntimeError("native_pair_incompatible")
    return value


def read_weights(torch, path, *, sovits=False, loader=None):
    safe_torch_version(torch.__version__)
    path = Path(path)
    if not 1 <= path.stat().st_size <= MAX_BYTES:
        raise RuntimeError("native_weights_rejected")
    with path.open("rb") as source:
        prefix = source.read(4)
        if prefix not in ({b"PK\x03\x04", b"06\x03\x04"} if sovits else {b"PK\x03\x04"}):
            raise RuntimeError("native_weights_rejected")
        if prefix.startswith(b"06"):
            reader = io.BytesIO(b"PK" + prefix[2:] + source.read())
        else:
            source.seek(0)
            reader = source
        try:
            with zipfile.ZipFile(reader) as archive:
                entries = archive.infolist()
                if not 1 <= len(entries) <= 30000 or sum(row.file_size for row in entries) > MAX_BYTES:
                    raise RuntimeError("native_weights_rejected")
                for row in entries:
                    name = row.filename
                    if (name != row.orig_filename or name.startswith("/") or "\\" in name
                            or ".." in Path(name).parts or ":" in name or row.compress_type != zipfile.ZIP_STORED
                            or name.endswith("constants.pkl") or row.flag_bits & 1
                            or stat.S_ISLNK(row.external_attr >> 16)):
                        raise RuntimeError("native_weights_rejected")
                    if name.endswith("data.pkl") and row.file_size > 8 * 1024 ** 2:
                        raise RuntimeError("native_weights_rejected")
            reader.seek(0)
            torch.serialization.clear_safe_globals()
            try:
                if sovits:
                    with torch.serialization.safe_globals([(_NativeHParams, "utils.HParams")]):
                        return (loader or torch.load)(reader, map_location="cpu", weights_only=True)
                return (loader or torch.load)(reader, map_location="cpu", weights_only=True)
            finally:
                torch.serialization.clear_safe_globals()
        except Exception as error:
            if isinstance(error, RuntimeError) and str(error) in {"native_weights_rejected", "runtime_version_mismatch"}:
                raise
            raise RuntimeError("native_weights_rejected") from error


def validate_pair(gpt, sovits):
    try:
        gc, sc = gpt["config"]["model"], sovits["config"]["model"]
        gw, sw = gpt["weight"], sovits["weight"]
        text = gw["model.ar_text_embedding.word_embeddings.weight"].shape
        audio = gw["model.ar_audio_embedding.word_embeddings.weight"].shape
        symbols = sw["enc_p.text_embedding.weight"].shape
        sv = sw["sv_emb.weight"].shape
        if (len(text) != 2 or text[0] != symbols[0] or len(sv) != 2 or sv[1] != 20480
                or audio[0] != 1025 or gc.get("vocab_size") != 1025
                or text[1] != gc.get("hidden_dim") or audio[1] != gc.get("embedding_dim")):
            raise ValueError()
        if sovits["config"]["data"]["sampling_rate"] != 32000 or sc.get("version", "v2ProPlus") not in {"v2ProPlus", "v2"}:
            raise ValueError()
        bounds = {"hidden_dim": 1024, "embedding_dim": 1024, "head": 16, "n_layer": 32,
                  "phoneme_vocab_size": 4096, "vocab_size": 4096}
        for key, maximum in bounds.items():
            value = gc[key]
            if type(value) is not int or not 1 <= value <= maximum:
                raise ValueError()
        if gc["hidden_dim"] != gc["embedding_dim"] or gc["hidden_dim"] % gc["head"] or gc["EOS"] != 1024:
            raise ValueError()
        for key, maximum in {"inter_channels": 512, "hidden_channels": 512, "filter_channels": 2048,
                             "n_heads": 8, "n_layers": 12, "gin_channels": 1024,
                             "upsample_initial_channel": 1536, "kernel_size": 11}.items():
            if type(sc[key]) is not int or not 1 <= sc[key] <= maximum:
                raise ValueError()
        data = sovits["config"]["data"]
        for key, maximum in {"n_speakers": 4096, "filter_length": 8192,
                             "hop_length": 4096, "win_length": 8192}.items():
            if type(data[key]) is not int or not 1 <= data[key] <= maximum:
                raise ValueError()
        if data["win_length"] > data["filter_length"] or sc["hidden_channels"] % sc["n_heads"]:
            raise ValueError()
        segment = sovits["config"]["train"]["segment_size"]
        if type(segment) is not int or not 1 <= segment <= 65536 or sc["resblock"] not in {"1", "2"}:
            raise ValueError()
        rates, kernels = sc["upsample_rates"], sc["upsample_kernel_sizes"]
        residual, dilations = sc["resblock_kernel_sizes"], sc["resblock_dilation_sizes"]
        def bounded_list(values, maximum, length):
            return (type(values) in {list, tuple} and 1 <= len(values) <= length
                    and all(type(item) is int and 1 <= item <= maximum for item in values))
        if (not bounded_list(rates, 16, 6) or not bounded_list(kernels, 32, 6)
                or len(rates) != len(kernels) or sc["upsample_initial_channel"] // (2 ** len(rates)) < 1
                or not bounded_list(residual, 15, 4) or type(dilations) not in {list, tuple}
                or len(residual) != len(dilations)
                or any(not bounded_list(row, 16, 3) for row in dilations)
                or any(type(value) not in {int, float} or not 0 <= value < 1
                       for value in (gc["dropout"], sc["p_dropout"]))):
            raise ValueError()
        product = 1
        for rate in rates:
            product *= rate
        if product > 1280 or sv[0] != sc["gin_channels"] or gc["phoneme_vocab_size"] != text[0]:
            raise ValueError()
        sovits["config"]["model"]["version"] = "v2ProPlus"
    except (KeyError, TypeError, ValueError, IndexError) as error:
        raise RuntimeError("native_pair_incompatible") from error


def verify_state(expected, supplied, *, training_encoder=False):
    required = {key: tensor for key, tensor in expected.items()
                if not training_encoder or not key.startswith("enc_q.")}
    if set(supplied) - set(expected) or set(required) - set(supplied):
        raise RuntimeError("native_state_incomplete")
    for key, tensor in supplied.items():
        if tuple(tensor.shape) != tuple(expected[key].shape):
            raise RuntimeError("native_state_incomplete")


def verify_sovits_state(expected, supplied):
    verify_state(expected, supplied, training_encoder=True)
