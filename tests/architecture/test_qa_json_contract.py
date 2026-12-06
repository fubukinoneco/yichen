import unittest

from tools.dev.qa_json_contract import _load, compare


class StrictReplyTests(unittest.TestCase):
    def test_object_order_is_not_a_failure(self):
        self.assertTrue(compare({"a": None, "b": [1, False]}, ' {"b":[1,false], "a":null}\n')["exact"])

    def test_prose_duplicates_non_json_numbers_are_not_stripped(self):
        for text, code in [('ok: {"a":3}', "invalid_json"), ('{"a":3,"a":3}', "duplicate_key"),
                           ('{"a":Infinity}', "non_json_number")]:
            with self.subTest(code=code):
                self.assertEqual(compare({"a": 3}, text), {"exact": False, "errors": {code: 1}})

    def test_shape_is_separate_from_values_and_no_returned_content_is_printed(self):
        self.assertEqual(compare({"a": [1, 2, 3], "b": False, "c": None},
                                 '{"a":[2,2],"b":0,"unexpected-private-field":"secret"}'),
                         {"exact": False, "errors": {"missing_key": 1, "extra_key": 1, "wrong_cardinality": 1,
                                                     "wrong_value": 1, "wrong_type": 1}})

    def test_integer_contract_and_decimal_precision(self):
        self.assertFalse(compare({"a": 1}, '{"a":1.0}')["exact"])
        self.assertFalse(compare(_load('{"a":1.000000000000000001}'), '{"a":1.000000000000000002}')["exact"])
