"""Private, offline OpenVINO speech adapter used by the Sonafolio desktop app."""
import argparse
import json
import math
import os
from pathlib import Path
import sys
import tempfile
import wave

RATE = 16000
# GenAI handles Whisper's internal 30-second windows. Bound peak host memory on long meetings.
BLOCK_FRAMES = RATE * 300


def load_runtime():
    os.environ["DO_NOT_TRACK"] = "1"
    os.environ["HF_HUB_OFFLINE"] = "1"

    def require_offline(event, _args):
        if event in {"socket.connect", "socket.getaddrinfo", "urllib.Request"}:
            raise PermissionError("The offline speech adapter cannot access the network.")

    sys.addaudithook(require_offline)
    import openvino as ov
    import openvino_genai as genai
    import numpy as np
    return ov.Core(), genai, np


def supported_devices(core):
    """The Intel GPU plug-in also enumerates incompatible third-party OpenCL devices."""
    devices = {}
    details = []
    for identifier in core.available_devices:
        family = identifier.split(".")[0]
        if family not in {"CPU", "GPU", "NPU"}:
            continue
        name = core.get_property(identifier, "FULL_DEVICE_NAME").strip()
        if family in {"GPU", "NPU"} and "intel" not in name.lower():
            continue
        if family not in devices:
            devices[family] = identifier
            if family != "CPU":
                try:
                    driver = str(core.get_property(identifier, "DRIVER_VERSION"))
                except (RuntimeError, ValueError):
                    driver = None
                details.append({"device": family, "id": identifier, "name": name, "driver": driver})
    return devices, details


def pipeline_options(device):
    if device.split(".")[0] not in {"GPU", "NPU"}:
        return {}
    if os.name == "nt":
        default = Path.home() / "AppData" / "Local"
        root = Path(os.environ.get("LOCALAPPDATA", default))
    else:
        default = Path.home() / ".cache"
        root = Path(os.environ.get("XDG_CACHE_HOME", default))
    cache = (root if root.is_absolute() else default) / "Sonafolio" / "OpenVINO"
    try:
        cache.mkdir(mode=0o700, parents=True, exist_ok=True)
    except OSError:
        # A read-only profile can still run the graph without disk caching.
        return {}
    return {"CACHE_DIR": str(cache)}


class ForwardReader:
    """Allow wave to skip ancillary RIFF chunks on a pipe without retaining the audio."""

    def __init__(self, stream):
        self.stream = stream
        self.position = 0

    def read(self, size):
        block = self.stream.read(size)
        self.position += len(block)
        return block

    def tell(self):
        return self.position

    def seek(self, offset, whence=os.SEEK_SET):
        if whence == os.SEEK_CUR:
            offset += self.position
        elif whence != os.SEEK_SET:
            raise OSError("Only forward seeks are supported.")
        if offset < self.position:
            raise OSError("Cannot rewind a streamed recording.")
        while self.position < offset:
            if not self.read(min(65536, offset - self.position)):
                raise EOFError("Incomplete WAV chunk.")
        return self.position


def transcribe(stream, pipe, np, language, prompt):
    settings = {"return_timestamps": True, "task": "transcribe"}
    if language and language != "auto":
        settings["language"] = f"<|{language}|>"
    if prompt:
        settings["initial_prompt"] = prompt
    segments = []
    detected = set()
    offset = 0
    with wave.open(stream, "rb") as wav:
        if (wav.getframerate(), wav.getnchannels(), wav.getsampwidth(), wav.getcomptype()) != (RATE, 1, 2, "NONE"):
            raise ValueError("Expected 16 kHz, mono, signed PCM16 WAV audio.")
        while data := wav.readframes(BLOCK_FRAMES):
            audio = np.frombuffer(data, dtype="<i2").astype(np.float32) / 32768
            if len(audio) == 0:
                break
            result = pipe.generate(audio, **settings)
            code = getattr(result, "language", None)
            if isinstance(code, str) and len(code) in {2, 3} and code.isascii() and code.isalpha() and code.islower():
                detected.add(code)
            start_ms = offset * 1000 // RATE
            offset += len(audio)
            end_ms = offset * 1000 // RATE
            for chunk in result.chunks or ():
                if not chunk.text.strip():
                    continue
                start = start_ms + round(max(0, chunk.start_ts) * 1000) if math.isfinite(chunk.start_ts) else start_ms
                end = start_ms + round(chunk.end_ts * 1000) if math.isfinite(chunk.end_ts) and chunk.end_ts >= 0 else end_ms
                start = min(start, end_ms)
                segments.append({"text": chunk.text, "offsets": {"from": start, "to": max(start, min(end, end_ms))}})
            if not result.chunks:
                text = "".join(result.texts).strip()
                if text:
                    segments.append({"text": text, "offsets": {"from": start_ms, "to": end_ms}})
    # Do not stamp a single language on a meeting if its processing blocks disagree.
    reported = language if language and language != "auto" else None
    if reported is None and len(detected) == 1:
        reported = next(iter(detected))
    return {"transcription": segments, "result": {"language": reported}}


def save_result(output, result):
    with tempfile.NamedTemporaryFile(mode="w", encoding="utf-8", dir=output.parent, delete=False) as out:
        temporary = Path(out.name)
    try:
        temporary.write_text(json.dumps(result, ensure_ascii=False), encoding="utf-8")
        temporary.replace(output)
    finally:
        temporary.unlink(missing_ok=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--probe", action="store_true")
    parser.add_argument("--device", choices=["NPU", "GPU", "CPU"])
    parser.add_argument("--model", type=Path)
    parser.add_argument("--input")
    parser.add_argument("--output", type=Path)
    parser.add_argument("--language", default="auto")
    parser.add_argument("--prompt", default="")
    args = parser.parse_args()
    core, genai, np = load_runtime()
    devices, details = supported_devices(core)
    if args.probe:
        print(json.dumps({"runtime": "openvino", "devices": sorted(devices.keys() & {"NPU", "GPU"}), "deviceDetails": details}))
        return
    if not (args.model and args.model.is_absolute() and args.model.is_dir() and args.input and args.output and args.output.is_absolute()):
        parser.error("Provide a local model directory, a WAV input and an absolute output path.")
    if args.device not in devices:
        raise ValueError(f"{args.device} is unavailable with the installed OpenVINO drivers.")
    # A single explicit plugin forbids the AUTO scheduler from silently using another device.
    device = devices[args.device]
    pipe = genai.WhisperPipeline(str(args.model), device, **pipeline_options(device))
    if args.input == "-":
        result = transcribe(ForwardReader(sys.stdin.buffer), pipe, np, args.language, args.prompt)
    else:
        with Path(args.input).open("rb") as stream:
            result = transcribe(stream, pipe, np, args.language, args.prompt)
    save_result(args.output, result)
    print(f"sonafolio-openvino: executed on {args.device}", file=sys.stderr)


if __name__ == "__main__":
    try:
        main()
    except Exception as error:
        # Plugin errors can contain incoming text and paths. Keep user data out of diagnostics.
        print(f"OpenVINO speech could not finish ({type(error).__name__}).", file=sys.stderr)
        sys.exit(1)
