#!/usr/bin/env python3
"""Resolve the newest stable, verified whisper.cpp release source."""
import json
import os
import re
import urllib.request


def get_json(url):
    request = urllib.request.Request(
        url,
        headers={"Accept": "application/vnd.github+json", "User-Agent": "Sonafolio-runtime-builder"},
    )
    with urllib.request.urlopen(request, timeout=30) as response:
        return json.load(response)


releases = get_json("https://api.github.com/repos/ggml-org/whisper.cpp/releases?per_page=30")
release = next(
    item for item in releases
    if not item["draft"] and not item["prerelease"]
    and re.fullmatch(r"v\d+\.\d+\.\d+", item["tag_name"])
)
version = release["tag_name"][1:]
tag = get_json(
    f"https://api.github.com/repos/ggml-org/whisper.cpp/git/ref/tags/{release['tag_name']}"
)
target = tag["object"]
if target["type"] == "tag":
    target = get_json(
        f"https://api.github.com/repos/ggml-org/whisper.cpp/git/tags/{target['sha']}"
    )["object"]
commit = target["sha"]
commit_data = get_json(
    f"https://api.github.com/repos/ggml-org/whisper.cpp/commits/{commit}"
)
if not commit_data["commit"]["verification"]["verified"]:
    raise SystemExit("Latest stable whisper.cpp commit has no valid GitHub signature")
print(f"version={version}")
print(f"commit={commit}")
with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as output:
    output.write(f"version={version}\ncommit={commit}\n")
