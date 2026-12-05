"""Audit immutable model pins against their publishers without changing them."""
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import re
import sys
import urllib.parse
import urllib.request

ROOT = Path(__file__).resolve().parents[2]


def get_json(url):
    request = urllib.request.Request(url, headers={"User-Agent": "Sonafolio-model-audit"})
    with urllib.request.urlopen(request, timeout=30) as response:
        return json.load(response)


def pinned_models():
    catalog = json.loads((ROOT / "build/ModelCatalog.json").read_text())
    models = [(item["id"], item) for item in catalog["components"]]
    openvino = json.loads((ROOT / "build/OpenVinoModels.json").read_text())
    models += [(f"openvino-{item['family']}/{asset['file']}", asset)
               for item in openvino["models"] for asset in item["files"]]
    runtime = json.loads((ROOT / "build/SpeakerRuntime.json").read_text())
    for key in ("campplus", "segmentation_archive"):
        item = runtime["models"][key]
        models.append((f"speaker-{key}", item))
    return models


def inspect(item):
    name, asset = item
    parsed = urllib.parse.urlparse(asset["url"])
    if parsed.hostname != "huggingface.co":
        return [name, "non-Hugging Face publisher", "review manually"], True
    parts = parsed.path.strip("/").split("/")
    if len(parts) < 5 or parts[2] != "resolve" or not re.fullmatch(r"[0-9a-f]{40}", parts[3]):
        return [name, "invalid immutable revision", "fix pin"], False
    repo = "/".join(parts[:2])
    filename = "/".join(parts[4:])
    try:
        metadata = get_json(f"https://huggingface.co/api/models/{repo}?blobs=true")
        if not any(file["rfilename"] == filename for file in metadata["siblings"]):
            return [name, parts[3], f"missing at publisher HEAD {metadata['sha'][:12]}"], False
        return [name, parts[3], f"present at publisher HEAD {metadata['sha'][:12]}"], True
    except Exception as error:
        return [name, parts[3], f"publisher unavailable ({type(error).__name__})"], False


def main():
    with ThreadPoolExecutor(max_workers=8) as pool:
        rows = list(pool.map(inspect, pinned_models()))
    report = ["| Model asset | Immutable revision | Publisher status |", "| --- | --- | --- |"]
    report += ["| " + " | ".join(row) + " |" for row, _ in rows]
    output = "\n".join(report) + "\n"
    print(output, end="")
    if summary := os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(summary, "a", encoding="utf-8") as file:
            file.write(output)
    return 0 if all(success for _, success in rows) else 1


if __name__ == "__main__":
    sys.exit(main())
