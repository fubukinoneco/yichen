"""Opt-in real-Torch security tests; run directly with the reviewed runtime."""
from __future__ import annotations

import builtins
from collections import OrderedDict
from contextlib import contextmanager
import importlib.util
import io
import os
from pathlib import Path
import sys
import tempfile
from types import ModuleType
import unittest
from unittest.mock import patch
import zipfile


ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("security_weights", ROOT / "core/llm_core/local_deploy/sovits_native_weights.py")
weights = importlib.util.module_from_spec(spec)
spec.loader.exec_module(weights)


def deny_network(event, args):
    if event in {"socket.connect", "socket.getaddrinfo"}:
        raise RuntimeError("audit_network_disabled")




def hparams_type(name="HParams", **methods):
    return type(name, (), {"__module__": "utils", **methods})


def hparams(cls, **values):
    result = cls()
    result.__dict__.update(values)
    return result


@contextmanager
def fixture_module(cls):
    before = sys.modules.get("utils")
    module = ModuleType("utils")
    setattr(module, cls.__name__, cls)
    sys.modules["utils"] = module
    try:
        yield
    finally:
        if before is None:
            sys.modules.pop("utils", None)
        else:
            sys.modules["utils"] = before


class SafeHParamsTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        if __name__ != "__main__" and os.environ.get("YICHEN_SOVITS_WEIGHT_SECURITY_ACTUAL") != "1":
            raise unittest.SkipTest("explicit reviewed Torch runtime required")
        global torch
        import torch
        weights.safe_torch_version(torch.__version__)
        torch.set_num_threads(4)

    def setUp(self):
        self.directory = tempfile.TemporaryDirectory(prefix="sovits-weights-")
        self.root = Path(self.directory.name)
        torch.serialization.clear_safe_globals()

    def tearDown(self):
        torch.serialization.clear_safe_globals()
        self.directory.cleanup()

    def saved(self, config, cls=None, *, header=False, value=None):
        payload = {"weight": OrderedDict({"example.weight": torch.zeros(2, 3)}), "config": config}
        if value is not None:
            payload = value
        stream = io.BytesIO()
        if cls is None:
            torch.save(payload, stream)
        else:
            with fixture_module(cls):
                torch.save(payload, stream)
        content = stream.getvalue()
        path = self.root / "checkpoint.pth"
        path.write_bytes(b"06" + content[2:] if header else content)
        return path

    def loaded(self, path):
        value = weights.read_weights(torch, path, sovits=True)
        return weights.checkpoint(value, torch)

    def test_nested_config_and_both_headers_round_trip_without_import_or_mutation(self):
        cls = hparams_type()
        config = hparams(cls, model=hparams(cls, version="v2ProPlus", widths=(2, 3)),
                         data={"finite": 0.5, "flags": [True, None]}, empty=hparams(cls))
        expected = {"model": {"version": "v2ProPlus", "widths": (2, 3)},
                    "data": {"finite": 0.5, "flags": [True, None]}, "empty": {}}
        original_import = builtins.__import__
        def restricted_import(name, *args, **kwargs):
            if name in {"utils", "GPT_SoVITS.utils"}:
                self.fail("checkpoint module must never be imported")
            return original_import(name, *args, **kwargs)
        for header in (False, True):
            with self.subTest(header=header):
                path = self.saved(config, cls, header=header)
                original = path.read_bytes()
                with patch.object(builtins, "__import__", restricted_import):
                    actual = self.loaded(path)
                self.assertEqual(actual["config"], expected)
                self.assertIs(type(actual["config"]), dict)
                self.assertIs(type(actual["config"]["model"]), dict)
                self.assertEqual(path.read_bytes(), original)
                self.assertEqual(torch.serialization.get_safe_globals(), [])

    def test_plain_configs_keep_existing_supported_values(self):
        config = OrderedDict({"items": [1, None, True, "text", 0.5], "tuple": (1, 2)})
        result = self.loaded(self.saved(config))
        self.assertEqual(result["config"], config)
        self.assertIs(type(result["config"]["tuple"]), tuple)

    def test_compatibility_alias_is_not_allowed_for_gpt_or_shared_weights(self):
        cls = hparams_type()
        path = self.saved(hparams(cls, model={"x": 1}), cls)
        with self.assertRaisesRegex(RuntimeError, "native_weights_rejected"):
            weights.read_weights(torch, path)
        self.assertEqual(torch.serialization.get_safe_globals(), [])

    def test_unknown_globals_and_malicious_reduce_never_execute(self):
        sentinel = self.root / "executed.txt"
        class Malicious:
            def __reduce__(self):
                return eval, ("__import__('pathlib').Path(" + repr(str(sentinel)) + ").write_text('executed')",)
        path = self.saved({}, value={"weight": {"x": torch.zeros(1)}, "config": Malicious()})
        with self.assertRaisesRegex(RuntimeError, "native_weights_rejected"):
            self.loaded(path)
        self.assertFalse(sentinel.exists())
        self.assertEqual(torch.serialization.get_safe_globals(), [])

    def test_unknown_class_is_not_auto_allowlisted(self):
        cls = hparams_type("Other")
        path = self.saved(hparams(cls, model={"x": 1}), cls)
        with self.assertRaisesRegex(RuntimeError, "native_weights_rejected"):
            self.loaded(path)
        self.assertEqual(torch.serialization.get_safe_globals(), [])

    def test_hparams_reduce_call_is_rejected_even_for_empty_arguments(self):
        for args in ((), (1,)):
            with self.subTest(args=args):
                cls = hparams_type(__reduce_ex__=lambda self, protocol, args=args: (type(self), args))
                path = self.saved(hparams(cls, model={"x": 1}), cls)
                with self.assertRaisesRegex(RuntimeError, "native_weights_rejected"):
                    self.loaded(path)
                self.assertEqual(torch.serialization.get_safe_globals(), [])

    def test_malformed_state_is_rejected_without_attribute_assignment(self):
        for state in ([1], ({}, {"slot": 1}), {"__class__": "x"}, {1: "x"}, {"x" * 257: 1}):
            with self.subTest(kind=type(state).__name__):
                cls = hparams_type(__getstate__=lambda self, state=state: state)
                path = self.saved(hparams(cls, model={"x": 1}), cls)
                with self.assertRaisesRegex(RuntimeError, "native_weights_rejected"):
                    self.loaded(path)
                self.assertEqual(torch.serialization.get_safe_globals(), [])

    def test_ambient_allowlist_is_cleared_on_success_and_failure(self):
        class Ambient:
            pass
        torch.serialization.add_safe_globals([Ambient])
        self.loaded(self.saved({"x": 1}))
        self.assertEqual(torch.serialization.get_safe_globals(), [])
        cls = hparams_type("Other")
        path = self.saved(hparams(cls), cls)
        torch.serialization.add_safe_globals([Ambient])
        with self.assertRaisesRegex(RuntimeError, "native_weights_rejected"):
            self.loaded(path)
        self.assertEqual(torch.serialization.get_safe_globals(), [])

    def test_depth_budget_keys_and_nonplain_values_still_rejected(self):
        deep = []
        for _ in range(26):
            deep = [deep]
        invalid = [deep, {str(index): index for index in range(20001)}, {"__bad": 1},
                   {1: 1}, {"x" * 257: 1}, "x" * 8193, float("nan"), float("inf"),
                   {1, 2}, torch.zeros(1), torch.device("cpu")]
        for config in invalid:
            with self.subTest(kind=type(config).__name__):
                with self.assertRaisesRegex(RuntimeError, "native_weights_rejected"):
                    self.loaded(self.saved(config))

    def test_hparams_cycle_and_deep_hparams_are_rejected(self):
        cls = hparams_type()
        cycle = hparams(cls)
        cycle.loop = cycle
        deep = hparams(cls)
        for _ in range(26):
            deep = hparams(cls, child=deep)
        for config in (cycle, deep):
            with self.assertRaisesRegex(RuntimeError, "native_weights_rejected"):
                self.loaded(self.saved(config, cls))

    def test_hparams_does_not_replace_exact_tensor_type_gate(self):
        cls = hparams_type()
        payload = {"weight": {"x": hparams(cls, shape=[1])}, "config": {}}
        path = self.saved({}, cls, value=payload)
        with self.assertRaisesRegex(RuntimeError, "native_weights_rejected"):
            self.loaded(path)

    def test_all_existing_archive_rejections_precede_loader(self):
        for name, compression in (("../data.pkl", zipfile.ZIP_STORED),
                                  ("checkpoint/constants.pkl", zipfile.ZIP_STORED),
                                  ("checkpoint/data.pkl", zipfile.ZIP_DEFLATED)):
            with self.subTest(name=name):
                path = self.root / "invalid.pth"
                with zipfile.ZipFile(path, "w", compression=compression) as output:
                    output.writestr(name, b"not unpickled")
                with self.assertRaisesRegex(RuntimeError, "native_weights_rejected"):
                    weights.read_weights(torch, path, sovits=True,
                                         loader=lambda *args, **kwargs: self.fail("unsafe archive reached loader"))

    def test_loader_arguments_and_allowlist_are_exactly_scoped(self):
        path = self.saved({})
        for sovits in (False, True):
            with self.subTest(sovits=sovits):
                def load(source, **kwargs):
                    self.assertEqual(kwargs, {"map_location": "cpu", "weights_only": True})
                    allowed = torch.serialization.get_safe_globals()
                    self.assertEqual(allowed, [(weights._NativeHParams, "utils.HParams")] if sovits else [])
                    raise ValueError("synthetic loader failure")
                with self.assertRaisesRegex(RuntimeError, "native_weights_rejected"):
                    weights.read_weights(torch, path, sovits=sovits, loader=load)
                self.assertEqual(torch.serialization.get_safe_globals(), [])


if __name__ == "__main__":
    sys.addaudithook(deny_network)
    os.environ.update(HF_HUB_OFFLINE="1", TRANSFORMERS_OFFLINE="1")
    unittest.main(verbosity=2)
