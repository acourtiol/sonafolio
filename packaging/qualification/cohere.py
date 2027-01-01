"""Offline qualification of pinned Cohere builds. Use a private scratch directory."""

import argparse
import hashlib
import itertools
import json
import math
import multiprocessing
import os
import sys
from pathlib import Path
import platform
import tarfile
import tempfile
import time
import wave


PINS = json.loads(Path(__file__).with_name("cohere-pins.json").read_text(encoding="utf-8"))
VERSION = PINS["version"]
ENGINES = {
    ("Darwin", "arm64"): "macos-arm64-metal",
    ("Darwin", "x86_64"): "macos-x86_64-cpu",
    ("Linux", "x86_64"): "linux-x86_64-cpu-vulkan",
    ("Linux", "aarch64"): "linux-aarch64-cpu-vulkan",
    ("Windows", "amd64"): "windows-x86_64-cpu-vulkan",
}


def verify(stream, size, digest):
    if os.fstat(stream.fileno()).st_size != size:
        raise ValueError("Unexpected file size")
    if hashlib.file_digest(stream, "sha256").hexdigest() != digest:
        raise ValueError("Unexpected SHA-256")
    stream.seek(0)


def read_audio(path):
    import numpy as np

    with wave.open(str(path)) as audio:
        if (audio.getnchannels(), audio.getframerate(), audio.getsampwidth()) != (1, 16000, 2):
            raise ValueError("Expected 16 kHz mono PCM16 WAV")
        samples = audio.readframes(audio.getnframes())
        if not samples or len(samples) != audio.getnframes() * 2:
            raise ValueError("Empty or truncated input")
    return np.frombuffer(samples, dtype="<i2").astype("float32") / 32768


def timing_errors(words, duration_ms):
    previous_end = 0
    invalid = 0
    for start, end, _ in words:
        if not (previous_end <= start < end <= duration_ms):
            invalid += 1
        previous_end = max(previous_end, end)
    return invalid


def windows(pcm, live):
    # Fold a sub-20 ms tail into the last window instead of padding timestamps.
    if len(pcm) < 320:
        raise ValueError("The decoder needs at least 20 ms of audio")
    width = 8 * 16000 if live else len(pcm)
    offset = 0
    while offset < len(pcm):
        end = offset + width
        if len(pcm) - end < 320:
            end = len(pcm)
        yield offset, pcm[offset:end]
        offset = end


def decode(session, pcm, language, live, report):
    texts, words, latencies = [], [], []
    skipped = 0
    for offset, samples in windows(pcm, live):
        # Match the packaged worker's sparse-click guard without an amplitude floor.
        changes = (1 for a, b in itertools.pairwise(samples) if a != b)
        if sum(itertools.islice(changes, 16)) < 16:
            skipped += 1
            continue
        started = time.monotonic()
        result = session.run(samples, language=language, timestamps="word",
                             transcript_style="verbatim")
        latencies.append(time.monotonic() - started)
        if session.was_aborted:
            raise RuntimeError("Incomplete transcription")
        if result.text.strip() and (not result.words or result.timestamp_kind != "word"):
            raise RuntimeError("Missing timed words")
        texts.append(result.text)
        words.extend((offset // 16 + w.t0_ms, offset // 16 + w.t1_ms, w.text)
                     for w in result.words)
    if live:
        report(windows=len(latencies), skipped_silent=skipped,
               p95_seconds=sorted(latencies)[math.ceil(len(latencies) * .95) - 1] if latencies else None,
               max_seconds=max(latencies, default=None))
    return " ".join(texts).strip(), words, sum(latencies)


def benchmark(args, library):
    os.environ["TRANSCRIBE_LIBRARY"] = str(library.resolve(strict=True))
    import transcribe_cpp

    import numpy
    if (transcribe_cpp.__version__, transcribe_cpp.native_version(), numpy.__version__) != (
        VERSION, VERSION, "2.6.0"
    ):
        raise RuntimeError(f"Expected transcribe-cpp {VERSION} and numpy 2.6.0")

    def report(**metrics):
        line = json.dumps(metrics)
        with (args.output / "metrics.jsonl").open("a", encoding="utf-8") as log:
            print(line, file=log)
        print(line, flush=True)

    start = time.monotonic()
    with transcribe_cpp.Model(args.model, backend=args.device) as model:
        loaded = time.monotonic()
        if model.device is None or model.device.kind != args.device:
            raise RuntimeError(f"Unexpected execution device: {model.device}")
        report(device=model.device.description, backend=model.backend,
               variant=args.variant, language=args.language, system=platform.platform(),
               threads=args.threads, live=args.live,
               native_commit=transcribe_cpp.native_commit(), load_seconds=loaded - start)
        for index, track in enumerate(args.tracks):
            before = time.monotonic()
            pcm = read_audio(track)
            with model.session(n_threads=args.threads) as session:
                text, words, decode_seconds = decode(session, pcm, args.language, args.live, report)
            duration = len(pcm) / 16
            errors = timing_errors(words, duration)
            if bool(words) != bool(text):
                raise RuntimeError("Missing timed words")
            with (args.output / f"track-{index}.json").open("x", encoding="utf-8") as out:
                json.dump([duration, text, words], out, ensure_ascii=False)
            elapsed = time.monotonic() - before
            report(track=index, words=len(words), empty=not words, duration_ms=duration,
                   invalid_times=errors, seconds=elapsed, decode_seconds=decode_seconds,
                   real_time_factor=elapsed * 1000 / duration)
            del pcm, text, words
            if errors:
                raise ValueError("Invalid timed words")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path)
    parser.add_argument("model", type=Path)
    parser.add_argument("output", type=Path, help="New private directory for raw transcripts")
    parser.add_argument("tracks", type=Path, nargs="+")
    parser.add_argument("--variant", choices=PINS["models"], default="standard")
    parser.add_argument("--device", choices=["cpu", "metal", "vulkan"], required=True)
    parser.add_argument("--language", help="Omit for automatic detection")
    parser.add_argument("--live", action="store_true", help="Replay non-overlapping 8 s windows")
    parser.add_argument("--threads", type=int, default=0, help="CPU threads, 0 for library default")
    args = parser.parse_args()
    if not 0 <= args.threads <= 256:
        parser.error("Invalid thread count")
    host = platform.system(), platform.machine().lower()
    if sys.version_info < (3, 13) or host not in ENGINES:
        parser.error("Use Python 3.13+ on a platform listed in ENGINES")
    if args.device != "cpu" and not ENGINES[host].endswith("-" + args.device):
        parser.error("Unsupported device on this platform")
    target = ENGINES[host]
    engine = PINS["engines"][target]
    weights = PINS["models"][args.variant]
    with args.model.open("rb") as model:
        verify(model, weights["bytes"], weights["sha256"])
    with tempfile.TemporaryDirectory() as work, args.archive.open("rb") as archive:
        verify(archive, engine["bytes"], engine["sha256"])
        with tarfile.open(fileobj=archive, mode="r:gz") as package:
            package.extractall(work, filter="data")
        args.output.mkdir(mode=0o700)
        # Windows keeps loaded DLLs locked for the lifetime of the interpreter.
        native = Path(work) / f"transcribe-native-{target}" / engine["library"]
        worker = multiprocessing.get_context("spawn").Process(target=benchmark, args=(args, native))
        worker.start()
        try:
            worker.join(timeout=1800 * len(args.tracks))
            if worker.is_alive():
                raise TimeoutError("Transcription deadline exceeded")
            if worker.exitcode:
                raise SystemExit(1)
        finally:
            if worker.is_alive():
                worker.kill()
                worker.join()


if __name__ == "__main__":
    main()
