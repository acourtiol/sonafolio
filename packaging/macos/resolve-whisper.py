#!/usr/bin/env python3
"""Resolve the newest stable, verified whisper.cpp release source."""
import json
import os
import re
import urllib.request


RELEASE_API = "https://api.github.com/repos/ggml-org/whisper.cpp"


def get_json(path):
    headers = {"Accept": "application/vnd.github+json", "User-Agent": "Sonafolio-runtime-builder"}
    if token := os.getenv("GH_TOKEN"):
        headers["Authorization"] = f"Bearer {token}"
    request = urllib.request.Request(f"{RELEASE_API}/{path}", headers=headers)
    with urllib.request.urlopen(request, timeout=30) as response:
        return json.load(response)


release = get_json("releases/latest")
if release["draft"] or release["prerelease"] or not re.fullmatch(r"v\d+\.\d+\.\d+", release["tag_name"]):
    raise SystemExit("Whisper.cpp did not publish a stable release.")
version = release["tag_name"][1:]
tag = get_json(f"git/ref/tags/{release['tag_name']}")
target = tag["object"]
if target["type"] == "tag":
    target = get_json(f"git/tags/{target['sha']}")["object"]
commit = target["sha"]
if target["type"] != "commit" or not re.fullmatch(r"[a-f0-9]{40}", commit):
    raise SystemExit("Whisper.cpp release tag does not resolve to a commit.")
commit_data = get_json(f"commits/{commit}")
if not commit_data["commit"]["verification"]["verified"]:
    raise SystemExit("Latest stable whisper.cpp commit has no valid GitHub signature")
print(f"version={version}")
print(f"commit={commit}")
with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as output:
    output.write(f"version={version}\ncommit={commit}\n")
