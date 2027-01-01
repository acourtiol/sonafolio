//! Release archive and extracted file hashes for transcribe.cpp v0.6.0.
use super::{Asset, FilePin};

pub(super) const MAC_ARCHIVE: Asset = Asset {
    bytes: 2_823_711,
    sha256: "fd0449374270bf29e38669dbb503d9ab646b0ee6f04a6fff208f2e76c41bde2a",
    url: "https://github.com/handy-computer/transcribe.cpp/releases/download/v0.6.0/transcribe-native-0.6.0-macos-arm64-metal.tar.gz",
    directory: "transcribe-native-macos-arm64-metal",
    library: "libtranscribe.dylib",
    files: &[
        FilePin {
            name: "contract.json",
            bytes: 113,
            sha256: "3b8503be3b694e566aafa96f43ae55ea3d7427f5a8ef557d1adb1da7074cf80a",
        },
        FilePin {
            name: "libggml-base.dylib",
            bytes: 691_520,
            sha256: "4ddd148cde174dd8f40c326ec81e1e372acdf719f05a933d7e61b4bc5f0a727c",
        },
        FilePin {
            name: "libggml-cpu.dylib",
            bytes: 934_816,
            sha256: "de4e9eeb20f2fba16342332fd962edab619e2569e08ab242a194f133f3ef4ddd",
        },
        FilePin {
            name: "libggml-metal.dylib",
            bytes: 6_040_848,
            sha256: "cd8fb672ad573d4f51e7cf026c6ec6529ae08a22e6c4393fbcd7c74b26f8445e",
        },
        FilePin {
            name: "libggml.dylib",
            bytes: 72_976,
            sha256: "9c8788ee3bf70bce6fcdaac3f7857a21ceb51a75cf7f96bef005d9efc31327e2",
        },
        FilePin {
            name: "libtranscribe.dylib",
            bytes: 2_131_104,
            sha256: "210a84a56b5541a6c7180cd644c97ff0366ed563ec0b1f6f47fe1287e497bea3",
        },
    ],
};
pub(super) const WINDOWS_ARCHIVE: Asset = Asset {
    bytes: 18_044_508,
    sha256: "d30604227513b5b6545544940806379b5d4e2349efd47265d4db6611cdab453f",
    url: "https://github.com/handy-computer/transcribe.cpp/releases/download/v0.6.0/transcribe-native-0.6.0-windows-x86_64-cpu-vulkan.tar.gz",
    directory: "transcribe-native-windows-x86_64-cpu-vulkan",
    library: "transcribe.dll",
    files: &[
        FilePin {
            name: "contract.json",
            bytes: 125,
            sha256: "659cb55b27f41e0a29821c6bc389139da5c2a9c7fa15a8211b59383cfb93b985",
        },
        FilePin {
            name: "ggml-base.dll",
            bytes: 712_192,
            sha256: "1b654f23ed4e0a931966564eae842cbc592baa99ff186abf3c1f79faa472ba9c",
        },
        FilePin {
            name: "ggml-cpu-alderlake.dll",
            bytes: 1_114_624,
            sha256: "7f403f19221aec401ac729d56b92a2e81ed349dc5cd85e155dd07b1fe5f7f269",
        },
        FilePin {
            name: "ggml-cpu-cannonlake.dll",
            bytes: 1_232_896,
            sha256: "9213efa90456d00d7b638a19809ced43f1a0b3e2de76170a7483336e925e18d5",
        },
        FilePin {
            name: "ggml-cpu-cascadelake.dll",
            bytes: 1_235_456,
            sha256: "fe92aafc4d3070afcb7e3880fafa746e8e2bbd309daddf27ae35e379b3feefc1",
        },
        FilePin {
            name: "ggml-cpu-haswell.dll",
            bytes: 1_116_160,
            sha256: "45b56ae5547a86bb27ac4298fae6cb1a9444be6975fe99198192636b0ecd201e",
        },
        FilePin {
            name: "ggml-cpu-icelake.dll",
            bytes: 1_235_456,
            sha256: "1c085e030e136b525521b595f98219a2704f9e93526b67de673016e2d40ae3ba",
        },
        FilePin {
            name: "ggml-cpu-sandybridge.dll",
            bytes: 1_094_144,
            sha256: "5e9f9f9245db70a63aaf5fdfa7459ea66d46f7bb23083b871484e2fcdbe15858",
        },
        FilePin {
            name: "ggml-cpu-skylakex.dll",
            bytes: 1_232_896,
            sha256: "f3742dd33d3546df7d54bf19202190dbf38d8269646bc0e840d7b655f5781cf8",
        },
        FilePin {
            name: "ggml-cpu-sse42.dll",
            bytes: 861_184,
            sha256: "db4ff45b3fd9fa8b8f371760cdb98aed53a3141c77e7b53b1938239979061a81",
        },
        FilePin {
            name: "ggml-cpu-x64.dll",
            bytes: 862_208,
            sha256: "c636957d6b10291e8af897e33328534d5ae39fef4abbf5629da22143aa8de3eb",
        },
        FilePin {
            name: "ggml-vulkan.dll",
            bytes: 43_355_648,
            sha256: "fa8b8b13655cca70476c1792ad749aee3e2a60d2b376dea1c9979b2beeeefca2",
        },
        FilePin {
            name: "ggml.dll",
            bytes: 61_440,
            sha256: "c2e0953c4ec01f71a0dfb991382d8c2d240a63ade24ec390d36dfb3319fe495a",
        },
        FilePin {
            name: "transcribe.dll",
            bytes: 2_636_288,
            sha256: "5b6e946a852b995b1e2454c105bc418a5af30628e203d83e57ab4e6a55b852e7",
        },
    ],
};
pub(super) const INTEL_MAC_ARCHIVE: Asset = Asset {
    bytes: 1_913_238,
    sha256: "0b5382a82b973c6d2bed58a6fb309af0eb863fc3296a220d5f548dc2c7c3967f",
    url: "https://github.com/handy-computer/transcribe.cpp/releases/download/v0.6.0/transcribe-native-0.6.0-macos-x86_64-cpu.tar.gz",
    directory: "transcribe-native-macos-x86_64-cpu",
    library: "libtranscribe.dylib",
    files: &[
        FilePin {
            name: "contract.json",
            bytes: 102,
            sha256: "6efeeaa646694a8370e23c46f6902e94ecc2bab1aefbc8c9670f3eda8269ebc3",
        },
        FilePin {
            name: "libggml-base.dylib",
            bytes: 731_432,
            sha256: "3dc63037175c5b87ed9faecbfbc48bc1164db131c3188e8a655f3ec320b7fd5e",
        },
        FilePin {
            name: "libggml-cpu.dylib",
            bytes: 1_035_328,
            sha256: "db56312997c88e106b06c042aea7b97b88f3e1de3a4f54d3ba6dcf4ba8b7da04",
        },
        FilePin {
            name: "libggml.dylib",
            bytes: 44_416,
            sha256: "2b6e51d70fefc87644da70a1ebd0b538ec90ac24f617d7ddb3f0a798a9bd3b19",
        },
        FilePin {
            name: "libtranscribe.dylib",
            bytes: 2_475_920,
            sha256: "db011aa87ed6c2d22d3d8425cf1c6e64894da40d232d84f544810a1006b04dfb",
        },
    ],
};
pub(super) const LINUX_X64_ARCHIVE: Asset = Asset {
    bytes: 22_614_272,
    sha256: "6c5825c73f98f7413c66450fabb31e9c3213434f9491356aa78e09ea8964da6d",
    url: "https://github.com/handy-computer/transcribe.cpp/releases/download/v0.6.0/transcribe-native-0.6.0-linux-x86_64-cpu-vulkan.tar.gz",
    directory: "transcribe-native-linux-x86_64-cpu-vulkan",
    library: "libtranscribe.so",
    files: &[
        FilePin {
            name: "contract.json",
            bytes: 119,
            sha256: "ea32073a0c68546f4450fdb927a06e807909ed25f3676d870c2b3b67da569e31",
        },
        FilePin {
            name: "libggml-base.so",
            bytes: 857_936,
            sha256: "7869e9bb3f918e543228b3b192ac228e4a02dd41f31a84a9abd9d8b3cd97930e",
        },
        FilePin {
            name: "libggml-cpu-alderlake.so",
            bytes: 1_335_368,
            sha256: "d44678a4d2b8ecdd2cdb21219fa74bae9da33da0a0558bede2911ed6864a3db3",
        },
        FilePin {
            name: "libggml-cpu-cannonlake.so",
            bytes: 1_523_784,
            sha256: "b7d2fd4e7a0c41b9875ebc5d7019b06c1d76032e35084deef4832e1f03c833f6",
        },
        FilePin {
            name: "libggml-cpu-cascadelake.so",
            bytes: 1_536_072,
            sha256: "836d8d74d354dccfaaa7e76a1cc8a6bc78cfa5ca914c2a31f77ad64b3a8a2fd1",
        },
        FilePin {
            name: "libggml-cpu-cooperlake.so",
            bytes: 1_536_072,
            sha256: "eb3a3688b4da149bbb68f38da0790efeb1b7bd9cbf73bbb237f11762a483fe23",
        },
        FilePin {
            name: "libggml-cpu-haswell.so",
            bytes: 1_335_368,
            sha256: "a0733a2a7fc2921bb93c24f241cf1dab26bcef7b50b83e322ede751d3ff5ad10",
        },
        FilePin {
            name: "libggml-cpu-icelake.so",
            bytes: 1_536_072,
            sha256: "fda61b36a7e3b061fa64e0cf32b65bc1b0b3e915dcfe3705111d2d4f9e3193d8",
        },
        FilePin {
            name: "libggml-cpu-ivybridge.so",
            bytes: 1_265_736,
            sha256: "e668bcb790574ceb819e70e8e200a7022c3ab34eb7bbdeef29532ffbfbbed48a",
        },
        FilePin {
            name: "libggml-cpu-piledriver.so",
            bytes: 1_261_640,
            sha256: "54b06c91eb8b915b28bb4d8502647db48ba70dad85d1425c15c57f0fa9f749ab",
        },
        FilePin {
            name: "libggml-cpu-sandybridge.so",
            bytes: 1_249_352,
            sha256: "5c5a4fcba5c2635ff22d99022e5b62862142b320621b179cf33d235f2b6e62c3",
        },
        FilePin {
            name: "libggml-cpu-sapphirerapids.so",
            bytes: 1_818_920,
            sha256: "37604fb8df5b50751f99b09d23549cfe77efc512527d3bf7eb3ff07465db6f06",
        },
        FilePin {
            name: "libggml-cpu-skylakex.so",
            bytes: 1_527_880,
            sha256: "d0c9e442ff57eeb61e753fa990a4e21f053b744817cd76be8396d3b9eb6f67a4",
        },
        FilePin {
            name: "libggml-cpu-sse42.so",
            bytes: 946_248,
            sha256: "6bece7bd519ddc86a792867badd23737435485cbf28a5e8dcbfcfd737ac50f1c",
        },
        FilePin {
            name: "libggml-cpu-x64.so",
            bytes: 921_672,
            sha256: "bb0b773429822a14d9dfc4c522a2aadbb2e3990dbcc6cd2c241612331a2bcb53",
        },
        FilePin {
            name: "libggml-cpu-zen4.so",
            bytes: 1_536_072,
            sha256: "a641dcbdfcee68ff9538869f88e6277ce06bafff581196c2ae9a5f66a8859157",
        },
        FilePin {
            name: "libggml-vulkan.so",
            bytes: 43_688_072,
            sha256: "c41cde31f5145e2b0f926f14afdd29badb4fd001be11b4a981278b00f2eab072",
        },
        FilePin {
            name: "libggml.so",
            bytes: 220_776,
            sha256: "33d3f90688fc5438b54c9e8068725879eb6a4fd0617d845e601b6f4524f79536",
        },
        FilePin {
            name: "libtranscribe.so",
            bytes: 3_130_856,
            sha256: "3db83a5f0e13455a3523d21933c985b3d6b4984ec4def9f2f8138d4620ffbfcf",
        },
    ],
};
pub(super) const LINUX_ARM_ARCHIVE: Asset = Asset {
    bytes: 18_271_700,
    sha256: "22f68478b923c78cb3a9bd2e7a014dc3f978397db81cffc379d47c53299184f4",
    url: "https://github.com/handy-computer/transcribe.cpp/releases/download/v0.6.0/transcribe-native-0.6.0-linux-aarch64-cpu-vulkan.tar.gz",
    directory: "transcribe-native-linux-aarch64-cpu-vulkan",
    library: "libtranscribe.so",
    files: &[
        FilePin {
            name: "contract.json",
            bytes: 119,
            sha256: "ea32073a0c68546f4450fdb927a06e807909ed25f3676d870c2b3b67da569e31",
        },
        FilePin {
            name: "libggml-base.so",
            bytes: 857_944,
            sha256: "9917647b0307f2d2a0754cf045480fd375db7a55033cbaa2518fd8d30a01f94b",
        },
        FilePin {
            name: "libggml-cpu-armv8.0_1.so",
            bytes: 987_216,
            sha256: "d8006e001a85437e2aacaa132fa1fbe7fe5d593d5fce9be9adf5bc4317108ed0",
        },
        FilePin {
            name: "libggml-cpu-armv8.2_1.so",
            bytes: 987_200,
            sha256: "cd8028167818e07f7339207411b7519eb869dc7353f655c5864085505daeb184",
        },
        FilePin {
            name: "libggml-cpu-armv8.2_2.so",
            bytes: 987_200,
            sha256: "289a2433382a947b81c0d410cd91dfe903a2ba7ddfc5987621faa6f57199e4e8",
        },
        FilePin {
            name: "libggml-cpu-armv8.2_3.so",
            bytes: 987_192,
            sha256: "05fc01039ccb73cbea9f040b6868a9ef2bac05d9ee810ba711a7e3e4ae67cf1b",
        },
        FilePin {
            name: "libggml-cpu-armv8.6_1.so",
            bytes: 987_192,
            sha256: "671a3ef2a088d3595f78ba2c5629fab30052bc84f6d8b1bdb1f09fc4db0e1236",
        },
        FilePin {
            name: "libggml-cpu-armv8.6_2.so",
            bytes: 987_192,
            sha256: "0c381e7fef95133349c928f1b22efe5915a9ce168f3fbfcba0e68f161252c65e",
        },
        FilePin {
            name: "libggml-cpu-armv9.2_1.so",
            bytes: 1_052_728,
            sha256: "95efd3d79dcfb32fb585788a48948c30afa094386fa4a32a180aac55d7e26cd7",
        },
        FilePin {
            name: "libggml-cpu-armv9.2_2.so",
            bytes: 1_052_728,
            sha256: "6669af0a3150e8bc87336bdbf5768fdd1e21e40bcd70ed0798fd21f14e6e9096",
        },
        FilePin {
            name: "libggml-vulkan.so",
            bytes: 43_655_392,
            sha256: "0b9d3c3d26daf4b0f73b1aea38a47e2d90af81d6c897f393d496c1fe22802476",
        },
        FilePin {
            name: "libggml.so",
            bytes: 266_024,
            sha256: "0fc2eee5d550965d0cdb5cb22c1654b03da6dadb9abb5848a1c00c8a9174eabf",
        },
        FilePin {
            name: "libtranscribe.so",
            bytes: 2_627_120,
            sha256: "4a1bcb4ccebdf974f2eabb4c506d6b644bd0c107bb8fbe1e9ae27f57144dc157",
        },
    ],
};
