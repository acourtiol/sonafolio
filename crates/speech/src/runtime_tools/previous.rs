//! Previous pilot pins, used exclusively to verify existing offline installations.
use super::*;

pub(super) const PACKAGES: &[Package] = &[
    Package {
        id: "llama-cpu-b10221",
        version: "b10221",
        assets: &[PackageAsset {
            sha256: "61dd281e1c5be8a7ae0b403efd0feee9da126e40605c27df35f9d5bef49caaf9",
            ..CPU_ASSET
        }],
        ..LLAMA_CPU
    },
    Package {
        id: "llama-vulkan-b10221",
        version: "b10221",
        assets: &[PackageAsset {
            sha256: "0d33b349f685f34182dfa5ebd463737c31510c4f93e49865fe0e77e2a6aff78f",
            ..VULKAN_ASSET
        }],
        ..LLAMA_VULKAN
    },
    Package {
        id: "llama-cuda-12.4-b10221",
        version: "b10221",
        assets: &[
            PackageAsset {
                sha256: "fec188b2ac94a11bd69553504d268087e6d3ec58d623eaa936d4356b5f1ac09f",
                ..CUDA_MAIN
            },
            PackageAsset {
                sha256: "8c79a9b226de4b3cacfd1f83d24f962d0773be79f1e7b75c6af4ded7e32ae1d6",
                ..CUDA_RUNTIME
            },
        ],
        ..LLAMA_CUDA
    },
    Package {
        id: "llama-rocm-b10221",
        version: "b10221",
        assets: &[PackageAsset {
            sha256: "5198438be71efaca1fce58964d0c5d429f31eb25c3f61388dc952a9a7df62d66",
            ..HIP_ASSET
        }],
        ..LLAMA_ROCM
    },
    Package {
        id: "llama-metal-b10221",
        version: "b10221",
        assets: &[PackageAsset {
            sha256: "e0cf88b3611cd9bedaff14235cc61b36e38a391204966daa49e73b41d7eba155",
            ..MAC_ASSET
        }],
        ..LLAMA_METAL
    },
    Package {
        id: "ffmpeg-lgpl-9.1",
        version: FFMPEG_VERSION,
        assets: &[PackageAsset {
            sha256: "6a8af335105d39a89a4314b03d913e5e2d37a54301ba3c88e9d4a02b04fdced7",
            ..FFMPEG_ASSET
        }],
        ..FFMPEG
    },
];
