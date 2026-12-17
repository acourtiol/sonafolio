//! Previous pilot pins, used exclusively to verify existing offline installations.
use super::*;

pub(super) const PACKAGES: &[Package] = &[
    Package {
        id: "llama-cpu-b12963",
        version: "b12963",
        assets: &[PackageAsset {
            sha256: "6ba8a030c514096875cf7d00a50940ae72a178b678e874929801db0b76394876",
            ..CPU_ASSET
        }],
        ..LLAMA_CPU
    },
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    Package {
        id: "llama-cpu-b12963-linux",
        version: "b12963",
        assets: &[PackageAsset {
            sha256: "1feaf2cbda7745e968b3e5308ea422e433d533d0f4aa6601c661bdb22b86d282",
            ..LLAMA_LINUX_CPU_ASSET
        }],
        ..LLAMA_LINUX_CPU
    },
    #[cfg(all(any(windows, target_os = "linux"), target_arch = "aarch64"))]
    Package {
        id: "llama-cpu-b13019-arm64",
        version: "b13019",
        assets: &[PackageAsset {
            sha256: if cfg!(windows) {
                "e16936eed5acc08503f69cca3d35d363c5e38a91e392dad3ef4262a8a272010a"
            } else {
                "51a22f12517650b32455a0a5bdb32caa1eb105a3d2f6349cb0096463133b0547"
            },
            ..LLAMA_ARM_CPU_ASSET
        }],
        ..LLAMA_ARM_CPU
    },
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    Package {
        id: "llama-vulkan-b13017-linux",
        version: "b13017",
        assets: &[PackageAsset {
            sha256: "e7d2f661681f629d55f9fbc4953cab5ca1382eaf8d787a6af858667ad00a87f9",
            ..LLAMA_LINUX_VULKAN_ASSET
        }],
        ..LLAMA_LINUX_VULKAN
    },
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    Package {
        id: "llama-cuda-12.8-b13017-linux",
        version: "b13017",
        assets: &[
            PackageAsset {
                sha256: "c321931ea8c9358e62d7f1680e900803c72370b9fc194bb61d879497825793e7",
                ..LLAMA_LINUX_CUDA_ASSET
            },
            PackageAsset {
                sha256: "92fc1b623bfccbafd360ef5e445d67079741aada3c5539c3594192fa929715e9",
                ..LLAMA_LINUX_CUDART
            },
        ],
        ..LLAMA_LINUX_CUDA
    },
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    Package {
        id: "llama-rocm-10.0-b13017-linux",
        version: "b13017",
        assets: &[PackageAsset {
            sha256: "3890bb2c05765e6cab7bfca4cd3bde52fcef5f919f7d759ecc8195ac5af2c469",
            ..LLAMA_LINUX_ROCM_ASSET
        }],
        ..LLAMA_LINUX_ROCM
    },
    Package {
        id: "llama-vulkan-b12963",
        version: "b12963",
        assets: &[PackageAsset {
            sha256: "a63149efddc47dc89a174bb45142a8b87cb3b043226be37cce8323228ce249f3",
            ..VULKAN_ASSET
        }],
        ..LLAMA_VULKAN
    },
    Package {
        id: "llama-cuda-12.4-b12963",
        version: "b12963",
        assets: &[
            PackageAsset {
                sha256: "b7e719aa92a68fd79910b9f4b5b2bf5950e6337a3fb8b8235ed80875a2a57b93",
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
        id: "llama-rocm-b12963",
        version: "b12963",
        assets: &[PackageAsset {
            sha256: "8f8fb404f03034f771598b4961615df5659c6dfa1334f9db6716ea4b1d632744",
            ..HIP_ASSET
        }],
        ..LLAMA_ROCM
    },
    Package {
        id: "llama-metal-b12963",
        version: "b12963",
        assets: &[PackageAsset {
            sha256: "fec8931255c92ae34653e0878e35359329bce7193fc646b953402cc4ad0daca5",
            ..MAC_ASSET
        }],
        ..LLAMA_METAL
    },
    Package {
        id: "ffmpeg-lgpl-9.1-20261216",
        version: "9.1-53-gc00b149001",
        assets: &[PackageAsset {
            sha256: "fece908bfa11802a2feaceb4604111f794d55c3635fe80cfac0fee4c1565ca94",
            ..FFMPEG_ASSET
        }],
        ..FFMPEG
    },
    Package {
        id: "ffmpeg-lgpl-9.1-20261203",
        version: "9.1-7-gb19b76de55",
        assets: &[PackageAsset {
            sha256: "17ded4428c0897adc2fb114ef399bd98a2f8ef6d2047ed2656042e92bda31a9b",
            ..FFMPEG_ASSET
        }],
        ..FFMPEG
    },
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
        version: "9.1-7-gb19b76de55",
        assets: &[PackageAsset {
            sha256: "6a8af335105d39a89a4314b03d913e5e2d37a54301ba3c88e9d4a02b04fdced7",
            ..FFMPEG_ASSET
        }],
        ..FFMPEG
    },
];
