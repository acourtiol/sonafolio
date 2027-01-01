import importlib.util
import unittest

from score_speakers import aggregate, score


@unittest.skipUnless(
    importlib.util.find_spec("scipy") and importlib.util.find_spec("numpy"),
    "speaker scoring requires the optional qualification environment",
)
class SpeakerScoreTests(unittest.TestCase):
    def test_permutation_and_overlapping_duplicate_turns(self):
        ref = [(0, 2, "one"), (1, 3, "two")]
        hyp = [(1, 3, 5), (0, 1.5, 6), (1, 2, 6)]
        self.assertEqual(score(ref, hyp, 3), {
            "reference": 400, "missed": 0, "false_alarm": 0, "confusion": 0,
        })

    def test_wrong_speaker_missed_overlap_and_false_alarm(self):
        ref = [(0, 2, 0), (1, 3, 1)]
        self.assertEqual(score(ref, [(0, 4, 8)], 4), {
            "reference": 400, "missed": 100, "false_alarm": 100, "confusion": 100,
        })

    def test_weight_by_reference_speech_and_count_silent_false_alarms(self):
        silent = dict(duration=1, reference=[], predicted=[(0, 1, 0)])
        self.assertIsNone(aggregate([silent])["der_percent"])
        turns = [(0, 4, 1)]
        meeting = dict(duration=4, reference=turns, predicted=turns)
        missed = dict(duration=1, reference=[(0, 1, 1)], predicted=[])
        self.assertEqual(aggregate([silent, meeting, missed])["der_percent"], 40)

    def test_reject_out_of_bounds_turns(self):
        with self.assertRaises(ValueError):
            score([(0, 3, 1)], [], 2)
