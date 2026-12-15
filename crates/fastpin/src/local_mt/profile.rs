//! 本地翻译的「模型档案」与运行时包：全部是编译期常量，下载、校验、
//! 拉起 llama-server、拼提示词、切块都只读这里。新增一档模型（P1b 的
//! Hy-MT3）= 新增一个 `ModelProfile` 常量 + 设置页一项，管线不用动。
//!
//! 纯数据，不依赖 Windows API，Linux harness 直接编译这个文件做单测。

pub use crate::sidecar::RemoteFile;

/// 提示词与请求方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TemplateMode {
    /// 自己拼与训练逐字节一致的提示词，走 llama-server `/completion`。
    RawQwen3,
    /// 用 GGUF 内置模板，走 `/v1/chat/completions`（P1b 的 Hy-MT3）。
    Jinja,
}

/// 采样参数。greedy = temperature 0 + top_k 1。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sampling {
    pub temperature: f32,
    pub top_k: u32,
    pub top_p: f32,
    pub repeat_penalty: f32,
}

pub const GREEDY: Sampling = Sampling {
    temperature: 0.0,
    top_k: 1,
    top_p: 1.0,
    repeat_penalty: 1.0,
};

/// 模型能翻的语言范围。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LangSupport {
    /// 只做简体中文 ⇄ 英文。
    ZhHansEn,
    /// 多语言（P1b）。
    Multi,
}

/// 一档本地翻译模型。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ModelProfile {
    /// 配置里存的档位 id，也是 `models\translate\<dir>` 的目录名来源。
    pub tier: &'static str,
    /// `<安装目录>\models\translate\<model_dir>`。
    pub model_dir: &'static str,
    /// 设置页显示名。
    pub label: &'static str,
    pub model: RemoteFile,
    pub template: TemplateMode,
    pub sampling: Sampling,
    /// 每块最多生成多少 token。
    pub max_output_tokens: u32,
    /// llama-server `-c`。必须显式给，不能用模型元数据里的默认值。
    pub context: u32,
    pub langs: LangSupport,
    /// 单块源文本的估算 token 上限，超过就再按句切。
    pub max_chunk_tokens: u32,
    /// 能否放到 GPU 上（Haidass fp16 会溢出成 NaN，只能 CPU）。
    pub gpu_ok: bool,
    /// 是否开放给设置页选择。两档均已开放（Haidass 轻量 / Hy-MT3 标准）。
    pub available: bool,
}

/// 轻量・仅中英：Haidass-Translate-143M（umeiko 的 Q8_0 + bf16 embedding）。
///
/// 来源与核实：`FastPin-本地翻译模型-HyMT3-方案.md` 1.5 节。文件大小与
/// SHA-256 来自 HF API 的 LFS oid，并在下载后实测一致。
pub const HAIDASS: ModelProfile = ModelProfile {
    tier: "lite",
    model_dir: "haidass-translate-143m",
    label: "轻量・仅中英（Haidass 143M，188 MB）",
    model: RemoteFile {
        file_name: "haidass-translate-143m-q8_0.gguf",
        size: 188_214_496,
        sha256: "37b8c73c9323fb17687ba286968e92f88387e659f5162526b03bf34b5f3fe990",
        urls: &[
            "https://huggingface.co/umeiko/Haidass-Translate-143M-GGUF/resolve/main/haidass-translate-143m-q8_0.gguf",
        ],
        range_prefix: false,
    },
    template: TemplateMode::RawQwen3,
    sampling: GREEDY,
    // 训练与 generation_config 都是 max_new_tokens=256。
    max_output_tokens: 256,
    // 模型 max_position_embeddings = 4096。
    context: 4096,
    langs: LangSupport::ZhHansEn,
    // 训练是句子级（2048 token 打包），单块控制在约 200 token。
    max_chunk_tokens: 200,
    gpu_ok: false,
    available: true,
};

/// 标准・多语言：Hy-MT3-1.8B Q8_0。走 GGUF 内置 chat template
/// （`/v1/chat/completions`），采样参数按官方 1.8B 推荐值。
pub const HY_MT3: ModelProfile = ModelProfile {
    tier: "standard",
    model_dir: "hy-mt3-1.8b",
    label: "标准・多语言（Hy-MT3 1.8B，1.9 GB）",
    model: RemoteFile {
        file_name: "Hy-MT3-1.8B-Q8_0.gguf",
        size: 1_908_528_448,
        sha256: "03e246991a57d31fe01ac203331e032eabd327ffd0098e570411b811f6119af8",
        urls: &[
            "https://huggingface.co/tencent/Hy-MT3-1.8B-GGUF/resolve/main/Hy-MT3-1.8B-Q8_0.gguf",
        ],
        range_prefix: false,
    },
    template: TemplateMode::Jinja,
    sampling: Sampling {
        temperature: 0.7,
        top_k: 20,
        top_p: 0.6,
        repeat_penalty: 1.05,
    },
    max_output_tokens: 4096,
    // 官方 max_context 8192：一块最多 1500 输入 + 4096 输出 token 要放得下。
    context: 8192,
    langs: LangSupport::Multi,
    max_chunk_tokens: 1500,
    gpu_ok: true,
    available: true,
};

pub const PROFILES: [ModelProfile; 2] = [HAIDASS, HY_MT3];

/// 按配置里的档位 id 找档案；未知值回落到轻量档（新字段默认值也是它）。
pub fn profile_for(tier: &str) -> &'static ModelProfile {
    PROFILES
        .iter()
        .find(|p| p.tier.eq_ignore_ascii_case(tier.trim()))
        .unwrap_or(&PROFILES[0])
}

/// llama.cpp Windows x64 CPU 预编译包，钉死一个上游 release。
///
/// b13043（2026-12-07，commit 6606b17dd）。大小与 SHA-256 与 GitHub release
/// API 的 `digest` 一致，并下载后实测。
pub const RUNTIME_VERSION: &str = "b13043";
pub const RUNTIME_ZIP: RemoteFile = RemoteFile {
    file_name: "llama-b13043-bin-win-cpu-x64.zip",
    size: 25_633_911,
    sha256: "cda6bd83045242f4d1490bc7ff7bf44720db61e71175d23a67c7a86cc5d57886",
    urls: &[
        "https://github.com/ggml-org/llama.cpp/releases/download/b13043/llama-b13043-bin-win-cpu-x64.zip",
    ],
    range_prefix: false,
};

/// 服务端可执行文件名（b13043 仍是独立的 `llama-server.exe` 薄壳 +
/// `llama-server-impl.dll`）。
pub const SERVER_EXE: &str = "llama-server.exe";

/// 从 zip 里只解出这些文件（23 个，解压后约 50 MB）。依赖链由 PE 导入表逐个确认：
/// llama-server.exe → llama-server-impl.dll → llama-common / mtmd / llama /
/// ggml / ggml-base → libomp；ggml-cpu-*.dll 是按 CPU 指令集运行时挑选的
/// 后端，全部保留。其余 CLI 工具、rpc、llama-connect 不要。
pub const RUNTIME_FILES: &[&str] = &[
    "llama-server.exe",
    "llama-server-impl.dll",
    "llama-common.dll",
    "llama.dll",
    "mtmd.dll",
    "ggml.dll",
    "ggml-base.dll",
    "libomp.dll",
    "LICENSE-LLVM-OpenMP",
    "ggml-cpu-alderlake.dll",
    "ggml-cpu-cannonlake.dll",
    "ggml-cpu-cascadelake.dll",
    "ggml-cpu-cooperlake.dll",
    "ggml-cpu-haswell.dll",
    "ggml-cpu-icelake.dll",
    "ggml-cpu-ivybridge.dll",
    "ggml-cpu-piledriver.dll",
    "ggml-cpu-sandybridge.dll",
    "ggml-cpu-sapphirerapids.dll",
    "ggml-cpu-skylakex.dll",
    "ggml-cpu-sse42.dll",
    "ggml-cpu-x64.dll",
    "ggml-cpu-zen4.dll",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_are_well_formed() {
        for p in PROFILES {
            assert_eq!(p.model.sha256.len(), 64, "{}", p.tier);
            assert!(
                p.model
                    .sha256
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            );
            assert!(p.model.size > 0);
            assert!(p.model.urls.iter().all(|u| u.starts_with("https://")));
            assert!(p.max_chunk_tokens < p.context);
            assert!(p.max_output_tokens <= p.context);
        }
        assert_eq!(RUNTIME_ZIP.sha256.len(), 64);
        assert!(RUNTIME_FILES.contains(&SERVER_EXE));
    }

    #[test]
    fn haidass_is_cpu_only_greedy_and_short() {
        const { assert!(!HAIDASS.gpu_ok) };
        assert_eq!(HAIDASS.sampling, GREEDY);
        assert_eq!(HAIDASS.max_output_tokens, 256);
        assert_eq!(HAIDASS.langs, LangSupport::ZhHansEn);
        const { assert!(HAIDASS.available) };
    }

    #[test]
    fn both_tiers_are_available_and_well_sized() {
        const { assert!(HAIDASS.available) };
        const { assert!(HY_MT3.available) };
        assert_eq!(HY_MT3.template, TemplateMode::Jinja);
        assert_eq!(HY_MT3.langs, LangSupport::Multi);
        assert_eq!(HY_MT3.context, 8192);
        // 官方 1.8B 推荐采样值。
        assert_eq!(HY_MT3.sampling.temperature, 0.7);
        assert_eq!(HY_MT3.sampling.top_p, 0.6);
        assert_eq!(HY_MT3.sampling.top_k, 20);
        assert_eq!(HY_MT3.sampling.repeat_penalty, 1.05);
    }

    #[test]
    fn unknown_tier_falls_back_to_lite() {
        assert_eq!(profile_for("lite").tier, "lite");
        assert_eq!(profile_for(" Standard ").tier, "standard");
        assert_eq!(profile_for("").tier, "lite");
        assert_eq!(profile_for("bogus").tier, "lite");
    }
}
