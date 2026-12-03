# Native runtime builds

## Transcription

`build-whisper.py` builds only the upstream `whisper-cli` target from the
immutable whisper.cpp v1.9.5 source commit. It verifies the source archive
SHA-256 before extraction and places the executable in the directory passed to
`--output`. Use this layout for development builds and the Windows package:

```text
<desktop binary parent>/runtimes/whisper/<metal|vulkan|rocm|npu|cpu>/whisper-cli[.exe]
```

The Apple Silicon app bundle installs `whisper-cli` and the media executables
in `Contents/Helpers`. The speaker libraries live in `Contents/Frameworks`
and the models, license files, and manifests live in `Contents/Resources`.

Build the Apple Silicon Metal runtime on an Apple Silicon Mac:

```sh
python3 packaging/build-whisper.py --backend metal --output target/release/runtimes/whisper/metal
```

Build a Windows Vulkan runtime from a Visual Studio developer shell with CMake
and the Vulkan SDK installed and discoverable by CMake:

```powershell
py packaging\build-whisper.py --backend vulkan --output target\release\runtimes\whisper\vulkan
```

Build the Windows CPU runtime without an accelerator SDK:

```powershell
py packaging\build-whisper.py --backend cpu --output target\release\runtimes\whisper\cpu
```

The CPU CLI is built with the static MSVC runtime, so it does not need the
separately installed Visual C++ Redistributable. The portable Windows preview
includes it alongside Vulkan as the baseline for systems without a Vulkan
loader.

For Windows ROCm, install the compatible AMD HIP SDK externally and pass its
prefix if it is not already in CMake's search path:

```powershell
py packaging\build-whisper.py --backend rocm --cmake-prefix-path "C:/Program Files/AMD/ROCm" --output target\release\runtimes\whisper\rocm
```

For a specific AMD GPU architecture, pass `--amdgpu-targets gfx1201` for an
supported Radeon GPU, or use the architecture reported by `rocminfo`. Multiple targets
can be separated with semicolons and quoted for PowerShell:

```powershell
py packaging\build-whisper.py --backend rocm --amdgpu-targets gfx1201 --output target\release\runtimes\whisper\rocm
```

The Vulkan SDK, HIP SDK, GPU drivers, and GPU runtime components are not copied
into the app. They remain user-installed system dependencies. The Metal build
embeds its shaders in `whisper-cli` and supports the CPU fallback through
whisper.cpp's `-ng` option.

## Optional Ryzen AI NPU build

The optional Windows NPU runtime requires the external AMD Ryzen AI SDK with
FlexmlRT and XRT discoverable by CMake. No NPU SDK, driver, or runtime is
installed or bundled by this script:

```powershell
py packaging\build-whisper.py --backend npu --cmake-prefix-path "C:/path/to/ryzen-ai-sdk" --output target\release\runtimes\whisper\npu
```

The engine also needs a matching `ggml-<exact-model>-encoder-vitisai.rai`
cache next to the selected model. Keep that model cache and the AMD driver /
FlexmlRT / XRT runtime supplied by the user or system installer. Encoder NPU
offload leaves other work on the CPU. We have no Ryzen AI NPU hardware in this
build environment, so this path has no local hardware qualification; it is
intentionally excluded from normal preview CI.

## Media imports and local assistant

The Apple Silicon bundle uses FFmpeg and ffprobe built from the pinned FFmpeg
source. Build both before running `macos/bundle.sh`.

```sh
python3 packaging/build-media.py --output target/release/runtimes/media
```

The bundle includes the source archive, build flags, and LGPL license in
`Contents/Resources/ffmpeg`. The Windows app offers the pinned LGPL shared build
when a media file needs it. Assistant Settings installs a pinned llama.cpp
package for Metal on Apple Silicon or CPU, Vulkan, CUDA, or ROCm on Windows x64.
