"""Score labelled meeting excerpts without retaining audio or speaker names."""

import argparse
import json
import math
from pathlib import Path


def activity(turns, duration):
    import numpy as np

    frames = round(duration * 100)
    columns = {}
    ranges = []
    for start, end, speaker in turns:
        if not (math.isfinite(start) and math.isfinite(end) and 0 <= start < end <= duration):
            raise ValueError("invalid turn boundaries")
        if not isinstance(speaker, (str, int)) or speaker == "":
            raise ValueError("invalid speaker")
        column = columns.setdefault(speaker, len(columns))
        ranges.append((round(start * 100), round(end * 100), column))
    matrix = np.zeros((frames, len(columns)), dtype=np.int64)
    for start, end, column in ranges:
        matrix[start:end, column] = 1
    return matrix


def score(reference, predicted, duration):
    """Count 10 ms speaker frames with one optimal speaker mapping per clip."""
    import numpy as np
    from scipy.optimize import linear_sum_assignment

    if not math.isfinite(duration) or duration <= 0:
        raise ValueError("expected positive duration")
    ref = activity(reference, duration)
    hyp = activity(predicted, duration)
    overlap = ref.T @ hyp
    assignment = linear_sum_assignment(overlap, maximize=True)
    correct = overlap[assignment].sum()
    expected, observed = ref.sum(axis=1), hyp.sum(axis=1)
    return {
        "reference": int(expected.sum()),
        "missed": int(np.maximum(expected - observed, 0).sum()),
        "false_alarm": int(np.maximum(observed - expected, 0).sum()),
        "confusion": int(np.minimum(expected, observed).sum() - correct),
    }


def aggregate(clips):
    totals = dict.fromkeys(("reference", "missed", "false_alarm", "confusion"), 0)
    for clip in clips:
        counts = score(clip["reference"], clip["predicted"], clip["duration"])
        for key, value in counts.items():
            totals[key] += value
    errors = totals["missed"] + totals["false_alarm"] + totals["confusion"]
    totals["der_percent"] = 100 * errors / totals["reference"] if totals["reference"] else None
    return totals


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("clips", type=Path, help="Local JSON array of labelled clips")
    args = parser.parse_args()
    clips = json.loads(args.clips.read_text(encoding="utf-8"))
    if not clips:
        parser.error("no clips to score")
    print(json.dumps(aggregate(clips)))
