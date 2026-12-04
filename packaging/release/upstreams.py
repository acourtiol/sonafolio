"""Report build-time runtime pins against publisher indexes without changing the app."""
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import re
import sys
import urllib.request

ROOT = Path(__file__).resolve().parents[2]


def get(url):
    request = urllib.request.Request(url, headers={"User-Agent": "Sonafolio-runtime-audit"})
    if url.startswith("https://api.github.com/") and os.environ.get("GH_TOKEN"):
        request.add_unredirected_header("Authorization", "Bearer " + os.environ["GH_TOKEN"])
    with urllib.request.urlopen(request, timeout=45) as response:
        return response.read(16 * 1024 * 1024).decode("utf-8")


def json_at(url):
    return json.loads(get(url))


def pin(path, pattern):
    return re.search(pattern, (ROOT / path).read_text()).group(1)


def release(repo):
    return json_at("https://api.github.com/repos/" + repo + "/releases/latest")["tag_name"]


def build(repo, tag_pattern, asset_pattern):
    # Numerical build tags can be prereleases even when they are the publisher's
    # only binary distribution. Ignore empty or mid-upload releases.
    rows = json_at("https://api.github.com/repos/" + repo + "/releases?per_page=16")
    return next(row["tag_name"] for row in rows
                if not row["draft"] and re.fullmatch(tag_pattern, row["tag_name"])
                and any(re.fullmatch(asset_pattern, asset["name"]) and asset["state"] == "uploaded"
                        and asset["digest"] for asset in row["assets"]))


def numeric_latest(values):
    return max(values, key=lambda version: tuple(int(part) for part in version.split(".")))


def sources():
    llama = pin("crates/speech/src/runtime_tools.rs", r'const LLAMA_VERSION: &str = "(b[0-9]+)"')
    whisper = pin("crates/speech/src/managed_runtime.rs", r'const VERSION: &str = "(b[0-9]+)"')
    media = pin("crates/speech/src/runtime_tools.rs", r'FFmpeg-Builds/releases/download/(autobuild-[^/]+)')
    intel = json.loads((ROOT / "build/OpenVinoRuntime.json").read_text())
    amd = json.loads((ROOT / "build/RocmRuntime.json").read_text())
    return [
        ("Whisper source", "v" + pin("packaging/build-whisper.py", r'UPSTREAM_VERSION = "([\d.]+)"'),
         lambda: release("ggml-org/whisper.cpp")),
        ("Whisper Windows CPU", whisper, lambda: build("ggml-org/whisper.cpp", r"b\d+", r"whisper-bin-x64.zip")),
        ("Whisper Linux x86-64 CPU", None,
         lambda: build("ggml-org/whisper.cpp", r"b\d+", r"whisper-bin-ubuntu-x64\.tar\.gz")),
        ("Whisper Windows CUDA 12.4", whisper,
         lambda: build("ggml-org/whisper.cpp", r"b\d+", r"whisper-bin-win-cuda-12\.4\.0-x64\.zip")),
        ("Unsloth Whisper Windows Vulkan companion", None,
         lambda: build("unslothai/whisper.cpp", r"v[\d.]+-unsloth\.\d+",
                       r"whisper-v[\d.]+-unsloth\.\d+-windows-x64-slim\.zip")),
        ("llama.cpp binaries", llama, lambda: build("ggml-org/llama.cpp", r"b\d+", r"llama-b\d+-bin-macos-arm64.tar.gz")),
        ("FFmpeg source", pin("packaging/build-media.py", r'VERSION = "([\d.]+)"'),
         lambda: numeric_latest(re.findall(r'href="ffmpeg-(\d+(?:\.\d+)+)\.tar\.xz"', get("https://ffmpeg.org/releases/")))),
        ("FFmpeg Windows binaries", media, lambda: build("BtbN/FFmpeg-Builds", r"autobuild-[\d-]+", r"ffmpeg-n[\w.\-]+-win64-lgpl-shared-[\d.]+.zip")),
        ("Sherpa ONNX", "v" + json.loads((ROOT / "build/SpeakerRuntime.json").read_text())["version"],
         lambda: release("k2-fsa/sherpa-onnx")),
        ("FastFlowLM", "v" + pin("crates/speech/src/managed_runtime/fastflowlm.rs", r'VERSION: &str = "([\d.]+)"'),
         lambda: release("FastFlowLM/FastFlowLM")),
        ("Lemonade Ryzen NPU", pin("crates/speech/src/managed_runtime.rs", r'whisper\.cpp-builds/releases/download/(v[\d.]+)'),
         lambda: build("lemonade-sdk/whisper.cpp-builds", r"v[\d.]+", r"whisper-v[\d.]+-windows-npu-x64.zip")),
        ("AMD Windows ROCm", amd["version"], lambda: numeric_latest(re.findall(
            r'rocm_sdk_libraries-([\d.]+)-py3-none-win_amd64\.whl', get(amd["libraries"]["url"].rsplit("/", 1)[0] + "/")))),
        ("OpenVINO GenAI", intel["version"].split("+")[0], lambda: json_at("https://pypi.org/pypi/openvino-genai/json")["info"]["version"]),
        ("Python interpreter", intel["python"], lambda: numeric_latest(
            release["name"].removeprefix("Python ") for release in json_at(
                "https://www.python.org/api/v2/downloads/release/?is_published=true")
            if not release["pre_release"] and re.fullmatch(r"Python 3\.\d+\.\d+", release["name"]))),
        ("Velopack tool", json.loads((ROOT / ".config/dotnet-tools.json").read_text())["tools"]["vpk"]["version"],
         lambda: numeric_latest(v for v in json_at("https://api.nuget.org/v3-flatcontainer/vpk/index.json")["versions"]
                                if re.fullmatch(r"[\d]+(?:\.\d+)+", v))),
    ]


def inspect(row):
    name, current, discover = row
    try:
        upstream = discover()
        if current is None:
            return [name, "Managed", upstream, "Available from publisher"], True
        return [name, current, upstream, "Current" if upstream == current else "Newer publisher release"], True
    except Exception as error:
        return [name, current or "Managed", "Unavailable", type(error).__name__], False


if __name__ == "__main__":
    with ThreadPoolExecutor(max_workers=5) as pool:
        rows = list(pool.map(inspect, sources()))
    report = ["| Component | Build pin | Publisher | Status |", "| --- | --- | --- | --- |"]
    report += ["| " + " | ".join(row) + " |" for row, _ in rows]
    output = "\n".join(report) + "\n"
    print(output, end="")
    if summary := os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(summary, "a", encoding="utf-8") as file:
            file.write(output)
    sys.exit(0 if all(success for _, success in rows) else 1)
