"""Report build-time runtime pins against publisher indexes without changing the app."""
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import re
import sys
import time
import urllib.error
import urllib.request

ROOT = Path(__file__).resolve().parents[2]


def get(url):
    request = urllib.request.Request(url, headers={"User-Agent": "Sonafolio-runtime-audit"})
    if url.startswith("https://api.github.com/") and os.environ.get("GH_TOKEN"):
        request.add_unredirected_header("Authorization", "Bearer " + os.environ["GH_TOKEN"])
    for attempt in range(3):
        try:
            with urllib.request.urlopen(request, timeout=45) as response:
                return response.read(16 * 1024 * 1024).decode("utf-8")
        except urllib.error.HTTPError as error:
            if attempt == 2 or error.code not in (408, 429, 500, 502, 503, 504):
                raise
        except (urllib.error.URLError, TimeoutError):
            if attempt == 2:
                raise
        time.sleep(2 ** attempt)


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

def standalone_python():
    release = json_at("https://api.github.com/repos/astral-sh/python-build-standalone/releases/latest")
    asset_pattern = r"cpython-3\.15\.\d+\+\d{8}-x86_64-unknown-linux-gnu-install_only_stripped\.tar\.gz"
    if not any(re.fullmatch(asset_pattern, asset["name"])
               and asset["state"] == "uploaded" and asset["digest"]
               for asset in release["assets"]):
        raise ValueError("The current standalone Python release lacks the qualified Linux artifact")
    return release["tag_name"]


def numeric_latest(values):
    return max(values, key=lambda version: tuple(int(part) for part in version.split(".")))


def macos_ffmpeg():
    url = "https://ffmpeg.martin-riedl.de/info/history/macos/arm64/release"
    return numeric_latest(re.findall(r'/info/detail/macos/arm64/\d+_([\d.]+)"', get(url)))


def linux_rocm():
    row = json_at("https://api.github.com/repos/ggml-org/llama.cpp/releases/tags/b13468")
    expected = "llama-b13468-bin-ubuntu-rocm-10.0-x64.tar.gz"
    if row["draft"] or not any(a["name"] == expected and a["state"] == "uploaded"
                               and a["digest"] == "sha256:edc8af6129f54553980025ff7c65c05a00298c6328b9cc5c8d794b13c5f66dda"
                               for a in row["assets"]):
        raise ValueError("Missing or changed Linux ROCm fallback")
    return row["tag_name"]


def sources():
    llama = pin("crates/speech/src/runtime_tools.rs", r'const LLAMA_VERSION: &str = "(b[0-9]+)"')
    whisper = pin("crates/speech/src/managed_runtime.rs", r'const VERSION: &str = "(b[0-9]+)"')
    media = pin("crates/speech/src/runtime_tools.rs", r'FFmpeg-Builds/releases/download/(autobuild-[^/]+)')
    intel = json.loads((ROOT / "build/OpenVinoRuntime.json").read_text())
    intel_linux = json.loads((ROOT / "build/OpenVinoRuntimeLinux.json").read_text())
    standalone_python_tag = intel_linux["packages"][0]["url"].split("/download/")[1].split("/")[0]
    return [
        ("Whisper source", "v" + pin("packaging/build-whisper.py", r'BASELINE_VERSION = "([\d.]+)"'),
         lambda: release("ggml-org/whisper.cpp")),
        ("Whisper Windows CPU", whisper, lambda: build("ggml-org/whisper.cpp", r"b\d+", r"whisper-bin-x64.zip")),
        ("Whisper Linux x86-64 CPU", None,
         lambda: build("ggml-org/whisper.cpp", r"b\d+", r"whisper-bin-ubuntu-x64\.tar\.gz")),
        ("Whisper Windows CUDA 12.4", whisper,
         lambda: build("ggml-org/whisper.cpp", r"b\d+", r"whisper-bin-win-cuda-12\.4\.0-x64\.zip")),
        ("Unsloth Whisper Windows Vulkan companion", None,
         lambda: build("unslothai/whisper.cpp", r"v[\d.]+-unsloth\.\d+",
                       r"whisper-v[\d.]+-unsloth\.\d+-windows-x64-slim\.zip")),
        ("Unsloth Whisper Linux server", None,
         lambda: build("unslothai/whisper.cpp", r"v[\d.]+-unsloth\.\d+",
                       r"whisper-v[\d.]+-unsloth\.\d+-linux-x64-slim\.tar\.gz")),
        *[(f"Unsloth Linux GGML {backend}", None,
           lambda backend=backend: build("unslothai/llama.cpp", r"b\d+-mix-[0-9a-f]+",
                                         rf"app-b\d+-mix-[0-9a-f]+-linux-x64-{backend}\.tar\.gz"))
          for backend in ("vulkan", "cuda12-portable", "rocm-gfx110X", "rocm-gfx1150", "rocm-gfx1151", "rocm-gfx120X")],
        *[(f"llama.cpp Linux {backend}", None,
           lambda backend=backend: build("ggml-org/llama.cpp", r"b\d+",
                                         rf"llama-b\d+-bin-ubuntu-{re.escape(backend)}-x64\.tar\.gz"))
          for backend in ("vulkan", "cuda-12.8")],
        ("llama.cpp Linux ROCm fallback", "b13468", linux_rocm),
        ("FFmpeg Linux LGPL 9.1", None,
         lambda: build("FFmpeg-Builds/FFmpeg-Builds", r"autobuild-[\d-]+", r"ffmpeg-n9\.1-[\w.\-]+-linux64-lgpl-9\.1\.tar\.xz")),
        ("FastFlowLM Linux portable", None,
         lambda: build("ROCm/FastFlowLM", r"v[\d.]+", r"fastflowlm_[\d.]+_linux\.tar\.gz")),
        ("llama.cpp binaries", llama, lambda: build("ggml-org/llama.cpp", r"b\d+", r"llama-b\d+-bin-macos-arm64.tar.gz")),
        ("FFmpeg macOS binaries", None, macos_ffmpeg),
        ("FFmpeg Windows binaries", media, lambda: build("BtbN/FFmpeg-Builds", r"autobuild-[\d-]+", r"ffmpeg-n[\w.\-]+-win64-lgpl-shared-[\d.]+.zip")),
        ("Sherpa ONNX", "v" + json.loads((ROOT / "build/SpeakerRuntime.json").read_text())["version"],
         lambda: "v" + numeric_latest(
             r["tag_name"][1:] for r in json_at("https://api.github.com/repos/k2-fsa/sherpa-onnx/releases?per_page=5")
             if not r["draft"] and not r["prerelease"] and re.fullmatch(r"v\d+\.\d+\.\d+", r["tag_name"]))),
        ("FastFlowLM", "v" + pin("crates/speech/src/managed_runtime/fastflowlm.rs", r'VERSION: &str = "([\d.]+)"'),
         lambda: release("ROCm/FastFlowLM")),
        ("Unsloth Windows ROCm GGML", None,
         lambda: build("unslothai/llama.cpp", r"b\d+-mix-[0-9a-f]+",
                       r"app-b\d+-mix-[0-9a-f]+-windows-x64-rocm-gfx120X\.zip")),
        ("OpenVINO GenAI", intel["version"].split("+")[0], lambda: json_at("https://pypi.org/pypi/openvino-genai/json")["info"]["version"]),
        ("OpenVINO Linux standalone Python", standalone_python_tag, standalone_python),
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
