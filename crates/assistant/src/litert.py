"""One private request per process. No listener, chat history or network client."""
import os
import sys
import sysconfig
from pathlib import Path

import litert_lm as lm

model, source, system, output, context, limit, temperature = sys.argv[1:]
packages = Path(sysconfig.get_path("purelib"))
dispatch = None
if (packages / "libLiteRtDispatch_AppleCoreAI.dylib").is_file():
    dispatch = str(packages)
elif (packages / "libLiteRtDispatch_Nvidia.so").is_file():
    from litert_lm import _npu

    _npu.load_nvidia_runtime_libs()
    dispatch = str(packages)
elif (packages / "QnnHtp.dll").is_file():
    os.environ["PATH"] = str(packages) + os.pathsep + os.environ.get("PATH", "")
    os.environ["ADSP_LIBRARY_PATH"] = str(packages)
    dll_search = os.add_dll_directory(str(packages))
os.environ["OPENVINO_TELEMETRY_DISABLED"] = "1"
with lm.Engine(
    model_path=model,
    backend=lm.Backend.NPU(litert_dispatch_lib_dir=dispatch),
    cache_dir=str(Path(model).parent),
    max_num_tokens=int(context),
) as engine:
    with engine.create_conversation(
        system_message=system,
        allow_file_paths=False,
        automatic_tool_calling=False,
        sampler_config=lm.SamplerConfig(
            top_k=1 if float(temperature) == 0 else 40, temperature=float(temperature)
        ),
    ) as conversation:
        answer = conversation.send_message(
            Path(source).read_text(encoding="utf-8"), max_output_tokens=int(limit)
        )
        Path(output).write_text(str(answer), encoding="utf-8")
