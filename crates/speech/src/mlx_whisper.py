"""Adapt local MLX Whisper results to the desktop's timestamped segment format."""
import json
import sys
import wave

import mlx.core as mx
import mlx_whisper
import numpy as np


def main():
    audio_path, model_dir, output_path, language, prompt = sys.argv[1:]
    device_available = getattr(mx, "is_available", None)
    if device_available is None:
        available = mx.metal.is_available()
    else:
        available = device_available(mx.gpu)
    if not available:
        raise RuntimeError("The MLX GPU is unavailable")
    mx.set_default_device(mx.gpu)

    source = sys.stdin.buffer if audio_path == "-" else audio_path
    with wave.open(source, "rb") as wav:
        if (wav.getframerate(), wav.getnchannels(), wav.getsampwidth()) != (16000, 1, 2):
            raise ValueError("MLX Whisper expects a mono 16 kHz PCM16 WAV")
        audio = np.frombuffer(wav.readframes(wav.getnframes()), dtype="<i2").astype(np.float32)
    audio /= 32768.0
    result = mlx_whisper.transcribe(
        audio,
        path_or_hf_repo=model_dir,
        language=language or None,
        initial_prompt=prompt or None,
        condition_on_previous_text=False,
        verbose=None,
    )
    transcription = [
        {
            "text": segment["text"],
            "offsets": {
                "from": round(segment["start"] * 1000),
                "to": round(segment["end"] * 1000),
            },
        }
        for segment in result["segments"]
    ]
    with open(output_path, "w", encoding="utf-8") as output:
        json.dump({"transcription": transcription, "result": {"language": result["language"]}}, output)


if __name__ == "__main__":
    main()
