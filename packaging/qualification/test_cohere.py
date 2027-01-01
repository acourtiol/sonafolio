import hashlib
import tempfile
import unittest

from cohere import decode, timing_errors, verify, windows


class QualificationTests(unittest.TestCase):
    def test_digest_and_size_are_independent_requirements(self):
        with tempfile.TemporaryFile() as stream:
            stream.write(b"abc")
            stream.seek(0)
            digest = hashlib.sha256(b"abc").hexdigest()
            verify(stream, 3, digest)
            self.assertEqual(stream.tell(), 0)
            with self.assertRaisesRegex(ValueError, "size"):
                verify(stream, 4, digest)
            with self.assertRaisesRegex(ValueError, "SHA-256"):
                verify(stream, 3, hashlib.sha256(b"xyz").hexdigest())

    def test_live_preserves_the_final_partial_window(self):
        audio = bytes(128001)
        self.assertEqual([(i, len(x)) for i, x in windows(audio, True)], [(0, 128001)])
        self.assertEqual(list(windows(audio, False)), [(0, audio)])

    def test_live_skips_isolated_click_and_keeps_quiet_reply(self):
        from types import SimpleNamespace
        from unittest.mock import Mock

        samples = bytes(127999) + b"x" + bytes([1]) * 128000 + bytes(304) + bytes([1, 0] * 8)
        session = Mock(was_aborted=False)
        session.run.return_value = SimpleNamespace(
            text="Oui", timestamp_kind="word",
            words=[SimpleNamespace(t0_ms=0, t1_ms=20, text="Oui")],
        )
        report = Mock()
        text, words, _ = decode(session, samples, "fr", True, report)
        session.run.assert_called_once()
        self.assertEqual(report.call_args.kwargs["skipped_silent"], 2)
        self.assertEqual((text, words), ("Oui", [(16000, 16020, "Oui")]))

    def test_constant_offset_never_reaches_either_decoder_mode(self):
        from unittest.mock import Mock

        for live in (False, True):
            with self.subTest(live=live):
                session, report = Mock(), Mock()
                result = decode(session, [1 / 32768] * 16000, "fr", live, report)
                self.assertEqual(result, ("", [], 0))
                session.run.assert_not_called()
                if live:
                    self.assertIsNone(report.call_args.kwargs["p95_seconds"])
                    self.assertIsNone(report.call_args.kwargs["max_seconds"])

    def test_word_timing_bounds(self):
        self.assertEqual(timing_errors([(0, 10, "Un"), (10, 20, "mot")], 20), 0)
        for start, end in [(-1, 1), (0, 0), (12, 11), (8, 15), (10, 21)]:
            with self.subTest(start=start, end=end):
                self.assertEqual(timing_errors([(0, 10, "Un"), (start, end, "mot")], 20), 1)

    def test_nested_words_do_not_move_the_timing_boundary_backwards(self):
        words = [(0, 1000, "une"), (500, 600, "deux"), (700, 900, "trois")]
        self.assertEqual(timing_errors(words, 1000), 2)
