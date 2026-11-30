//! **外部 GGUF 推理引擎的运行时清单**：audio.cpp 的 `audiocpp_server` 与它的后端。
//!
//! YuE2（以及以后接的 ACE-Step、MiniMax Music…）都跑在 [audio.cpp](https://github.com/0xShug0/audio.cpp)
//! 上：它不是 ONNX Runtime，而是一套自带 ggml 的 C++ 推理器，对外是一个**常驻 HTTP 服务**
//! （`audiocpp_server`，OpenAI 风格的 `/v1/audio/speech` + 通用的 `/v1/tasks/run`）。
//!
//! 每个后端是一份**自包含的便携包**，解到自己的子目录里（CUDA 12 / 13 的 `cudart*` 名字
//! 会撞车，Vulkan 也不能和 CUDA 混放）：
//!
//! ```text
//! <应用配置目录>/runtime/audiocpp/
//!   cpu/      audiocpp_server.exe + model_specs/yue2.json + VC 运行库
//!   vulkan/   同上（后端静态编进 exe）
//!   cuda12/   同上 + ggml*.dll + ggml-cuda.dll + cudart64_12 / cublas* / cufft
//!   cuda13/   同上（CUDA 13 的运行时）
//!   preferred 用户挑的那一份（不写则按显卡自动挑）
//!   server.log
//! ```
//!
//! **为什么不按文件「挑」**：audio.cpp 的包本身就是「可跑的最小集」（CPU 30 MB / Vulkan 82 MB /
//! CUDA 一档 0.85–1.07 GB），整包下载还能顺带校验发布页给的**整包 sha256**。所以这里只
//! 记录「每份归档里要落哪几个文件」，下载走整包 + 逐条解压。
//!
//! 平台：Windows x64 用 zip（CPU / Vulkan / CUDA 12 / CUDA 13）；macOS arm64 用
//! `bin-macos-arm64-metal.tar.gz`（Metal）；Linux x64 用 `tar.gz`（CPU / Vulkan / CUDA 12）。
//! 归档的 `format` 决定 zip 还是 tar.gz；`packs()` 对不支持的平台返回空表。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};

/// 一个下载源。
#[derive(Debug, Clone, Copy)]
pub struct EngineSource {
    /// `intl`（官方）/ `cn`（国内镜像）。
    pub region: &'static str,
    /// 直链地址。
    pub url: &'static str,
}

/// 归档格式。Windows 是 zip；macOS / Linux 的官方包是 `tar.gz`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineFormat {
    Zip,
    TarGz,
}

/// 一份归档（几个文件共用一个包）。
#[derive(Debug, Clone, Copy)]
pub struct EngineArchive {
    /// 下载时的文件名。
    pub file: &'static str,
    /// 整包体积（字节）。
    pub bytes: u64,
    /// 归档 sha256（GitHub release 的 digest，发布页直接给的）。
    pub sha256: &'static str,
    /// 解包格式。
    pub format: EngineFormat,
    /// 候选源。
    pub sources: &'static [EngineSource],
}

/// 归档里要取出的一个文件。
#[derive(Debug, Clone, Copy)]
pub struct EngineFile {
    /// 归档内路径（`/` 分隔）。
    pub inner: &'static str,
    /// 落地路径（相对后端目录；可以带子目录，例如 `model_specs/yue2.json`）。
    pub dest: &'static str,
}

/// 一份归档 + 要从中落地的文件。
#[derive(Debug, Clone, Copy)]
pub struct EnginePart {
    /// 归档文件名（对应 [`archive`]）。
    pub archive: &'static str,
    /// 要落地的文件（**缺一不可**）。
    pub files: &'static [EngineFile],
}

/// 清单里的一个后端（= 一套可跑的目录）。
#[derive(Debug, Clone, Copy)]
pub struct EnginePack {
    /// 稳定标识（`audiocpp-cpu` / `audiocpp-vulkan` / `audiocpp-cuda12` / `audiocpp-cuda13`）。
    pub id: &'static str,
    /// 展示名。
    pub label: &'static str,
    /// 一句话说明（界面副标题）。
    pub note: &'static str,
    /// 子目录 / 设备名：`cpu` / `vulkan` / `cuda12` / `cuda13`。
    pub device: &'static str,
    /// 是否是默认那一份（CPU 兜底；界面上标「主程序」）。
    pub core: bool,
    /// 组成这套目录的归档。
    pub parts: &'static [EnginePart],
}

impl EnginePack {
    /// 落地的文件（按后端目录算，去重）。
    pub fn files(&self) -> Vec<&'static EngineFile> {
        self.parts.iter().flat_map(|p| p.files.iter()).collect()
    }

    /// 装好的判定：**清单里每个文件都在**（半截目录不算装好）。
    pub fn missing(&self) -> Vec<&'static str> {
        self.missing_in(&dir_of(self))
    }

    /// 同上，但检查指定目录（测试 / 「装了一半」的排查用）。
    pub fn missing_in(&self, dir: &Path) -> Vec<&'static str> {
        self.files()
            .into_iter()
            .filter(|f| !dir.join(f.dest).is_file())
            .map(|f| f.dest)
            .collect()
    }

    /// 下载量（整包相加）。
    pub fn bytes(&self) -> u64 {
        self.parts
            .iter()
            .filter_map(|p| archive(p.archive))
            .map(|a| a.bytes)
            .sum()
    }

    /// 落地的字节（后端目录里那几个文件的大小之和）。界面「占用」用。
    pub fn disk_bytes(&self) -> u64 {
        let dir = dir_of(self);
        self.files()
            .iter()
            .filter_map(|f| std::fs::metadata(dir.join(f.dest)).ok())
            .map(|m| m.len())
            .sum()
    }
}

// ---------------------------------------------------------------------------
// 归档
// ---------------------------------------------------------------------------

/// 全部归档：每个后端一份（CUDA 另加一份运行时；macOS 两种架构各一份）。
///
/// 哈希全部取自 GitHub release 的 `digest`（发布页 `sha256:` 那一列），与本地实测的整包
/// 一致（v0.9.6，2026-11-27）。源是**国内外双源**：国际走 GitHub Releases，国内走魔搭
/// `ailm32442/audiocpp-assets`（同一份字节；该仓库的 `Sha256` 与这里逐包一致）。
///
/// 换版本 = 同时改 `file` / `bytes` / `sha256` 与两条 `url`，不要只改一半：`resolve/<版本>`
/// 是发布页上的固定文件，但魔搭侧的路径跟着文件名走，漏一处就是「下到 100% 再 404」。
pub const ARCHIVES: &[EngineArchive] = &[
    EngineArchive {
        file: "audio-v0.9.6-bin-windows-x64-cpu-portable.zip",
        bytes: 35_202_438,
        sha256: "5d2e7fe24dbec0f8267db00ab2c6ccdd24799d916cb7beef3168eb66a53a4077",
        format: EngineFormat::Zip,
        sources: &[
            EngineSource {
                region: "intl",
                url: "https://github.com/0xShug0/audio.cpp/releases/download/v0.9.6/audio-v0.9.6-bin-windows-x64-cpu-portable.zip",
            },
            EngineSource {
                region: "cn",
                url: "https://modelscope.cn/models/ailm32442/audiocpp-assets/resolve/master/audio-v0.9.6-bin-windows-x64-cpu-portable.zip",
            },
        ],
    },
    EngineArchive {
        file: "audio-v0.9.6-bin-windows-x64-vulkan-portable.zip",
        bytes: 87_016_182,
        sha256: "8cfbd5a3a3c655dbb752972e548424d761cbd598ad7ea0903b77dbba0f202c3e",
        format: EngineFormat::Zip,
        sources: &[
            EngineSource {
                region: "intl",
                url: "https://github.com/0xShug0/audio.cpp/releases/download/v0.9.6/audio-v0.9.6-bin-windows-x64-vulkan-portable.zip",
            },
            EngineSource {
                region: "cn",
                url: "https://modelscope.cn/models/ailm32442/audiocpp-assets/resolve/master/audio-v0.9.6-bin-windows-x64-vulkan-portable.zip",
            },
        ],
    },
    EngineArchive {
        file: "audio-v0.9.6-bin-windows-x64-cuda12.4.zip",
        bytes: 471_249_296,
        sha256: "ff7783e29b02e9006fa4304b9cdeffa030cd5a184998090f769f0a1d221b2698",
        format: EngineFormat::Zip,
        sources: &[
            EngineSource {
                region: "intl",
                url: "https://github.com/0xShug0/audio.cpp/releases/download/v0.9.6/audio-v0.9.6-bin-windows-x64-cuda12.4.zip",
            },
            EngineSource {
                region: "cn",
                url: "https://modelscope.cn/models/ailm32442/audiocpp-assets/resolve/master/audio-v0.9.6-bin-windows-x64-cuda12.4.zip",
            },
        ],
    },
    EngineArchive {
        file: "audio-v0.9.6-cudart-windows-x64-cuda12.4.zip",
        bytes: 607_273_675,
        sha256: "283fbf6927021b8e73cd22e6c3c300c2d12adb66361bc1d392401e1ca2759297",
        format: EngineFormat::Zip,
        sources: &[
            EngineSource {
                region: "intl",
                url: "https://github.com/0xShug0/audio.cpp/releases/download/v0.9.6/audio-v0.9.6-cudart-windows-x64-cuda12.4.zip",
            },
            EngineSource {
                region: "cn",
                url: "https://modelscope.cn/models/ailm32442/audiocpp-assets/resolve/master/audio-v0.9.6-cudart-windows-x64-cuda12.4.zip",
            },
        ],
    },
    EngineArchive {
        file: "audio-v0.9.6-bin-windows-x64-cuda13.3.zip",
        bytes: 282_519_671,
        sha256: "05e3f7ac7753992e57caeeb223af45669a85e4cd56a539f16453cdb3e78ef494",
        format: EngineFormat::Zip,
        sources: &[
            EngineSource {
                region: "intl",
                url: "https://github.com/0xShug0/audio.cpp/releases/download/v0.9.6/audio-v0.9.6-bin-windows-x64-cuda13.3.zip",
            },
            EngineSource {
                region: "cn",
                url: "https://modelscope.cn/models/ailm32442/audiocpp-assets/resolve/master/audio-v0.9.6-bin-windows-x64-cuda13.3.zip",
            },
        ],
    },
    EngineArchive {
        file: "audio-v0.9.6-cudart-windows-x64-cuda13.3.zip",
        bytes: 575_457_454,
        sha256: "79cb17e005b0f614b2938dc3294c98e80ee9aafd696492ccefb0247faef4aac2",
        format: EngineFormat::Zip,
        sources: &[
            EngineSource {
                region: "intl",
                url: "https://github.com/0xShug0/audio.cpp/releases/download/v0.9.6/audio-v0.9.6-cudart-windows-x64-cuda13.3.zip",
            },
            EngineSource {
                region: "cn",
                url: "https://modelscope.cn/models/ailm32442/audiocpp-assets/resolve/master/audio-v0.9.6-cudart-windows-x64-cuda13.3.zip",
            },
        ],
    },
    EngineArchive {
        file: "audio-v0.9.6-bin-macos-arm64-metal.tar.gz",
        bytes: 40_423_741,
        sha256: "11848bf10d1142f18ec852051ff8dcd90c12b65b95e6f902b487bae565e3dfe0",
        format: EngineFormat::TarGz,
        sources: &[
            EngineSource {
                region: "intl",
                url: "https://github.com/0xShug0/audio.cpp/releases/download/v0.9.6/audio-v0.9.6-bin-macos-arm64-metal.tar.gz",
            },
            EngineSource {
                region: "cn",
                url: "https://modelscope.cn/models/ailm32442/audiocpp-assets/resolve/master/audio-v0.9.6-bin-macos-arm64-metal.tar.gz",
            },
        ],
    },
    EngineArchive {
        file: "audio-v0.9.6-bin-ubuntu-x64-cpu-portable.tar.gz",
        bytes: 75_883_690,
        sha256: "7e447eb6b6c5dffbde9c972c11ff6f4b70442d2301ada2e10e1d9c5ec9c8ac8c",
        format: EngineFormat::TarGz,
        sources: &[
            EngineSource {
                region: "intl",
                url: "https://github.com/0xShug0/audio.cpp/releases/download/v0.9.6/audio-v0.9.6-bin-ubuntu-x64-cpu-portable.tar.gz",
            },
            EngineSource {
                region: "cn",
                url: "https://modelscope.cn/models/ailm32442/audiocpp-assets/resolve/master/audio-v0.9.6-bin-ubuntu-x64-cpu-portable.tar.gz",
            },
        ],
    },
    EngineArchive {
        file: "audio-v0.9.6-bin-ubuntu-x64-vulkan-portable.tar.gz",
        bytes: 93_520_711,
        sha256: "9effac5d30a24b86a5de9a9ec37a5b2db77695590cb96ae5e6a580f5588be361",
        format: EngineFormat::TarGz,
        sources: &[
            EngineSource {
                region: "intl",
                url: "https://github.com/0xShug0/audio.cpp/releases/download/v0.9.6/audio-v0.9.6-bin-ubuntu-x64-vulkan-portable.tar.gz",
            },
            EngineSource {
                region: "cn",
                url: "https://modelscope.cn/models/ailm32442/audiocpp-assets/resolve/master/audio-v0.9.6-bin-ubuntu-x64-vulkan-portable.tar.gz",
            },
        ],
    },
    EngineArchive {
        file: "audio-v0.9.6-bin-ubuntu-x64-cuda12.8-colab.tar.gz",
        bytes: 232_585_375,
        sha256: "0cd6629b4e328a21bcf4a2359fe7ed615e1dc562073d01c8723c45cb7b724ffe",
        format: EngineFormat::TarGz,
        sources: &[
            EngineSource {
                region: "intl",
                url: "https://github.com/0xShug0/audio.cpp/releases/download/v0.9.6/audio-v0.9.6-bin-ubuntu-x64-cuda12.8-colab.tar.gz",
            },
            EngineSource {
                region: "cn",
                url: "https://modelscope.cn/models/ailm32442/audiocpp-assets/resolve/master/audio-v0.9.6-bin-ubuntu-x64-cuda12.8-colab.tar.gz",
            },
        ],
    },
    EngineArchive {
        file: "audio-v0.9.6-cudart-ubuntu-x64-cuda12.8.tar.gz",
        bytes: 787_013_494,
        sha256: "5a1ce16249114ef8d15ba3871fe5c7e1935354f21577e8a01de1a2286c026320",
        format: EngineFormat::TarGz,
        sources: &[
            EngineSource {
                region: "intl",
                url: "https://github.com/0xShug0/audio.cpp/releases/download/v0.9.6/audio-v0.9.6-cudart-ubuntu-x64-cuda12.8.tar.gz",
            },
            EngineSource {
                region: "cn",
                url: "https://modelscope.cn/models/ailm32442/audiocpp-assets/resolve/master/audio-v0.9.6-cudart-ubuntu-x64-cuda12.8.tar.gz",
            },
        ],
    },
    // Intel Mac：官方有 x64 的 Metal 包，只是以前没接进清单。
    EngineArchive {
        file: "audio-v0.9.6-bin-macos-x64-metal.tar.gz",
        bytes: 43_083_262,
        sha256: "a3e082a554a0e2752aabb610dcd30971a4bd1145d5db1e6e41b9f03e26f58c82",
        format: EngineFormat::TarGz,
        sources: &[
            EngineSource {
                region: "intl",
                url: "https://github.com/0xShug0/audio.cpp/releases/download/v0.9.6/audio-v0.9.6-bin-macos-x64-metal.tar.gz",
            },
            EngineSource {
                region: "cn",
                url: "https://modelscope.cn/models/ailm32442/audiocpp-assets/resolve/master/audio-v0.9.6-bin-macos-x64-metal.tar.gz",
            },
        ],
    },
    // ROCm 是上游的 test 构建：包内自带 HIP 运行库（Windows 侧是 amdhip64_7 / amd_comgr）。
    EngineArchive {
        file: "audio-v0.9.6-bin-windows-x64-rocm10.0.0-test.zip",
        bytes: 288_330_761,
        sha256: "0575258ef29e6e5720755eb19a990357cf93b724e745e0e8eea3d5809297e3ac",
        format: EngineFormat::Zip,
        sources: &[
            EngineSource {
                region: "intl",
                url: "https://github.com/0xShug0/audio.cpp/releases/download/v0.9.6/audio-v0.9.6-bin-windows-x64-rocm10.0.0-test.zip",
            },
            EngineSource {
                region: "cn",
                url: "https://modelscope.cn/models/ailm32442/audiocpp-assets/resolve/master/audio-v0.9.6-bin-windows-x64-rocm10.0.0-test.zip",
            },
        ],
    },
    EngineArchive {
        file: "audio-v0.9.6-bin-ubuntu-x64-rocm10.0.0-test.tar.gz",
        bytes: 707_529_773,
        sha256: "0843c205f7d32701d156e48d597cf89e546738abebd9d183591507db36f19467",
        format: EngineFormat::TarGz,
        sources: &[
            EngineSource {
                region: "intl",
                url: "https://github.com/0xShug0/audio.cpp/releases/download/v0.9.6/audio-v0.9.6-bin-ubuntu-x64-rocm10.0.0-test.tar.gz",
            },
            EngineSource {
                region: "cn",
                url: "https://modelscope.cn/models/ailm32442/audiocpp-assets/resolve/master/audio-v0.9.6-bin-ubuntu-x64-rocm10.0.0-test.tar.gz",
            },
        ],
    },
];

/// 按文件名找归档。
pub fn archive(file: &str) -> Option<&'static EngineArchive> {
    ARCHIVES.iter().find(|a| a.file == file)
}

// ---------------------------------------------------------------------------
// 后端
// ---------------------------------------------------------------------------

/// 公用的那几个文件说明：服务端程序 + 模型规格（当前只带 YuE2 的 `yue2.json`），**每个后端都带一份**。

const CUDA12_BIN: EnginePart = EnginePart {
    archive: "audio-v0.9.6-bin-windows-x64-cuda12.4.zip",
    files: &[
        fi("audiocpp_server.exe", "audiocpp_server.exe"),
        fi("model_specs/yue2.json", "model_specs/yue2.json"),
        fi("ggml.dll", "ggml.dll"),
        fi("ggml-base.dll", "ggml-base.dll"),
        fi("ggml-cpu-x64.dll", "ggml-cpu-x64.dll"),
        fi("ggml-cpu-sse42.dll", "ggml-cpu-sse42.dll"),
        fi("ggml-cpu-sandybridge.dll", "ggml-cpu-sandybridge.dll"),
        fi("ggml-cpu-haswell.dll", "ggml-cpu-haswell.dll"),
        fi("ggml-cpu-skylakex.dll", "ggml-cpu-skylakex.dll"),
        fi("ggml-cpu-cannonlake.dll", "ggml-cpu-cannonlake.dll"),
        fi("ggml-cpu-icelake.dll", "ggml-cpu-icelake.dll"),
        fi("ggml-cpu-cascadelake.dll", "ggml-cpu-cascadelake.dll"),
        fi("ggml-cpu-alderlake.dll", "ggml-cpu-alderlake.dll"),
        fi("ggml-cuda.dll", "ggml-cuda.dll"),
        fi("msvcp140.dll", "msvcp140.dll"),
        fi("msvcp140_1.dll", "msvcp140_1.dll"),
        fi("msvcp140_2.dll", "msvcp140_2.dll"),
        fi("msvcp140_atomic_wait.dll", "msvcp140_atomic_wait.dll"),
        fi("msvcp140_codecvt_ids.dll", "msvcp140_codecvt_ids.dll"),
        fi("vcruntime140.dll", "vcruntime140.dll"),
        fi("vcruntime140_1.dll", "vcruntime140_1.dll"),
        fi("vcruntime140_threads.dll", "vcruntime140_threads.dll"),
    ],
};

const CUDA13_BIN: EnginePart = EnginePart {
    archive: "audio-v0.9.6-bin-windows-x64-cuda13.3.zip",
    files: &[
        fi("audiocpp_server.exe", "audiocpp_server.exe"),
        fi("model_specs/yue2.json", "model_specs/yue2.json"),
        fi("ggml.dll", "ggml.dll"),
        fi("ggml-base.dll", "ggml-base.dll"),
        fi("ggml-cpu-x64.dll", "ggml-cpu-x64.dll"),
        fi("ggml-cpu-sse42.dll", "ggml-cpu-sse42.dll"),
        fi("ggml-cpu-sandybridge.dll", "ggml-cpu-sandybridge.dll"),
        fi("ggml-cpu-haswell.dll", "ggml-cpu-haswell.dll"),
        fi("ggml-cpu-skylakex.dll", "ggml-cpu-skylakex.dll"),
        fi("ggml-cpu-cannonlake.dll", "ggml-cpu-cannonlake.dll"),
        fi("ggml-cpu-icelake.dll", "ggml-cpu-icelake.dll"),
        fi("ggml-cpu-cascadelake.dll", "ggml-cpu-cascadelake.dll"),
        fi("ggml-cpu-alderlake.dll", "ggml-cpu-alderlake.dll"),
        fi("ggml-cuda.dll", "ggml-cuda.dll"),
        fi("msvcp140.dll", "msvcp140.dll"),
        fi("msvcp140_1.dll", "msvcp140_1.dll"),
        fi("msvcp140_2.dll", "msvcp140_2.dll"),
        fi("msvcp140_atomic_wait.dll", "msvcp140_atomic_wait.dll"),
        fi("msvcp140_codecvt_ids.dll", "msvcp140_codecvt_ids.dll"),
        fi("vcruntime140.dll", "vcruntime140.dll"),
        fi("vcruntime140_1.dll", "vcruntime140_1.dll"),
        fi("vcruntime140_threads.dll", "vcruntime140_threads.dll"),
    ],
};

const CUDA12_RUNTIME: EnginePart = EnginePart {
    archive: "audio-v0.9.6-cudart-windows-x64-cuda12.4.zip",
    files: &[
        fi("cudart64_12.dll", "cudart64_12.dll"),
        fi("cublas64_12.dll", "cublas64_12.dll"),
        fi("cublasLt64_12.dll", "cublasLt64_12.dll"),
        fi("cufft64_11.dll", "cufft64_11.dll"),
    ],
};

const CUDA13_RUNTIME: EnginePart = EnginePart {
    archive: "audio-v0.9.6-cudart-windows-x64-cuda13.3.zip",
    files: &[
        fi("cudart64_13.dll", "cudart64_13.dll"),
        fi("cublas64_13.dll", "cublas64_13.dll"),
        fi("cublasLt64_13.dll", "cublasLt64_13.dll"),
        fi("cufft64_12.dll", "cufft64_12.dll"),
    ],
};

/// 清单常量里的简写。
const fn fi(inner: &'static str, dest: &'static str) -> EngineFile {
    EngineFile { inner, dest }
}

const WINDOWS_CPU: EnginePack = EnginePack {
    id: "audiocpp-cpu",
    label: "audio.cpp 引擎 · CPU",
    note: "通用音频引擎（音乐 / TTS / ASR…）；纯 CPU，任何机器都能跑，慢但不用显卡",
    device: "cpu",
    core: true,
    parts: &[EnginePart {
        archive: "audio-v0.9.6-bin-windows-x64-cpu-portable.zip",
        files: &[
            fi("audiocpp_server.exe", "audiocpp_server.exe"),
            fi("model_specs/yue2.json", "model_specs/yue2.json"),
            fi("msvcp140.dll", "msvcp140.dll"),
            fi("msvcp140_1.dll", "msvcp140_1.dll"),
            fi("msvcp140_2.dll", "msvcp140_2.dll"),
            fi("msvcp140_atomic_wait.dll", "msvcp140_atomic_wait.dll"),
            fi("msvcp140_codecvt_ids.dll", "msvcp140_codecvt_ids.dll"),
            fi("vcruntime140.dll", "vcruntime140.dll"),
            fi("vcruntime140_1.dll", "vcruntime140_1.dll"),
            fi("vcruntime140_threads.dll", "vcruntime140_threads.dll"),
            fi("vcomp140.dll", "vcomp140.dll"),
        ],
    }],
};

const WINDOWS_VULKAN: EnginePack = EnginePack {
    id: "audiocpp-vulkan",
    label: "audio.cpp 引擎 · Vulkan",
    note: "通用音频引擎；任意 GPU（NVIDIA / AMD / Intel），驱动需带 Vulkan 1.2",
    device: "vulkan",
    core: false,
    parts: &[EnginePart {
        archive: "audio-v0.9.6-bin-windows-x64-vulkan-portable.zip",
        files: &[
            fi("audiocpp_server.exe", "audiocpp_server.exe"),
            fi("model_specs/yue2.json", "model_specs/yue2.json"),
            fi("msvcp140.dll", "msvcp140.dll"),
            fi("msvcp140_1.dll", "msvcp140_1.dll"),
            fi("msvcp140_2.dll", "msvcp140_2.dll"),
            fi("msvcp140_atomic_wait.dll", "msvcp140_atomic_wait.dll"),
            fi("msvcp140_codecvt_ids.dll", "msvcp140_codecvt_ids.dll"),
            fi("vcruntime140.dll", "vcruntime140.dll"),
            fi("vcruntime140_1.dll", "vcruntime140_1.dll"),
            fi("vcruntime140_threads.dll", "vcruntime140_threads.dll"),
            fi("vcomp140.dll", "vcomp140.dll"),
        ],
    }],
};

const WINDOWS_CUDA12: EnginePack = EnginePack {
    id: "audiocpp-cuda12",
    label: "audio.cpp 引擎 · CUDA 12",
    note: "通用音频引擎；NVIDIA 老卡 / 老驱动（GTX 900/10、V100、驱动 < 580）",
    device: "cuda12",
    core: false,
    parts: &[CUDA12_BIN, CUDA12_RUNTIME],
};

const WINDOWS_CUDA13: EnginePack = EnginePack {
    id: "audiocpp-cuda13",
    label: "audio.cpp 引擎 · CUDA 13",
    note: "通用音频引擎；NVIDIA 新卡（RTX 40/50、驱动 580+），最快",
    device: "cuda13",
    core: false,
    parts: &[CUDA13_BIN, CUDA13_RUNTIME],
};

const WINDOWS: &[EnginePack] = &[
    WINDOWS_CPU,
    WINDOWS_VULKAN,
    WINDOWS_CUDA12,
    WINDOWS_CUDA13,
    WINDOWS_ROCM,
];

const WINDOWS_ROCM: EnginePack = EnginePack {
    id: "audiocpp-rocm",
    label: "audio.cpp 引擎 · ROCm（AMD）",
    note: "通用音频引擎；AMD 显卡 + HIP 运行库（包内自带，约 0.3 GB）。上游标为 test 构建，遇到问题退回 Vulkan",
    device: "rocm",
    core: false,
    parts: &[EnginePart {
        archive: "audio-v0.9.6-bin-windows-x64-rocm10.0.0-test.zip",
        files: &[
            fi("audiocpp_server.exe", "audiocpp_server.exe"),
            fi("model_specs/yue2.json", "model_specs/yue2.json"),
            fi("ggml.dll", "ggml.dll"),
            fi("ggml-base.dll", "ggml-base.dll"),
            fi("ggml-hip.dll", "ggml-hip.dll"),
            fi("ggml-cpu-x64.dll", "ggml-cpu-x64.dll"),
            fi("ggml-cpu-sse42.dll", "ggml-cpu-sse42.dll"),
            fi("ggml-cpu-sandybridge.dll", "ggml-cpu-sandybridge.dll"),
            fi("ggml-cpu-haswell.dll", "ggml-cpu-haswell.dll"),
            fi("ggml-cpu-skylakex.dll", "ggml-cpu-skylakex.dll"),
            fi("ggml-cpu-cannonlake.dll", "ggml-cpu-cannonlake.dll"),
            fi("ggml-cpu-icelake.dll", "ggml-cpu-icelake.dll"),
            fi("ggml-cpu-cascadelake.dll", "ggml-cpu-cascadelake.dll"),
            fi("ggml-cpu-alderlake.dll", "ggml-cpu-alderlake.dll"),
            fi("ggml-cpu-cooperlake.dll", "ggml-cpu-cooperlake.dll"),
            fi("ggml-cpu-ivybridge.dll", "ggml-cpu-ivybridge.dll"),
            fi("ggml-cpu-piledriver.dll", "ggml-cpu-piledriver.dll"),
            fi("ggml-cpu-sapphirerapids.dll", "ggml-cpu-sapphirerapids.dll"),
            fi("ggml-cpu-zen4.dll", "ggml-cpu-zen4.dll"),
            // ROCm 运行时：AMD 的 HIP / 代码对象管理器，官方把这个包做成自包含的。
            fi("amdhip64_7.dll", "amdhip64_7.dll"),
            fi("amd_comgr.dll", "amd_comgr.dll"),
            fi("rocm_kpack.dll", "rocm_kpack.dll"),
            fi("msvcp140.dll", "msvcp140.dll"),
            fi("msvcp140_1.dll", "msvcp140_1.dll"),
            fi("msvcp140_2.dll", "msvcp140_2.dll"),
            fi("msvcp140_atomic_wait.dll", "msvcp140_atomic_wait.dll"),
            fi("msvcp140_codecvt_ids.dll", "msvcp140_codecvt_ids.dll"),
            fi("vcruntime140.dll", "vcruntime140.dll"),
            fi("vcruntime140_1.dll", "vcruntime140_1.dll"),
            fi("vcruntime140_threads.dll", "vcruntime140_threads.dll"),
        ],
    }],
};

const MACOS_ARM64_FILES: &[EngineFile] = &[
    fi("audiocpp_server", "audiocpp_server"),
    fi("model_specs/yue2.json", "model_specs/yue2.json"),
];

const LINUX_CPU_FILES: &[EngineFile] = &[
    fi("audiocpp_server", "audiocpp_server"),
    fi("model_specs/yue2.json", "model_specs/yue2.json"),
    fi("libggml.so", "libggml.so"),
    fi("libggml.so.0", "libggml.so.0"),
    fi("libggml.so.0.12.0", "libggml.so.0.12.0"),
    fi("libggml-base.so", "libggml-base.so"),
    fi("libggml-base.so.0", "libggml-base.so.0"),
    fi("libggml-base.so.0.12.0", "libggml-base.so.0.12.0"),
    fi("libggml-cpu-alderlake.so", "libggml-cpu-alderlake.so"),
    fi("libggml-cpu-cannonlake.so", "libggml-cpu-cannonlake.so"),
    fi("libggml-cpu-cascadelake.so", "libggml-cpu-cascadelake.so"),
    fi("libggml-cpu-cooperlake.so", "libggml-cpu-cooperlake.so"),
    fi("libggml-cpu-haswell.so", "libggml-cpu-haswell.so"),
    fi("libggml-cpu-icelake.so", "libggml-cpu-icelake.so"),
    fi("libggml-cpu-ivybridge.so", "libggml-cpu-ivybridge.so"),
    fi("libggml-cpu-piledriver.so", "libggml-cpu-piledriver.so"),
    fi("libggml-cpu-sandybridge.so", "libggml-cpu-sandybridge.so"),
    fi("libggml-cpu-sapphirerapids.so", "libggml-cpu-sapphirerapids.so"),
    fi("libggml-cpu-skylakex.so", "libggml-cpu-skylakex.so"),
    fi("libggml-cpu-sse42.so", "libggml-cpu-sse42.so"),
    fi("libggml-cpu-x64.so", "libggml-cpu-x64.so"),
    fi("libggml-cpu-zen4.so", "libggml-cpu-zen4.so"),
];

const LINUX_VULKAN_FILES: &[EngineFile] = &[
    fi("audiocpp_server", "audiocpp_server"),
    fi("model_specs/yue2.json", "model_specs/yue2.json"),
    fi("libggml.so", "libggml.so"),
    fi("libggml.so.0", "libggml.so.0"),
    fi("libggml.so.0.12.0", "libggml.so.0.12.0"),
    fi("libggml-base.so", "libggml-base.so"),
    fi("libggml-base.so.0", "libggml-base.so.0"),
    fi("libggml-base.so.0.12.0", "libggml-base.so.0.12.0"),
    fi("libggml-cpu-alderlake.so", "libggml-cpu-alderlake.so"),
    fi("libggml-cpu-cannonlake.so", "libggml-cpu-cannonlake.so"),
    fi("libggml-cpu-cascadelake.so", "libggml-cpu-cascadelake.so"),
    fi("libggml-cpu-cooperlake.so", "libggml-cpu-cooperlake.so"),
    fi("libggml-cpu-haswell.so", "libggml-cpu-haswell.so"),
    fi("libggml-cpu-icelake.so", "libggml-cpu-icelake.so"),
    fi("libggml-cpu-ivybridge.so", "libggml-cpu-ivybridge.so"),
    fi("libggml-cpu-piledriver.so", "libggml-cpu-piledriver.so"),
    fi("libggml-cpu-sandybridge.so", "libggml-cpu-sandybridge.so"),
    fi("libggml-cpu-sapphirerapids.so", "libggml-cpu-sapphirerapids.so"),
    fi("libggml-cpu-skylakex.so", "libggml-cpu-skylakex.so"),
    fi("libggml-cpu-sse42.so", "libggml-cpu-sse42.so"),
    fi("libggml-cpu-x64.so", "libggml-cpu-x64.so"),
    fi("libggml-cpu-zen4.so", "libggml-cpu-zen4.so"),
    fi("libggml-vulkan.so", "libggml-vulkan.so"),
];

const LINUX_CUDA12_BIN_FILES: &[EngineFile] = &[
    fi("audiocpp_server", "audiocpp_server"),
    fi("model_specs/yue2.json", "model_specs/yue2.json"),
];

const LINUX_CUDA12_LIB_FILES: &[EngineFile] = &[
    fi("libcudart.so.12", "libcudart.so.12"),
    fi("libcublas.so.12", "libcublas.so.12"),
    fi("libcublasLt.so.12", "libcublasLt.so.12"),
    fi("libcufft.so.11", "libcufft.so.11"),
];

const MACOS_METAL: EnginePack = EnginePack {
    id: "audiocpp-metal",
    label: "audio.cpp 引擎 · Metal",
    note: "Apple Silicon（Metal）；写歌等音频模型，Mac 上的默认后端",
    device: "metal",
    core: true,
    parts: &[EnginePart {
        archive: "audio-v0.9.6-bin-macos-arm64-metal.tar.gz",
        files: MACOS_ARM64_FILES,
    }],
};

const LINUX_CPU: EnginePack = EnginePack {
    id: "audiocpp-cpu",
    label: "audio.cpp 引擎 · CPU（Linux）",
    note: "通用音频引擎；纯 CPU，任何 Linux 机器都能跑",
    device: "cpu",
    core: true,
    parts: &[EnginePart {
        archive: "audio-v0.9.6-bin-ubuntu-x64-cpu-portable.tar.gz",
        files: LINUX_CPU_FILES,
    }],
};

const LINUX_VULKAN: EnginePack = EnginePack {
    id: "audiocpp-vulkan",
    label: "audio.cpp 引擎 · Vulkan（Linux）",
    note: "通用音频引擎；NVIDIA / AMD / Intel 的 Vulkan 1.2 驱动",
    device: "vulkan",
    core: false,
    parts: &[EnginePart {
        archive: "audio-v0.9.6-bin-ubuntu-x64-vulkan-portable.tar.gz",
        files: LINUX_VULKAN_FILES,
    }],
};

const LINUX_CUDA12: EnginePack = EnginePack {
    id: "audiocpp-cuda12",
    label: "audio.cpp 引擎 · CUDA 12（Linux）",
    note: "通用音频引擎；NVIDIA 显卡 + 自带 CUDA 12.8 运行库（约 1.0 GB）",
    device: "cuda12",
    core: false,
    parts: &[
        EnginePart {
            archive: "audio-v0.9.6-bin-ubuntu-x64-cuda12.8-colab.tar.gz",
            files: LINUX_CUDA12_BIN_FILES,
        },
        EnginePart {
            archive: "audio-v0.9.6-cudart-ubuntu-x64-cuda12.8.tar.gz",
            files: LINUX_CUDA12_LIB_FILES,
        },
    ],
};

const MACOS_ARM64: &[EnginePack] = &[MACOS_METAL];

/// Intel Mac：官方同样发了 x64 的 Metal 包（包内结构与 arm64 一致）。
const MACOS_X64_METAL: EnginePack = EnginePack {
    id: "audiocpp-metal",
    label: "audio.cpp 引擎 · Metal（Intel Mac）",
    note: "Intel Mac（Metal）；写歌等音频模型，Mac 上的默认后端",
    device: "metal",
    core: true,
    parts: &[EnginePart {
        archive: "audio-v0.9.6-bin-macos-x64-metal.tar.gz",
        files: MACOS_ARM64_FILES,
    }],
};

const MACOS_X64: &[EnginePack] = &[MACOS_X64_METAL];

const LINUX_ROCM: EnginePack = EnginePack {
    id: "audiocpp-rocm",
    label: "audio.cpp 引擎 · ROCm（AMD / Linux）",
    note: "通用音频引擎；AMD 显卡 + ROCm 驱动（包内是静态链接的 HIP 构建，约 0.7 GB）。上游标为 test 构建",
    device: "rocm",
    core: false,
    parts: &[EnginePart {
        archive: "audio-v0.9.6-bin-ubuntu-x64-rocm10.0.0-test.tar.gz",
        files: &[
            fi("audiocpp_server", "audiocpp_server"),
            fi("model_specs/yue2.json", "model_specs/yue2.json"),
        ],
    }],
};

const LINUX: &[EnginePack] = &[LINUX_CPU, LINUX_VULKAN, LINUX_CUDA12, LINUX_ROCM];

/// 本机平台上的引擎后端。
///
/// Windows x64：CPU / Vulkan / CUDA 12 / CUDA 13 / ROCm；
/// macOS（arm64 与 x64）：Metal；Linux x64：CPU / Vulkan / CUDA 12 / ROCm。
pub fn packs(os: &str, arch: &str) -> &'static [EnginePack] {
    match (os, arch) {
        ("windows", "x86_64") => WINDOWS,
        ("macos", "aarch64") => MACOS_ARM64,
        ("macos", "x86_64") => MACOS_X64,
        ("linux", "x86_64") => LINUX,
        _ => &[],
    }
}

/// 本机平台的清单。
fn host_packs() -> &'static [EnginePack] {
    packs(std::env::consts::OS, std::env::consts::ARCH)
}

/// 按 id 找一份后端（只在本机平台的清单里找）。
pub fn pack(id: &str) -> Option<&'static EnginePack> {
    host_packs().iter().find(|p| p.id == id)
}

/// 按设备名找一份后端（只在本机平台的清单里找）。
pub fn for_device(device: &str) -> Option<&'static EnginePack> {
    host_packs().iter().find(|p| p.device == device)
}

/// 引擎根目录（全部后端共用；由宿主用 [`set_root`] 指到应用配置目录）。
static ROOT: OnceLock<PathBuf> = OnceLock::new();

fn root() -> PathBuf {
    ROOT.get()
        .cloned()
        .unwrap_or_else(|| std::env::temp_dir().join("ai-daw-audiocpp"))
}

/// 启动时调用：把应用配置目录交给清单（`<config>/runtime/audiocpp`）。
pub fn set_root(path: PathBuf) {
    let _ = ROOT.set(path);
}

/// 引擎根目录。
pub fn dir() -> PathBuf {
    root()
}

/// 一份后端的目录（`<root>/<device>`）。
pub fn dir_of(pack: &EnginePack) -> PathBuf {
    root().join(pack.device)
}

/// 服务端程序的完整路径。
pub fn executable(pack: &EnginePack) -> PathBuf {
    let name = if cfg!(target_os = "windows") {
        "audiocpp_server.exe"
    } else {
        "audiocpp_server"
    };
    dir_of(pack).join(name)
}

/// 本仓库钉的 audio.cpp 发布版本。
///
/// 归档文件名里都带它（`audio-v0.9.6-…`），但装好的目录里只有 `audiocpp_server.exe`
/// 与几个 dll，文件名不带版本。所以：安装完成时写一个 `VERSION` 标记文件；对**老安装**
/// （没有标记）不硬判「未安装」——那样用户每换一次版本都要重下几百 MB，而磁盘上那份
/// 其实能跑旧家族。版本对不对交给 [`adopt_version`] 探测二进制自愈、由调用方按家族要求。
pub const VERSION: &str = "v0.9.6";

/// 版本标记文件名（后端目录下）。
const VERSION_MARKER: &str = "VERSION";

/// 某个后端目录里的版本标记路径。
pub fn version_marker(pack: &EnginePack) -> PathBuf {
    dir_of(pack).join(VERSION_MARKER)
}

/// 把版本标记写进后端目录（安装完成后调用）。
pub fn write_version(pack: &EnginePack) -> Result<(), String> {
    std::fs::write(version_marker(pack), VERSION)
        .map_err(|e| format!("写版本标记失败：{e}"))
}

/// 一份后端是否就位（**清单里每个文件都在**）。
///
/// 只看文件、不看版本标记：老安装不该被当成「没装」而逼着重下。需要新引擎的家族
/// 在启动前用 [`adopt_version`] / [`marked_version`] 单独校验。
pub fn installed(pack: &EnginePack) -> bool {
    pack.missing().is_empty()
}

/// 版本标记里记的版本；没有标记（老安装 / 手动拷贝）返回 `None`。
pub fn marked_version(pack: &EnginePack) -> Option<String> {
    std::fs::read_to_string(version_marker(pack))
        .ok()
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
}

/// 版本标记是否等于 [`VERSION`]。
pub fn current_version(pack: &EnginePack) -> bool {
    marked_version(pack).as_deref() == Some(VERSION)
}

/// 装好了、但版本不是 [`VERSION`]（例如 v0.9.3 装的 CPU 包）。
///
/// 与「没装」分开：界面据此给「更新引擎」而不是「下载引擎」，也不会把用户已有的一份
/// 说成不存在。版本靠 [`adopt_version`] 判断（0.9.6 丢标记的安装会自愈成 false）。
pub fn needs_update(pack: &EnginePack) -> bool {
    installed(pack)
        && adopt_version(pack)
            .map(|version| version != VERSION)
            .unwrap_or(false)
}

/// 把 `audiocpp_server --version` 的输出解析成 `v0.9.6` 这种版本号。
///
/// 输出形如：
/// ```text
/// audio.cpp 0.9.6
/// git: 04a37f2e 2026-11-21
/// ```
/// 第一行是唯一的版本来源；解析不出来就返回 `None`（调用方按「未知」处理）。
fn parse_version(output: &str) -> Option<String> {
    let first = output.lines().next()?.trim();
    let number = first.split_whitespace().last()?;
    if number.is_empty() || !number.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    Some(format!("v{number}"))
}

/// 二进制自己的版本（`--version` 探测，按目录缓存：探测要起一次进程，别每次状态刷新都跑）。
pub fn binary_version(pack: &EnginePack) -> Option<String> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, Option<String>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let key = dir_of(pack);
    if let Some(hit) = cache.lock().unwrap().get(&key) {
        return hit.clone();
    }
    let exe = executable(pack);
    let probed = if exe.is_file() {
        Command::new(&exe)
            .current_dir(&key)
            .arg("--version")
            .output()
            .ok()
            .and_then(|out| {
                let text = String::from_utf8_lossy(&out.stdout).into_owned();
                parse_version(&text)
            })
    } else {
        None
    };
    cache.lock().unwrap().insert(key, probed.clone());
    probed
}

/// 这个后端实际能跑的版本：标记优先，没有标记就探测二进制，**对得上就补写标记**自愈。
///
/// 返回 `Some("v0.9.3")` 表示「装的是旧版」——调用方据此决定能不能跑新家族；
/// 返回 `None` 表示版本不明（文件缺 / 探测失败）。
pub fn adopt_version(pack: &EnginePack) -> Option<String> {
    if let Some(marked) = marked_version(pack) {
        return Some(marked);
    }
    let probed = binary_version(pack)?;
    if probed == VERSION {
        // 自愈：0.9.6 的安装丢了标记文件（或从旧目录继承），补上，别让用户重下几百 MB。
        let _ = write_version(pack);
    }
    Some(probed)
}

/// SheetSage2 的模型规格（**编译期内嵌**）。
///
/// 发布包里其实带着这份 `model_specs/sheetsage2.json`，但老安装只解出了 `yue2.json`，
/// 而且我们不想把「装好没装好」的判定绑在它身上（少一个文件就整包算没装，太重）。
/// 所以转谱前**按需写进去**：既修好老安装，也让新装的行为与发布包无关。
pub const SHEETSAGE2_SPEC: &str = include_str!("model_specs/sheetsage2.json");

/// 确保后端目录里有 SheetSage2 的规格文件（缺了才写）。
pub fn ensure_sheetsage2_spec(pack: &EnginePack) -> Result<PathBuf, String> {
    let dir = dir_of(pack).join("model_specs");
    std::fs::create_dir_all(&dir).map_err(|e| format!("建 model_specs 失败：{e}"))?;
    let path = dir.join("sheetsage2.json");
    if !path.is_file() {
        std::fs::write(&path, SHEETSAGE2_SPEC)
            .map_err(|e| format!("写 sheetsage2.json 失败：{e}"))?;
    }
    Ok(path)
}

/// ASR 抓歌词用的两个模型族（`family` → 规格文件，**编译期内嵌**）。
///
/// 和 SheetSage2 同一个理由：老安装的 `model_specs/` 里没有它们，跑之前按需补齐。
pub const ASR_SPECS: &[(&str, &str)] = &[
    ("qwen3_asr", include_str!("model_specs/qwen3_asr.json")),
    ("crisperwhisper", include_str!("model_specs/crisperwhisper.json")),
];

/// 确保后端目录里有这个 ASR 族的规格文件（**每次都刷新**：规格是我们自己维护的）。
pub fn ensure_asr_spec(pack: &EnginePack, family: &str) -> Result<PathBuf, String> {
    let Some((_, body)) = ASR_SPECS.iter().find(|(name, _)| *name == family) else {
        return Err(format!("没有 {family} 的模型规格"));
    };
    let dir = dir_of(pack).join("model_specs");
    std::fs::create_dir_all(&dir).map_err(|e| format!("建 model_specs 失败：{e}"))?;
    let path = dir.join(format!("{family}.json"));
    std::fs::write(&path, body).map_err(|e| format!("写 {family}.json 失败：{e}"))?;
    Ok(path)
}

/// 有没有任意一份后端能跑。
pub fn ready() -> bool {
    host_packs().iter().any(installed)
}

/// 音乐生成各家族的模型规格（**编译期内嵌**）。
///
/// 与 SheetSage2 / ASR 同一套理由：发布包的 `model_specs/` 只在安装时解出 `yue2.json`，
/// 老安装更没有新家族的规格。跑之前按需写进去，装好的判定不受它影响。
///
/// 只放「本仓库会用到」的家族；`ace_step` / `yue2` 的规格由安装包自带（老安装也有），
/// 不重复内嵌。规格内容取自 audio.cpp v0.9.6 的发布包，别手改——它是引擎侧的契约。
pub const MUSIC_SPECS: &[(&str, &str)] = &[
    ("heartmula", include_str!("model_specs/heartmula.json")),
    ("minimax_music3", include_str!("model_specs/minimax_music3.json")),
    ("stable_audio", include_str!("model_specs/stable_audio.json")),
    (
        "magenta_realtime_2",
        include_str!("model_specs/magenta_realtime_2.json"),
    ),
    ("mulacover", include_str!("model_specs/mulacover.json")),
];

/// 确保后端目录里有这个家族的规格文件（**每次都刷新**：规格跟着引擎版本走）。
pub fn ensure_music_spec(pack: &EnginePack, family: &str) -> Result<PathBuf, String> {
    let Some((_, body)) = MUSIC_SPECS.iter().find(|(name, _)| *name == family) else {
        return Err(format!("没有 {family} 的模型规格"));
    };
    let dir = dir_of(pack).join("model_specs");
    std::fs::create_dir_all(&dir).map_err(|e| format!("建 model_specs 失败：{e}"))?;
    let path = dir.join(format!("{family}.json"));
    std::fs::write(&path, body).map_err(|e| format!("写 {family}.json 失败：{e}"))?;
    Ok(path)
}
/// 已经装好的 GPU 后端，按优先级排好（CUDA 13 / Metal → CUDA 12 → Vulkan）。
///
/// 只是「装了哪些」，选哪个由上层结合显卡决定（见 `src-tauri/src/yue.rs`）。
pub fn gpu_packs() -> Vec<&'static EnginePack> {
    let mut out: Vec<&'static EnginePack> =
        host_packs().iter().filter(|p| !p.core && installed(p)).collect();
    out.sort_by_key(|p| match p.device {
        "cuda13" | "metal" => 0,
        "cuda12" => 1,
        "vulkan" => 2,
        _ => 3,
    });
    out
}

/// 把一份后端的文件清掉（只删清单列出的文件，别动用户可能塞进来的东西）。
pub fn remove(pack: &EnginePack) -> Result<(), String> {
    let dir = dir_of(pack);
    for file in pack.files() {
        let path = dir.join(file.dest);
        if path.exists() {
            std::fs::remove_file(&path).map_err(|e| format!("删 {} 失败：{e}", path.display()))?;
        }
    }
    // 版本标记也要清：留着它，下次 `installed` 会因为文件缺失而判否，但标记成了孤儿。
    let marker = version_marker(pack);
    if marker.is_file() {
        let _ = std::fs::remove_file(&marker);
    }
    // 子目录（`model_specs/`）空了就收掉；目录空了再收一层。
    for sub in ["model_specs"] {
        let path = dir.join(sub);
        if path.is_dir() {
            let _ = std::fs::remove_dir(path);
        }
    }
    let _ = std::fs::remove_dir(&dir);
    Ok(())
}

/// 删除时顺便清掉空的父目录（`runtime/audiocpp` 保留，`preferred` / 日志在里面）。
pub fn prune_empty() {
    if let Ok(entries) = std::fs::read_dir(root()) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir()
                && std::fs::read_dir(&path)
                    .map(|mut d| d.next().is_none())
                    .unwrap_or(false)
            {
                let _ = std::fs::remove_dir(&path);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_packs_are_listed_and_unique() {
        let listed = packs("windows", "x86_64");
        assert_eq!(
            listed.len(),
            5,
            "Windows 应有 CPU / Vulkan / CUDA12 / CUDA13 / ROCm"
        );
        let mut ids = std::collections::HashSet::new();
        let mut devices = std::collections::HashSet::new();
        for pack in listed {
            assert!(ids.insert(pack.id), "重复 id：{}", pack.id);
            assert!(devices.insert(pack.device), "重复设备：{}", pack.device);
            assert!(!pack.files().is_empty(), "{} 没有文件", pack.id);
            for part in pack.parts {
                assert!(
                    archive(part.archive).is_some(),
                    "{} 的归档不在清单里：{}",
                    pack.id,
                    part.archive
                );
            }
            for file in pack.files() {
                assert!(!file.dest.starts_with('/'), "落地路径必须是相对的");
                assert!(!file.dest.contains(".."), "不许目录穿越");
            }
        }
        assert!(
            packs("macos", "aarch64").len() == 1,
            "macOS arm64 应有 Metal 包"
        );
        assert!(
            packs("macos", "x86_64").len() == 1,
            "Intel macOS 也该有 Metal 包"
        );
        assert!(
            packs("linux", "x86_64").len() == 4,
            "Linux 应有 CPU / Vulkan / CUDA12 / ROCm"
        );
        assert!(packs("linux", "aarch64").is_empty(), "Linux arm64 暂无引擎");
    }

    /// 每个后端都必须带上服务端程序与 YuE2 的模型规格——少了它们「装好了」也跑不起来。
    #[test]
    fn every_pack_can_actually_run_yue2() {
        let all = WINDOWS
            .iter()
            .chain(MACOS_ARM64)
            .chain(MACOS_X64)
            .chain(LINUX.iter());
        for pack in all {
            let dests: Vec<&str> = pack.files().iter().map(|f| f.dest).collect();
            assert!(
                dests.contains(&"audiocpp_server") || dests.contains(&"audiocpp_server.exe"),
                "{} 没有服务端",
                pack.id
            );
            assert!(
                dests.contains(&"model_specs/yue2.json"),
                "{} 没有 yue2 规格",
                pack.id
            );
        }
    }

    /// `--version` 的第一行是版本来源；解析不出那就是「未知」，别瞎猜。
    #[test]
    fn version_is_read_from_the_first_line() {
        assert_eq!(parse_version("audio.cpp 0.9.6\ngit: 04a37f2e\n"), Some("v0.9.6".into()));
        assert_eq!(parse_version("audio.cpp 0.9.3"), Some("v0.9.3".into()));
        assert_eq!(parse_version(""), None);
        assert_eq!(parse_version("something went wrong"), None);
    }

    /// 归档名 / 下载地址必须与 [`VERSION`] 同步：换版本时只改一半（比如升了 URL 忘了
    /// `VERSION`）会让安装标记与真实二进制对不上，比不升级更难排查。
    #[test]
    fn every_archive_carries_the_pinned_version() {
        for archive in ARCHIVES {
            assert!(
                archive.file.contains(VERSION),
                "{} 不带版本 {}",
                archive.file,
                VERSION
            );
            for source in archive.sources {
                assert!(
                    source.url.contains(VERSION),
                    "{} 的下载源没跟着版本走：{}",
                    archive.file,
                    source.url
                );
            }
        }
    }

    #[test]
    fn sizes_and_hashes_are_pinned() {
        for archive in ARCHIVES {
            assert_eq!(
                archive.sha256.len(),
                64,
                "{} 的 sha256 不像话",
                archive.file
            );
            assert!(archive.bytes > 1_000_000, "{} 太小了吧", archive.file);
            assert!(!archive.sources.is_empty());
        }
        // CPU 是唯一「什么卡都能跑」的兜底，必须标 core（Windows 那份是 35 MB）。
        let cpu = packs("windows", "x86_64")
            .iter()
            .find(|pack| pack.id == "audiocpp-cpu")
            .expect("缺 Windows CPU 包");
        assert!(cpu.core);
        assert_eq!(cpu.bytes(), 35_202_438);
    }

    /// 六个归档都必须国内外双源：国际 GitHub Releases、国内魔搭
    /// `ailm32442/audiocpp-assets`；国内地址必须指向同名文件（防复制粘贴串包）。
    #[test]
    fn every_archive_has_both_cn_and_intl_sources() {
        for archive in ARCHIVES {
            assert!(
                archive.sources.iter().any(|s| s.region == "intl"),
                "{} 缺国际源",
                archive.file
            );
            let cn = archive
                .sources
                .iter()
                .find(|s| s.region == "cn")
                .unwrap_or_else(|| panic!("{} 缺国内源", archive.file));
            assert!(
                cn.url.contains("modelscope.cn/models/ailm32442/audiocpp-assets/"),
                "{} 的国内源指错了仓库：{}",
                archive.file,
                cn.url
            );
            assert!(
                cn.url.ends_with(archive.file),
                "{} 的国内源文件名对不上：{}",
                archive.file,
                cn.url
            );
        }
    }

    #[test]
    fn gpu_packs_are_ordered_by_preference() {
        // 列表里 CUDA 13 在前、CUDA 12 次之，其它 GPU 后端（Vulkan / ROCm）排在后面。
        let order: Vec<u8> = WINDOWS
            .iter()
            .filter(|p| !p.core)
            .map(|p| match p.device {
                "cuda13" => 0,
                "cuda12" => 1,
                _ => 2,
            })
            .collect();
        assert_eq!(order[..3], [2, 1, 0]);
        assert!(order[3..].iter().all(|rank| *rank == 2));
        assert!(WINDOWS.iter().any(|p| p.device == "rocm"));
    }

    #[test]
    fn missing_lists_every_file_when_nothing_is_installed() {
        // 用一个不存在的目录：所有文件都应算「缺」——单文件 marker 的判定在这里会放过
        // 半截目录，所以必须逐文件数。
        let pack = packs("windows", "x86_64")
            .iter()
            .find(|pack| pack.id == "audiocpp-cpu")
            .unwrap();
        let dir = std::env::temp_dir().join("ai-daw-engine-missing-test-nonexistent");
        let missing = pack.missing_in(&dir);
        assert_eq!(missing.len(), pack.files().len());
        assert!(missing.contains(&"audiocpp_server.exe"));
        assert!(missing.contains(&"model_specs/yue2.json"));
    }

    /// 只解出一个 exe 的目录**不算装好**（这正是「半截图目录」那个 bug）。
    #[test]
    fn a_half_extracted_directory_is_not_installed() {
        let pack = packs("windows", "x86_64")
            .iter()
            .find(|pack| pack.id == "audiocpp-cpu")
            .unwrap();
        let dir = std::env::temp_dir().join("ai-daw-engine-half-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("model_specs")).unwrap();
        std::fs::write(dir.join("audiocpp_server.exe"), b"x").unwrap();

        let missing = pack.missing_in(&dir);
        assert_eq!(missing.len(), pack.files().len() - 1);
        assert!(!missing.contains(&"audiocpp_server.exe"));
        assert!(missing.contains(&"model_specs/yue2.json"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
