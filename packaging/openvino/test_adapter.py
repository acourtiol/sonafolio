"""Contract checks for the packaged helper that do not need an Intel accelerator."""
import io
import os
from pathlib import Path
import struct
import tempfile
import unittest
from unittest.mock import MagicMock, patch
from types import SimpleNamespace
import wave

from sonafolio_openvino import ForwardReader, pipeline_options, supported_devices, transcribe


class AdapterTests(unittest.TestCase):
    def test_selects_the_specific_intel_device_on_mixed_gpu_machines(self):
        names = {"CPU": "AMD Ryzen", "GPU.0": "gfx1201 (dGPU)", "GPU.1": "Intel(R) Graphics", "NPU": "Intel(R) AI Boost"}
        core = SimpleNamespace(available_devices=names, get_property=lambda identifier, _: names[identifier])
        devices, details = supported_devices(core)
        self.assertEqual(devices, {"CPU": "CPU", "GPU": "GPU.1", "NPU": "NPU"})
        self.assertEqual([entry["id"] for entry in details], ["GPU.1", "NPU"])

    def test_streamed_wav_skips_metadata_without_seeking_the_input(self):
        audio = io.BytesIO()
        with wave.open(audio, "wb") as writer:
            writer.setparams((1, 2, 16000, 0, "NONE", "not compressed"))
            writer.writeframes(b"\x34\x12")
        raw = audio.getvalue()
        ancillary = b"JUNK" + struct.pack("<I", 3) + b"abc\x00"
        data = b"RIFF" + struct.pack("<I", len(raw) - 8 + len(ancillary)) + raw[8:12] + ancillary + raw[12:]
        pipe = SimpleNamespace(read=io.BytesIO(data).read)
        with wave.open(ForwardReader(pipe), "rb") as wav:
            self.assertEqual(wav.readframes(1), b"\x34\x12")

    def test_fixed_language_is_passed_to_the_graph(self):
        for language in ("ja", "auto"):
            with self.subTest(language=language):
                input_wav = io.BytesIO()
                with wave.open(input_wav, "wb") as writer:
                    writer.setparams((1, 2, 16000, 0, "NONE", "not compressed"))
                    writer.writeframes(b"\x34\x12")
                input_wav.seek(0)
                calls = []

                def generate(audio, **settings):
                    calls.append(settings)
                    return SimpleNamespace(chunks=None, texts=["日本語"], language="ja")

                np = MagicMock()
                np.frombuffer.return_value.astype.return_value.__truediv__.return_value = [1]
                result = transcribe(input_wav, SimpleNamespace(generate=generate), np, language, "")
                self.assertEqual(len(calls), 1)
                self.assertEqual(calls[0].get("language"), "<|ja|>" if language == "ja" else None)
                self.assertEqual(result["result"]["language"], "ja")

    def test_accelerator_cache_stays_in_the_user_cache(self):
        variable = "LOCALAPPDATA" if os.name == "nt" else "XDG_CACHE_HOME"
        with tempfile.TemporaryDirectory() as root, patch.dict(os.environ, {variable: root}):
            cache = Path(root) / "Sonafolio" / "OpenVINO"
            self.assertEqual(pipeline_options("CPU"), {})
            self.assertFalse(cache.exists())
            for device in ("GPU.1", "NPU"):
                self.assertEqual(pipeline_options(device), {"CACHE_DIR": str(cache)})
            self.assertTrue(cache.is_dir())

    def test_mixed_detected_languages_are_not_reported_as_one(self):
        input_wav = io.BytesIO()
        with wave.open(input_wav, "wb") as writer:
            writer.setparams((1, 2, 16000, 0, "NONE", "not compressed"))
            writer.writeframes(b"\x00\x00\x00\x00")
        input_wav.seek(0)
        codes = iter(("en", "fr"))
        pipe = SimpleNamespace(
            generate=lambda *_args, **_settings: SimpleNamespace(
                chunks=[], texts=["speech"], language=next(codes),
            )
        )
        np = MagicMock()
        np.frombuffer.return_value.astype.return_value.__truediv__.return_value = [1]
        with patch("sonafolio_openvino.BLOCK_FRAMES", 1):
            result = transcribe(input_wav, pipe, np, "auto", "")
        self.assertIsNone(result["result"]["language"])
        self.assertEqual(len(result["transcription"]), 2)

    def test_wrong_input_format_is_rejected_before_inference(self):
        input_wav = io.BytesIO()
        with wave.open(input_wav, "wb") as writer:
            writer.setparams((2, 2, 44100, 0, "NONE", "not compressed"))
            writer.writeframes(bytes(8))
        input_wav.seek(0)
        with self.assertRaisesRegex(ValueError, "16 kHz"):
            transcribe(input_wav, None, None, "auto", "")


if __name__ == "__main__":
    unittest.main()
