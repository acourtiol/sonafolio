#!/usr/bin/env python3
"""Generate local, synthetic English and French cues for the Mac endurance run."""

import argparse
import json
from pathlib import Path
import subprocess
import tempfile


CUES = (
    ("en", "Daniel", "Nora will send the updated budget on Thursday. The pilot still starts next Monday."),
    ("fr", "Amélie", "Camille livrera le dossier jeudi matin. Le budget doit rester sous vingt mille euros."),
    ("en", "Daniel", "The design is ready for review. Please leave your comments before four on Friday."),
    ("fr", "Amélie", "Le client souhaite une version plus simple. Nous présenterons deux options lundi prochain."),
    ("en", "Daniel", "We need a second quote for the lighting. Alex will call the supplier this afternoon."),
    ("fr", "Amélie", "Léa réservera la salle mercredi. Marc apportera les documents et le nouveau calendrier."),
    ("en", "Daniel", "The support team confirmed the launch date. The rollout owner is still undecided."),
    ("fr", "Amélie", "La réunion suivante aura lieu mardi. Il reste trois actions à confirmer avant midi."),
)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    directory = parser.parse_args().directory
    directory.mkdir(mode=0o700, parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=directory) as work:
        for index, (_, voice, text) in enumerate(CUES):
            source = Path(work) / f"cue-{index}.aiff"
            target = directory / f"cue-{index}.wav"
            subprocess.run(
                ["say", "-v", voice, "-r", "160", "-o", str(source), text], check=True
            )
            subprocess.run(
                [
                    "ffmpeg", "-nostdin", "-v", "error", "-y", "-i", str(source),
                    "-ar", "16000", "-ac", "1", "-c:a", "pcm_s16le", str(target),
                ],
                check=True,
            )
    (directory / "references.json").write_text(
        json.dumps(
            [{"language": lang, "text": text} for lang, _, text in CUES],
            ensure_ascii=False,
            indent=2,
        ),
        encoding="utf-8",
    )


if __name__ == "__main__":
    main()
