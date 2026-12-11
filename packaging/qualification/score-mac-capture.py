#!/usr/bin/env python3
"""Score the synthetic Mac endurance recording against its English/French cues."""

import argparse
import json
from pathlib import Path
import re
import unicodedata
import wave


def words(text):
    return re.findall(r"[^\W_]+", unicodedata.normalize("NFC", text.casefold()))


def word_errors(reference, hypothesis):
    """Return insertions, deletions and substitutions along a minimum-cost alignment."""
    previous = [(index, index, 0, 0) for index in range(len(hypothesis) + 1)]
    for row, expected in enumerate(reference, 1):
        current = [(row, 0, row, 0)]
        for column, actual in enumerate(hypothesis, 1):
            insertion = current[column - 1]
            deletion = previous[column]
            diagonal = previous[column - 1]
            changed = int(expected != actual)
            current.append(
                min(
                    (diagonal[0] + changed, diagonal[1], diagonal[2], diagonal[3] + changed),
                    (insertion[0] + 1, insertion[1] + 1, insertion[2], insertion[3]),
                    (deletion[0] + 1, deletion[1], deletion[2] + 1, deletion[3]),
                    key=lambda costs: costs[0],
                )
            )
        previous = current
    return previous[-1][1:]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("fixture_directory", type=Path)
    parser.add_argument("session_directory", type=Path)
    parser.add_argument(
        "--check-minutes",
        type=int,
        metavar="MINUTES",
        help="require the expected duration, at least 99%% cue recall, at most 10%% WER "
             "per track and language, and no rows outside the cues",
    )
    args = parser.parse_args()
    session = json.loads((args.session_directory / "session.json").read_text(encoding="utf-8"))
    active = session["activeVersion"]
    if not isinstance(active, str) or re.fullmatch(r"[a-zA-Z0-9_-]+", active) is None:
        parser.error("The notebook's active transcript version is invalid.")
    transcript = args.session_directory / (
        "transcript.jsonl" if active == "v1" else f"versions/{active}/transcript.jsonl"
    )
    clips = json.loads((args.fixture_directory / "references.json").read_text(encoding="utf-8"))
    durations = []
    for index in range(len(clips)):
        with wave.open(str(args.fixture_directory / f"cue-{index}.wav"), "rb") as audio:
            durations.append(audio.getnframes() * 1_000 // audio.getframerate())

    intervals = {"Local": [], "Remote": []}
    for minute in range(session["durationMs"] // 60_000):
        if minute % 10 == 9:
            continue
        for track, (source, starts) in enumerate((
            ("Local", [2, 12, 24, 39, 51]),
            ("Remote", [7, 17, 28, 40, 52]),
        )):
            for turn, second in enumerate(starts):
                cue = (minute + turn + 3 * track) % len(clips)
                start = minute * 60_000 + second * 1_000
                intervals[source].append(
                    (start, start + durations[cue], clips[cue], [])
                )

    unassigned = {"rows": 0, "words": 0}
    rows = transcript.read_text(encoding="utf-8").splitlines()
    for row in map(json.loads, rows):
        if row.get("kind") != "segment":
            continue
        recognized = words(row["text"])
        candidates = intervals.get(row["source"], [])
        overlap, closest = max(
            (
                (min(row["endMs"], end + 500) - max(row["startMs"], start - 500), index)
                for index, (start, end, _, _) in enumerate(candidates)
            ),
            default=(0, 0),
        )
        if overlap > 0:
            candidates[closest][3].extend(recognized)
        else:
            unassigned["rows"] += 1
            unassigned["words"] += len(recognized)

    results = {}
    for source, cues in intervals.items():
        for _, _, cue, recognized in cues:
            key = f"{source}/{cue['language']}"
            totals = results.setdefault(
                key, dict.fromkeys(
                    ("cues", "missing_cues", "reference_words",
                     "insertions", "deletions", "substitutions"), 0
                )
            )
            expected = words(cue["text"])
            totals["cues"] += 1
            totals["missing_cues"] += int(not recognized)
            totals["reference_words"] += len(expected)
            insertions, deletions, substitutions = word_errors(expected, recognized)
            totals["insertions"] += insertions
            totals["deletions"] += deletions
            totals["substitutions"] += substitutions
    for totals in results.values():
        edits = sum(totals[key] for key in ("insertions", "deletions", "substitutions"))
        totals["word_error_rate"] = edits / totals["reference_words"]
    print(json.dumps({"by_track_and_language": results, "outside_cues": unassigned}, indent=2))
    if args.check_minutes is not None:
        if args.check_minutes <= 0 or session["durationMs"] != args.check_minutes * 60_000:
            parser.exit(1, "The notebook did not retain the expected duration.\n")
        if unassigned["rows"]:
            parser.exit(1, "The transcript contains rows outside the known speech.\n")
        if len(results) != 4 or any(
            totals["missing_cues"] * 100 > totals["cues"] or totals["word_error_rate"] > 0.1
            for totals in results.values()
        ):
            parser.exit(1, "The transcript did not meet the cue recall or word error target.\n")


if __name__ == "__main__":
    main()
