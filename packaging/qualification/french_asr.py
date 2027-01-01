"""Prepare and score the fixed French MLS sample without printing transcripts."""

import argparse
import hashlib
import io
import json
import math
import re
import unicodedata
from pathlib import Path

from cohere import timing_errors

FRENCH_TEST_SHA256 = "118dad8c119d13564464cc2c5d2d4ffaea4f5752f4cb50a589f502e905ede736"


def prepare(source, output, holdout):
    import numpy as np
    import pyarrow.parquet as pq
    import soundfile as sf

    clips_needed = 8 if holdout else 4
    speakers = {}
    with source.open("rb") as stream:
        if hashlib.file_digest(stream, "sha256").hexdigest() != FRENCH_TEST_SHA256:
            raise ValueError("Expected the pinned French MLS test file")
        stream.seek(0)
        for batch in pq.ParquetFile(stream).iter_batches(60):
            for row in batch.to_pylist():
                clips = speakers.setdefault(row["speaker_id"], [])
                if len(clips) == clips_needed:
                    continue
                audio, rate = sf.read(io.BytesIO(row["audio"]["bytes"]), dtype="float32")
                if rate != 16000 or audio.ndim != 1 or not audio.size:
                    raise ValueError("Expected nonempty 16 kHz mono audio")
                clips.append((audio, row["transcript"]))

    if len(speakers) != 18 or any(len(clips) != clips_needed for clips in speakers.values()):
        raise ValueError("Missing French MLS speakers or clips")
    output.mkdir(mode=0o700)
    texts = []
    with sf.SoundFile(output / "mls.wav", "x", 16000, 1, subtype="PCM_16") as wav:
        selected = [clips[-4:] for clips in speakers.values()]
        for group in zip(*selected, strict=True):
            for audio, transcript in group:
                wav.write(audio)
                wav.write(np.zeros(16000, dtype="float32"))
                texts.append(transcript)
        reference = [wav.tell() / 16, " ".join(texts)]
    (output / "reference.json").write_text(json.dumps(reference), encoding="utf-8")


def normalize(text):
    return " ".join(re.findall(r"[^\W_]+", unicodedata.normalize("NFC", text).casefold()))


def fluid_output(raw):
    lines = raw.splitlines()
    words = []
    for line in lines[1:]:
        if not line.strip():
            continue
        match = re.fullmatch(r"\[\s*(\d+\.\d+) -\s+(\d+\.\d+)\] (.+)", line)
        if not match:
            raise ValueError("Expected FluidAudio timestamp output")
        start, end, word = match.groups()
        words.append([round(float(start) * 1000), round(float(end) * 1000), word])
    if not words:
        raise ValueError("No FluidAudio word times")
    return lines[0], words


def validate(duration, text, words):
    if not isinstance(text, str) or not normalize(text) or not isinstance(words, list) or not words:
        raise ValueError("Missing transcript or word times")
    for item in words:
        if not isinstance(item, list) or len(item) != 3 or not isinstance(item[2], str):
            raise ValueError("Expected a timed word")
        if any(type(t) not in (int, float) or not math.isfinite(t) for t in item[:2]):
            raise ValueError("Expected finite timestamps")
    if normalize(text) != normalize(" ".join(item[2] for item in words)):
        raise ValueError("Transcript and timed words disagree")
    return timing_errors(words, duration)


def score(reference, candidate, fluid):
    import jiwer

    duration, expected = json.loads(reference.read_text(encoding="utf-8"))
    if not math.isfinite(duration) or duration <= 0 or not normalize(expected):
        raise ValueError("Invalid reference")
    raw = candidate.read_text(encoding="utf-8")
    if fluid:
        text, words = fluid_output(raw)
    else:
        length, text, words = json.loads(raw)
        if length != duration:
            raise ValueError("Unexpected track duration")
    invalid = validate(duration, text, words)
    result = jiwer.process_words(normalize(expected), normalize(text))
    print(json.dumps(dict(reference_words=len(normalize(expected).split()),
                          wer_percent=round(100 * result.wer, 3),
                          substitutions=result.substitutions, deletions=result.deletions,
                          insertions=result.insertions, invalid_times=invalid)))
    return 1 if invalid else 0


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(required=True, dest="command")
    build = commands.add_parser("prepare")
    build.add_argument("parquet", type=Path)
    build.add_argument("output", type=Path)
    build.add_argument("--holdout", action="store_true", help="Use clips 5–8 of each speaker")
    compare = commands.add_parser("score")
    compare.add_argument("reference", type=Path)
    compare.add_argument("candidate", type=Path)
    compare.add_argument("--fluid", action="store_true", help="Read FluidAudio CLI timestamps")
    args = parser.parse_args()
    if args.command == "prepare":
        prepare(args.parquet, args.output, args.holdout)
    else:
        raise SystemExit(score(args.reference, args.candidate, args.fluid))
