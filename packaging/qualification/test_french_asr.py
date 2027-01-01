import unittest

from french_asr import fluid_output, normalize, validate


class FrenchAsrTests(unittest.TestCase):
    def test_accents_are_significant_but_punctuation_and_case_are_not(self):
        self.assertEqual(normalize("L’ÉTE\u0301, peut-être !"), "l été peut être")
        self.assertNotEqual(normalize("pré"), normalize("près"))

    def test_fluid_seconds_become_milliseconds_and_overlaps_are_reported(self):
        text, words = fluid_output("Oui, merci.\n[ 0.01 - 0.52] Oui,\n[ 0.51 - 1.00] merci.")
        self.assertEqual(words, [[10, 520, "Oui,"], [510, 1000, "merci."]])
        self.assertEqual(validate(1000, text, words), 1)
        self.assertEqual(validate(999, "merci", words[1:]), 1)
        self.assertEqual(validate(1000, "Oui !", words[:1]), 0)

    def test_malformed_or_partial_transcripts_are_rejected(self):
        for raw in ("", "Oui", "Oui\n[ 0.00 - 1.00] Oui\ntruncated"):
            with self.assertRaises(ValueError):
                fluid_output(raw)
        for words in ([], [[0, 100, "non"]], [[0, 100]], [[0, float("nan"), "oui"]]):
            with self.assertRaises(ValueError):
                validate(100, "oui", words)
